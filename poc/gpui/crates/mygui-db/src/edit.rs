//! Edição pela grade, como a v1: alterar células, incluir e excluir linhas de uma tabela InnoDB
//! com chave primária.
//!
//! Cada gravação abre uma conexão própria, numa transação, para não mexer na sessão da aba. Antes
//! de alterar ou excluir, a linha é relida com `FOR UPDATE` e comparada com a que a grade mostra;
//! se mudou, nada é gravado (o papel da "versão" da v1). Os comandos vão como texto, com os
//! valores escapados aqui: é o mesmo SQL que o "Copiar SQL" mostra.
use std::collections::HashMap;

use mysql::Conn;
use mysql::prelude::Queryable;

use crate::session::Row;
use crate::value::row_cells;
use crate::{ConnInfo, DbError, DbResult, Session};

const INTEGER_TYPES: [&str; 6] = ["tinyint", "smallint", "mediumint", "int", "bigint", "year"];
const KEY_TYPES: [&str; 6] = ["decimal", "char", "varchar", "date", "datetime", "timestamp"];
const EDIT_TYPES: [&str; 10] =
    ["float", "double", "time", "enum", "set", "json", "tinytext", "text", "mediumtext", "longtext"];
/// Colunas geradas, em qualquer forma (o MariaDB chama de `PERSISTENT`).
const GENERATED: [&str; 3] = ["VIRTUAL GENERATED", "STORED GENERATED", "PERSISTENT GENERATED"];
/// Bytes e geometria: a grade não grava valor de texto nelas.
const UNSUPPORTED_INSERT_TYPES: [&str; 14] = [
    "binary",
    "varbinary",
    "tinyblob",
    "blob",
    "mediumblob",
    "longblob",
    "geometry",
    "point",
    "linestring",
    "polygon",
    "multipoint",
    "multilinestring",
    "multipolygon",
    "geometrycollection",
];

fn is_generated(extra: &str) -> bool {
    let extra = extra.to_uppercase();
    GENERATED.iter().any(|g| extra.contains(g))
}

/// Como um valor da chave primária vai no `WHERE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    Integer,
    Decimal,
    Text,
}

/// Tabela de um resultado que aceita edição de células.
#[derive(Debug, Clone)]
pub struct TableEdit {
    pub db: String,
    pub table: String,
    /// Colunas da chave primária: posição no resultado e tipo.
    pub keys: Vec<(usize, KeyKind)>,
    /// Posições das colunas que podem ser alteradas.
    pub editable: Vec<usize>,
    /// Posições das colunas `NOT NULL`: a grade não oferece NULL para elas.
    pub not_null: Vec<usize>,
}

/// Uma coluna para a linha nova.
#[derive(Debug, Clone)]
pub struct InsertField {
    pub name: String,
    pub ty: String,
    /// Tipo de `information_schema.columns.data_type` (minúsculo).
    pub data_type: String,
    pub nullable: bool,
    /// `NOT NULL`, sem `DEFAULT` e sem `AUTO_INCREMENT`: precisa de valor.
    pub required: bool,
    /// A grade grava valores nesta coluna (`BIT` sim; binários e geometria, não).
    pub editable: bool,
}

#[derive(Debug, Clone)]
pub enum ChangeKind {
    /// (coluna, valor novo; `None` = NULL)
    Update(Vec<(usize, Option<String>)>),
    Delete,
}

/// Uma alteração pendente: a linha como a grade mostra e o que fazer com ela.
#[derive(Debug, Clone)]
pub struct Change {
    pub row: Row,
    pub kind: ChangeKind,
}

fn err(message: impl Into<String>) -> DbError {
    DbError::Edit(message.into())
}

/// `` `nome` `` com crases dobradas por dentro.
pub(crate) fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// Literal de texto SQL seguro em qualquer `sql_mode` (inclusive `NO_BACKSLASH_ESCAPES`) e com
/// bytes nulos: sem `\` nem `\0`, usa `'...'` com `'` dobrado; com `\` ou `\0`, monta com
/// `CHAR(... USING ascii)` e `CONCAT(...)` para nunca emitir barra invertida nem byte nulo cru.
pub fn quote(v: &str) -> String {
    if !v.contains(['\\', '\0']) {
        return format!("'{}'", v.replace('\'', "''"));
    }
    let mut parts: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut codes: Vec<&'static str> = Vec::new();
    let flush_text = |text: &mut String, parts: &mut Vec<String>| {
        if !text.is_empty() {
            parts.push(format!("'{}'", text.replace('\'', "''")));
            text.clear();
        }
    };
    let flush_codes = |codes: &mut Vec<&'static str>, parts: &mut Vec<String>| {
        if !codes.is_empty() {
            parts.push(format!("CHAR({} USING ascii)", codes.join(", ")));
            codes.clear();
        }
    };
    for ch in v.chars() {
        match ch {
            '\\' => {
                flush_text(&mut text, &mut parts);
                codes.push("92");
            }
            '\0' => {
                flush_text(&mut text, &mut parts);
                codes.push("0");
            }
            _ => {
                flush_codes(&mut codes, &mut parts);
                text.push(ch);
            }
        }
    }
    flush_text(&mut text, &mut parts);
    flush_codes(&mut codes, &mut parts);
    if parts.len() == 1 { parts.pop().unwrap_or_else(|| "''".into()) } else { format!("CONCAT({})", parts.join(", ")) }
}

pub(crate) fn show_create_table_sql(db: Option<&str>, table: &str) -> Option<String> {
    if table.is_empty() || table.contains('\0') || db.is_some_and(|d| d.is_empty() || d.contains('\0')) {
        return None;
    }
    Some(match db {
        Some(db) => format!("SHOW CREATE TABLE {}.{}", ident(db), ident(table)),
        None => format!("SHOW CREATE TABLE {}", ident(table)),
    })
}

fn value(v: Option<&str>) -> String {
    v.map_or_else(|| "NULL".into(), quote)
}

fn is_number(v: &str, decimal: bool) -> bool {
    let digits = v.strip_prefix('-').unwrap_or(v);
    let (int, frac) = if decimal { digits.split_once('.').unwrap_or((digits, "0")) } else { (digits, "0") };
    !int.is_empty() && !frac.is_empty() && (int.bytes().chain(frac.bytes())).all(|b| b.is_ascii_digit())
}

impl TableEdit {
    fn target(&self) -> String {
        format!("{}.{}", ident(&self.db), ident(&self.table))
    }

    /// `WHERE` da chave primária da linha.
    fn key_where(&self, columns: &[String], row: &Row) -> DbResult<String> {
        if self.keys.is_empty() {
            return Err(err("Chave primária inválida"));
        }
        let parts = self.keys.iter().map(|&(j, kind)| {
            let col = columns.get(j).ok_or_else(|| err("Chave primária inválida"))?;
            let v = row.get(j).and_then(|v| v.as_deref()).ok_or_else(|| err("Chave primária inválida"))?;
            let literal = match kind {
                KeyKind::Integer | KeyKind::Decimal if !is_number(v, kind == KeyKind::Decimal) => {
                    return Err(err("Chave primária inválida"));
                }
                KeyKind::Integer | KeyKind::Decimal => v.to_string(),
                KeyKind::Text => quote(v),
            };
            Ok(format!("{} = {literal}", ident(col)))
        });
        Ok(parts.collect::<DbResult<Vec<_>>>()?.join(" AND "))
    }

    /// O comando de uma alteração.
    pub fn change_sql(&self, columns: &[String], change: &Change) -> DbResult<String> {
        let target = self.target();
        let key = self.key_where(columns, &change.row)?;
        Ok(match &change.kind {
            ChangeKind::Update(values) => {
                if values.is_empty() || values.iter().any(|(j, _)| !self.editable.contains(j)) {
                    return Err(err("Alteração inválida"));
                }
                let set = values
                    .iter()
                    .map(|(j, v)| {
                        let col = columns.get(*j).ok_or_else(|| err("Alteração inválida"))?;
                        Ok(format!("{} = {}", ident(col), value(v.as_deref())))
                    })
                    .collect::<DbResult<Vec<_>>>()?;
                format!("UPDATE {target} SET {} WHERE {key}", set.join(", "))
            }
            ChangeKind::Delete => format!("DELETE FROM {target} WHERE {key}"),
        })
    }

    /// Todos os comandos, um por linha, para copiar.
    pub fn preview(&self, columns: &[String], changes: &[Change]) -> DbResult<String> {
        Ok(changes.iter().map(|c| Ok(self.change_sql(columns, c)? + ";")).collect::<DbResult<Vec<_>>>()?.join("\n"))
    }
}

/// O que a grade precisa saber da tabela para editar: chave primária (nome → tipo) e, no
/// resultado, as posições editáveis e as `NOT NULL`.
#[derive(Debug, Default, PartialEq, Eq)]
struct EditColumns {
    keys: HashMap<String, String>,
    editable: Vec<usize>,
    not_null: Vec<usize>,
}

/// Lê as colunas da tabela. Vazio quando a tabela não é InnoDB ou a chave não aparece toda no
/// resultado.
fn edit_columns(conn: &mut Conn, db: &str, table: &str, columns: &[String]) -> DbResult<EditColumns> {
    let rows: Vec<(String, String, Option<String>, String, String)> = conn.exec(
        "SELECT c.column_name, c.data_type, k.column_name, c.extra, c.is_nullable \
         FROM information_schema.columns c JOIN information_schema.tables t \
         ON BINARY c.table_schema = BINARY t.table_schema AND BINARY c.table_name = BINARY t.table_name \
         LEFT JOIN information_schema.key_column_usage k \
         ON BINARY c.table_schema = BINARY k.table_schema AND BINARY c.table_name = BINARY k.table_name \
         AND c.column_name = k.column_name AND k.constraint_name = 'PRIMARY' \
         WHERE BINARY c.table_schema = ? AND BINARY c.table_name = ? \
         AND t.table_type = 'BASE TABLE' AND t.engine = 'InnoDB'",
        (db, table),
    )?;
    let keys: HashMap<String, String> =
        rows.iter().filter(|r| r.2.is_some()).map(|r| (r.0.clone(), r.1.to_lowercase())).collect();
    let key_ok = |ty: &str| INTEGER_TYPES.contains(&ty) || KEY_TYPES.contains(&ty);
    if keys.is_empty() || keys.iter().any(|(name, ty)| !columns.contains(name) || !key_ok(ty)) {
        return Ok(EditColumns::default());
    }
    let editable: Vec<&str> = rows
        .iter()
        .filter(|(name, ty, _, extra, _)| {
            let ty = ty.to_lowercase();
            !keys.contains_key(name) && (key_ok(&ty) || EDIT_TYPES.contains(&ty.as_str())) && !is_generated(extra)
        })
        .map(|r| r.0.as_str())
        .collect();
    let not_null: Vec<&str> = rows.iter().filter(|r| r.4 == "NO").map(|r| r.0.as_str()).collect();
    let position = |names: &[&str]| -> Vec<usize> {
        columns.iter().enumerate().filter(|(_, c)| names.contains(&c.as_str())).map(|(i, _)| i).collect()
    };
    Ok(EditColumns { keys, editable: position(&editable), not_null: position(&not_null) })
}

/// Posições das colunas da chave primária no resultado, em ordem.
fn key_positions(columns: &[String], keys: &HashMap<String, String>) -> Vec<usize> {
    columns.iter().enumerate().filter(|(_, c)| keys.contains_key(*c)).map(|(i, _)| i).collect()
}

impl Session {
    /// A tabela da consulta é permanente e não há transação aberta nesta sessão? `Err` traz o
    /// motivo, como a v1 mostra em "Edição indisponível".
    pub fn check_edit_table(&mut self, db: Option<&str>, table: &str) -> Result<(), String> {
        let Some(sql) = show_create_table_sql(db, table) else {
            return Err("A definição da tabela está indisponível.".into());
        };
        let conn = self.conn().map_err(|_| "A definição da tabela está indisponível.".to_string())?;
        // Transação aberta na aba: a gravação, por outra conexão, esperaria os locks dela.
        const OPEN: &str = "Finalize a transação do editor antes de editar pela tabela.";
        let open: Result<Option<u8>, _> =
            conn.query_first("SELECT 1 FROM information_schema.innodb_trx WHERE trx_mysql_thread_id = CONNECTION_ID()");
        match open {
            Ok(Some(_)) => return Err(OPEN.into()),
            Ok(None) => {}
            // `innodb_trx` exige o privilégio PROCESS, que nem todo usuário tem. Sem ele, a sessão
            // com `autocommit` desligado é a única transação aberta que dá para ver.
            Err(_) => {
                let autocommit: Result<Option<u8>, _> = conn.query_first("SELECT @@SESSION.autocommit");
                if matches!(autocommit, Ok(Some(0))) {
                    return Err(OPEN.into());
                }
            }
        }
        // view devolve 4 colunas; tabela, 2: a definição é sempre a segunda
        let definition: Result<Option<mysql::Row>, _> = conn.query_first(sql);
        match definition.map(|r| r.and_then(|r| r.get_opt::<String, _>(1).and_then(Result::ok))) {
            Ok(Some(d)) if d.starts_with("CREATE TABLE ") => Ok(()),
            Ok(Some(_)) => Err("A edição está disponível para tabelas permanentes.".into()),
            _ => Err("A definição da tabela está indisponível.".into()),
        }
    }

    /// Chave primária e colunas editáveis de `db.table` para as colunas do resultado.
    pub fn table_edit(&mut self, db: &str, table: &str, columns: &[String]) -> Result<TableEdit, String> {
        let conn = self.conn().map_err(|_| "Os metadados da tabela estão indisponíveis.".to_string())?;
        let cols = edit_columns(conn, db, table, columns)
            .map_err(|_| "Os metadados da tabela estão indisponíveis.".to_string())?;
        if cols.keys.is_empty() {
            return Err("A edição exige uma tabela InnoDB com chave primária visível e compatível.".into());
        }
        if cols.editable.is_empty() {
            return Err("A tabela não tem colunas compatíveis para edição.".into());
        }
        Ok(TableEdit {
            db: db.into(),
            table: table.into(),
            keys: key_kinds(columns, &cols.keys),
            editable: cols.editable,
            not_null: cols.not_null,
        })
    }
}

/// Tipo de cada coluna da chave, na posição do resultado.
fn key_kinds(columns: &[String], keys: &HashMap<String, String>) -> Vec<(usize, KeyKind)> {
    key_positions(columns, keys)
        .into_iter()
        .map(|j| {
            let ty = keys[&columns[j]].as_str();
            let kind = if INTEGER_TYPES.contains(&ty) {
                KeyKind::Integer
            } else if ty == "decimal" {
                KeyKind::Decimal
            } else {
                KeyKind::Text
            };
            (j, kind)
        })
        .collect()
}

/// Conexão só para gravar: transação e espera curta por locks.
fn writer(info: &ConnInfo) -> DbResult<Conn> {
    let mut conn = info.connect()?;
    conn.query_drop(
        "SET SESSION sql_mode = REPLACE(@@SESSION.sql_mode, 'NO_BACKSLASH_ESCAPES', ''), \
         SESSION innodb_lock_wait_timeout = 10",
    )?;
    Ok(conn)
}

/// Linhas e colunas de uma consulta, com as células formatadas como na grade.
fn rows(conn: &mut Conn, sql: &str) -> DbResult<(Vec<String>, Vec<Row>)> {
    let mut result = conn.query_iter(sql)?;
    let mut out = (vec![], vec![]);
    if let Some(set) = result.iter() {
        out.0 = set.columns().as_ref().iter().map(|c| c.name_str().into_owned()).collect();
        for row in set {
            out.1.push(row_cells(row?));
        }
    }
    Ok(out)
}

/// Primeiro aviso (que não seja `Note`) do servidor depois de um comando: com `sql_mode`
/// permissivo, o MySQL troca valor inválido por outro em silêncio; aqui isso desfaz a gravação,
/// como na v1. `Note` é informação, não falha.
fn check_warnings(conn: &mut Conn) -> DbResult<()> {
    let warnings: Vec<(String, u32, String)> = conn.query("SHOW WARNINGS")?;
    match warnings.into_iter().find(|(level, _, _)| !level.eq_ignore_ascii_case("note")) {
        Some((level, code, message)) => Err(err(format!("{level} {code}: {message}"))),
        None => Ok(()),
    }
}

/// Mensagem de quem perdeu a conexão antes do `COMMIT`: não se sabe se a gravação foi feita.
fn commit_failed(e: mysql::Error) -> DbError {
    err(format!("Conexão perdida ao confirmar ({e}). Confira a tabela antes de tentar de novo."))
}

/// Dentro da transação (com o lock de metadados já segurado), a tabela ainda tem a chave e as
/// colunas editáveis que a grade usou? Se a engine ou a chave mudou, a grade está desatualizada.
fn check_table_unchanged(conn: &mut Conn, edit: &TableEdit, columns: &[String]) -> DbResult<()> {
    let fresh = edit_columns(conn, &edit.db, &edit.table, columns)?;
    let keys_now: Vec<usize> = edit.keys.iter().map(|(j, _)| *j).collect();
    if fresh.keys.is_empty() || key_positions(columns, &fresh.keys) != keys_now || fresh.editable != edit.editable {
        return Err(err("A tabela mudou desde a consulta. Execute a consulta de novo antes de editar."));
    }
    Ok(())
}

/// Grava as alterações numa transação só. Devolve, para cada uma, a linha como ficou no banco
/// (`None` para a excluída).
pub fn apply_changes(
    info: &ConnInfo,
    edit: &TableEdit,
    columns: &[String],
    changes: &[Change],
) -> DbResult<Vec<Option<Row>>> {
    let mut conn = writer(info)?;
    conn.query_drop("START TRANSACTION")?;
    let r = (|| {
        let target = edit.target();
        // segura o lock de metadados até o fim e confere que as colunas são as mesmas
        let (current, _) = rows(&mut conn, &format!("SELECT * FROM {target} LIMIT 0"))?;
        if current != columns {
            return Err(err("As colunas da tabela mudaram. Execute a consulta de novo antes de editar."));
        }
        check_table_unchanged(&mut conn, edit, columns)?;
        let mut saved = Vec::with_capacity(changes.len());
        for change in changes {
            let key = edit.key_where(columns, &change.row)?;
            let select = format!("SELECT * FROM {target} WHERE {key}");
            let (_, now) = rows(&mut conn, &format!("{select} FOR UPDATE"))?;
            if now.len() != 1 || now[0] != change.row {
                return Err(err("Um registro mudou ou foi excluído. Execute a consulta de novo antes de editar."));
            }
            conn.query_drop(edit.change_sql(columns, change)?)?;
            let affected = conn.affected_rows();
            check_warnings(&mut conn)?;
            saved.push(match change.kind {
                ChangeKind::Delete if affected == 1 => None,
                ChangeKind::Delete => return Err(err("O registro não foi excluído.")),
                ChangeKind::Update(_) => {
                    let (_, mut after) = rows(&mut conn, &select)?;
                    if after.len() != 1 {
                        return Err(err("A chave primária mudou durante a atualização."));
                    }
                    after.pop()
                }
            });
        }
        Ok(saved)
    })();
    match r {
        Ok(saved) => {
            conn.query_drop("COMMIT").map_err(commit_failed)?;
            Ok(saved)
        }
        Err(e) => {
            _ = conn.query_drop("ROLLBACK");
            Err(e)
        }
    }
}

/// Colunas para a linha nova (sem as geradas), na ordem da tabela.
pub fn insert_fields(info: &ConnInfo, db: &str, table: &str) -> DbResult<Vec<InsertField>> {
    let mut conn = Conn::new(info.opts())?;
    insert_fields_on(&mut conn, db, table)
}

fn insert_fields_on(conn: &mut Conn, db: &str, table: &str) -> DbResult<Vec<InsertField>> {
    let rows: Vec<(String, String, String, String, Option<String>, String)> = conn.exec(
        "SELECT c.column_name, c.column_type, c.data_type, c.is_nullable, c.column_default, c.extra \
         FROM information_schema.columns c JOIN information_schema.tables t \
         ON BINARY c.table_schema = BINARY t.table_schema AND BINARY c.table_name = BINARY t.table_name \
         JOIN information_schema.engines e ON t.engine = e.engine \
         WHERE BINARY c.table_schema = ? AND BINARY c.table_name = ? \
         AND t.table_type IN ('BASE TABLE', 'SYSTEM VERSIONED') AND e.transactions = 'YES' \
         ORDER BY c.ordinal_position",
        (db, table),
    )?;
    if rows.is_empty() {
        return Err(err("A inclusão exige uma tabela permanente com suporte a transações."));
    }
    Ok(rows
        .into_iter()
        .filter(|r| !is_generated(&r.5))
        .map(|(name, ty, data_type, nullable, default, extra)| {
            let data_type = data_type.to_lowercase();
            InsertField {
                required: nullable == "NO" && default.is_none() && !extra.to_lowercase().contains("auto_increment"),
                nullable: nullable == "YES",
                editable: !UNSUPPORTED_INSERT_TYPES.contains(&data_type.as_str()),
                name,
                ty,
                data_type,
            }
        })
        .collect())
}

/// `` `banco`.`tabela` ``.
fn table_ref(db: &str, table: &str) -> String {
    format!("{}.{}", ident(db), ident(table))
}

/// Literal SQL de um valor da linha nova, conforme o tipo. `BIT` vai como `b'…'`: com `'1'` o
/// MySQL grava o código ASCII (ou falha, se a coluna for menor que um byte).
fn insert_literal(field: &InsertField, v: Option<&str>) -> DbResult<String> {
    let Some(v) = v else { return Ok("NULL".into()) };
    if field.data_type == "bit" {
        if v.is_empty() || v.len() > 64 || !v.bytes().all(|b| b == b'0' || b == b'1') {
            return Err(err(format!("A coluna {} é BIT: informe só 0 e 1.", field.name)));
        }
        return Ok(format!("b'{v}'"));
    }
    Ok(quote(v))
}

/// Confere os valores da linha nova com as colunas (`fields`, lidas na mesma transação) e devolve
/// o literal de cada um, na ordem dada. Coluna fora de `values` fica com o `DEFAULT`.
fn insert_values(fields: &[InsertField], values: &[(String, Option<String>)]) -> DbResult<Vec<(String, String)>> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(values.len());
    for (name, v) in values {
        if !seen.insert(name.as_str()) {
            return Err(err(format!("A coluna {name} aparece mais de uma vez.")));
        }
        let Some(f) = fields.iter().find(|f| &f.name == name) else {
            return Err(err("Há colunas indisponíveis para inclusão. Execute a consulta de novo."));
        };
        if !f.editable {
            return Err(err(format!("A coluna {name} ({}) não pode ser preenchida pela grade.", f.ty)));
        }
        if v.is_none() && !f.nullable {
            return Err(err(format!("A coluna {name} não aceita NULL.")));
        }
        out.push((name.clone(), insert_literal(f, v.as_deref())?));
    }
    if let Some(f) = fields.iter().find(|f| f.required && !seen.contains(f.name.as_str())) {
        return Err(if f.editable {
            err(format!("Informe um valor para {}.", f.name))
        } else {
            err(format!("A coluna {} ({}) é obrigatória e a grade não a preenche: use uma consulta SQL.", f.name, f.ty))
        });
    }
    Ok(out)
}

/// `INSERT` da linha nova, com os literais já prontos (ver `insert_values`).
pub fn insert_sql(db: &str, table: &str, values: &[(String, String)]) -> String {
    let target = table_ref(db, table);
    if values.is_empty() {
        return format!("INSERT INTO {target} () VALUES ()");
    }
    let names: Vec<String> = values.iter().map(|(n, _)| ident(n)).collect();
    let literals: Vec<&str> = values.iter().map(|(_, v)| v.as_str()).collect();
    format!("INSERT INTO {target} ({}) VALUES ({})", names.join(", "), literals.join(", "))
}

/// Inclui a linha. Tudo numa transação só, com o lock de metadados segurado: as colunas
/// conferidas são as que o `INSERT` encontra.
pub fn insert_row(info: &ConnInfo, db: &str, table: &str, values: &[(String, Option<String>)]) -> DbResult<()> {
    let mut conn = writer(info)?;
    conn.query_drop("START TRANSACTION")?;
    let r = (|| {
        conn.query_drop(format!("SELECT * FROM {} LIMIT 0", table_ref(db, table)))?;
        let fields = insert_fields_on(&mut conn, db, table)?;
        let literals = insert_values(&fields, values)?;
        conn.query_drop(insert_sql(db, table, &literals))?;
        check_warnings(&mut conn)
    })();
    match r {
        Ok(()) => conn.query_drop("COMMIT").map_err(commit_failed),
        Err(e) => {
            _ = conn.query_drop("ROLLBACK");
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit() -> TableEdit {
        TableEdit {
            db: "app".into(),
            table: "t`x".into(),
            keys: vec![(0, KeyKind::Integer)],
            editable: vec![1, 2],
            not_null: vec![],
        }
    }

    fn row(cells: &[Option<&str>]) -> Row {
        cells.iter().map(|c| c.map(Into::into)).collect()
    }

    #[test]
    fn sql_das_alteracoes() {
        let columns = vec!["id".to_string(), "nome".into(), "obs".into()];
        let changes = [
            Change {
                row: row(&[Some("7"), Some("a"), None]),
                kind: ChangeKind::Update(vec![(1, Some("O'Brien \\ x".into())), (2, None)]),
            },
            Change { row: row(&[Some("8"), None, None]), kind: ChangeKind::Delete },
        ];
        assert_eq!(
            edit().preview(&columns, &changes).unwrap(),
            "UPDATE `app`.`t``x` SET `nome` = CONCAT('O''Brien ', CHAR(92 USING ascii), ' x'), `obs` = NULL WHERE `id` = 7;\n\
             DELETE FROM `app`.`t``x` WHERE `id` = 8;"
        );
    }

    #[test]
    fn recusa_chave_invalida_e_coluna_nao_editavel() {
        let columns = vec!["id".to_string(), "nome".into(), "obs".into()];
        let bad_key = Change { row: row(&[Some("1 OR 1=1"), None, None]), kind: ChangeKind::Delete };
        assert!(edit().change_sql(&columns, &bad_key).is_err());
        let key_column = Change { row: row(&[Some("1"), None, None]), kind: ChangeKind::Update(vec![(0, None)]) };
        assert!(edit().change_sql(&columns, &key_column).is_err());
        assert!(is_number("-12.50", true) && !is_number("1.", true) && !is_number("1.5", false));
    }

    fn field(name: &str, data_type: &str, nullable: bool, required: bool) -> InsertField {
        InsertField {
            name: name.into(),
            ty: data_type.into(),
            data_type: data_type.into(),
            nullable,
            required,
            editable: !UNSUPPORTED_INSERT_TYPES.contains(&data_type),
        }
    }

    #[test]
    fn insert_com_default() {
        assert_eq!(insert_sql("a", "t", &[]), "INSERT INTO `a`.`t` () VALUES ()");
        assert_eq!(
            insert_sql("a", "t", &[("n".into(), "'x'".into()), ("m".into(), "NULL".into())]),
            "INSERT INTO `a`.`t` (`n`, `m`) VALUES ('x', NULL)"
        );
    }

    #[test]
    fn insert_confere_colunas_e_tipos() {
        let fields = [
            field("id", "int", false, true),
            field("nome", "varchar", false, false),
            field("obs", "text", true, false),
            field("flag", "bit", true, false),
            field("foto", "blob", true, false),
        ];
        let v = |name: &str, s: Option<&str>| (name.to_string(), s.map(String::from));
        // BIT vai como literal binário; texto com aspas é escapado; NULL só onde a coluna aceita
        let ok = insert_values(&fields, &[v("id", Some("7")), v("flag", Some("101")), v("obs", None)]).unwrap();
        assert_eq!(
            ok,
            vec![("id".into(), "'7'".into()), ("flag".into(), "b'101'".into()), ("obs".into(), "NULL".into())]
        );
        assert!(insert_values(&fields, &[v("id", Some("1")), v("id", Some("2"))]).is_err(), "coluna repetida");
        assert!(insert_values(&fields, &[v("id", Some("1")), v("nada", None)]).is_err(), "coluna inexistente");
        assert!(insert_values(&fields, &[v("id", Some("1")), v("nome", None)]).is_err(), "NOT NULL com NULL");
        assert!(insert_values(&fields, &[v("id", Some("1")), v("flag", Some("2"))]).is_err(), "BIT não binário");
        assert!(insert_values(&fields, &[v("id", Some("1")), v("foto", Some("x"))]).is_err(), "BLOB não editável");
        assert!(insert_values(&fields, &[v("nome", Some("a"))]).is_err(), "obrigatória sem valor");
        let blob_required = [field("hash", "binary", false, true)];
        let err = insert_values(&blob_required, &[]).unwrap_err().to_string();
        assert!(err.contains("não a preenche"), "mensagem para obrigatória não editável: {err}");
    }

    #[test]
    fn quote_seguro_sem_barra_nem_nulo() {
        assert_eq!(quote("O'Brien"), "'O''Brien'");
        assert_eq!(quote("\\"), "CHAR(92 USING ascii)");
        assert_eq!(quote("\0"), "CHAR(0 USING ascii)");
        assert_eq!(quote("a\\\0b"), "CONCAT('a', CHAR(92, 0 USING ascii), 'b')");
        let sql = insert_sql("a", "t", &[("n".into(), quote("O'Brien \\ \0 x"))]);
        assert_eq!(
            sql,
            "INSERT INTO `a`.`t` (`n`) VALUES (CONCAT('O''Brien ', CHAR(92 USING ascii), ' ', CHAR(0 USING ascii), ' x'))"
        );
        assert!(!sql.contains('\\'), "não deve emitir barra invertida: {sql}");
        assert!(!sql.contains('\0'), "não deve emitir byte nulo cru: {sql}");
    }

    #[test]
    fn show_create_table_escapa_identificadores() {
        assert_eq!(show_create_table_sql(None, "clientes").as_deref(), Some("SHOW CREATE TABLE `clientes`"));
        assert_eq!(
            show_create_table_sql(Some("app`1"), "t`; DROP TABLE x; --").as_deref(),
            Some("SHOW CREATE TABLE `app``1`.`t``; DROP TABLE x; --`")
        );
        assert_eq!(show_create_table_sql(None, ""), None);
        assert_eq!(show_create_table_sql(Some(""), "t"), None);
        assert_eq!(show_create_table_sql(None, "t\0x"), None);
    }

    #[test]
    fn recusa_indices_fora_dos_limites() {
        let columns = vec!["id".to_string(), "nome".into()];
        let bad_key_index = TableEdit {
            db: "app".into(),
            table: "t".into(),
            keys: vec![(5, KeyKind::Integer)],
            editable: vec![1],
            not_null: vec![],
        };
        let wide_row = row(&[Some("1"), Some("a"), None, None, None, Some("9")]);
        let del = Change { row: wide_row.clone(), kind: ChangeKind::Delete };
        assert!(bad_key_index.change_sql(&columns, &del).is_err());

        let bad_edit_index = TableEdit {
            db: "app".into(),
            table: "t".into(),
            keys: vec![(0, KeyKind::Integer)],
            editable: vec![5],
            not_null: vec![],
        };
        let upd = Change { row: wide_row, kind: ChangeKind::Update(vec![(5, Some("x".into()))]) };
        assert!(bad_edit_index.change_sql(&columns, &upd).is_err());

        let empty_keys =
            TableEdit { db: "app".into(), table: "t".into(), keys: vec![], editable: vec![1], not_null: vec![] };
        let del_empty = Change { row: row(&[Some("1"), Some("a")]), kind: ChangeKind::Delete };
        assert!(empty_keys.change_sql(&columns, &del_empty).is_err());
    }
}
