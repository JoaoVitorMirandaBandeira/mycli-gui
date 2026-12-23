//! Edição pela grade, como a v1: alterar células, incluir e excluir linhas de uma tabela InnoDB
//! com chave primária.
//!
//! Cada gravação abre uma conexão própria, numa transação, para não mexer na sessão da aba. Antes
//! de alterar ou excluir, a linha é relida com `FOR UPDATE` e comparada com a que a grade mostra;
//! se mudou, nada é gravado (o papel da "versão" da v1). Os comandos vão como texto, com os
//! valores escapados aqui: é o mesmo SQL que o "Copiar SQL" mostra.
use std::collections::{HashMap, HashSet};

use mysql::Conn;
use mysql::prelude::Queryable;

use crate::session::Row;
use crate::value::row_cells;
use crate::{ConnInfo, DbError, DbResult, Session};

const INTEGER_TYPES: [&str; 6] = ["tinyint", "smallint", "mediumint", "int", "bigint", "year"];
const KEY_TYPES: [&str; 6] = ["decimal", "char", "varchar", "date", "datetime", "timestamp"];
const EDIT_TYPES: [&str; 10] =
    ["float", "double", "time", "enum", "set", "json", "tinytext", "text", "mediumtext", "longtext"];

/// Como um valor da chave primária vai no `WHERE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    Integer,
    Decimal,
    Text,
}

/// Tabela de um resultado que aceita edição de células.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableEdit {
    pub db: String,
    pub table: String,
    /// Colunas da chave primária: posição no resultado e tipo.
    pub keys: Vec<(usize, KeyKind)>,
    /// Posições das colunas que podem ser alteradas.
    pub editable: Vec<usize>,
    /// Posições das colunas `NOT NULL` (sem NULL na grade).
    pub not_null: Vec<usize>,
}

/// Colunas geradas: o banco calcula o valor, a grade não grava.
const GENERATED: [&str; 3] = ["VIRTUAL GENERATED", "STORED GENERATED", "PERSISTENT GENERATED"];

/// Tipos que a grade edita (chave, texto, número e JSON). BIT e binários ficam de fora: o texto
/// da grade não se converte para eles (`BIT(8)` gravaria ASCII em vez de bits).
fn editable_type(data_type: &str) -> bool {
    let ty = data_type.to_lowercase();
    let ty = ty.as_str();
    INTEGER_TYPES.contains(&ty) || KEY_TYPES.contains(&ty) || EDIT_TYPES.contains(&ty)
}

/// Uma coluna para a linha nova.
#[derive(Debug, Clone)]
pub struct InsertField {
    pub name: String,
    pub ty: String,
    pub nullable: bool,
    /// `NOT NULL`, sem `DEFAULT` e sem `AUTO_INCREMENT`: precisa de valor.
    pub required: bool,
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

/// Condição `WHERE` de uma célula da grade ("Copiar como WHERE", #33): `` `col` = valor ``, ou
/// `` `col` IS NULL ``. Número finito numa coluna numérica vai como está; o resto, como texto
/// escapado por [`quote`] (nunca com barra invertida). Só monta o texto; não executa nada.
pub fn where_equals(column: &str, value: Option<&str>, numeric: bool) -> String {
    match value {
        None => format!("{} IS NULL", ident(column)),
        Some(v) if numeric && v.parse::<f64>().is_ok_and(f64::is_finite) => format!("{} = {v}", ident(column)),
        Some(v) => format!("{} = {}", ident(column), quote(v)),
    }
}

/// Literal de texto SQL seguro em qualquer `sql_mode` (inclusive `NO_BACKSLASH_ESCAPES`) e com
/// bytes nulos: sem `\` nem `\0`, usa `'...'` com `'` dobrado; com `\` ou `\0`, monta com
/// `CHAR(... USING ascii)` e `CONCAT(...)` para nunca emitir barra invertida nem byte nulo cru.
pub(crate) fn quote(v: &str) -> String {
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

/// Chave primária (nome → tipo), posições editáveis e posições `NOT NULL` no resultado.
type EditColumns = (HashMap<String, String>, Vec<usize>, Vec<usize>);

/// Lê as colunas da tabela: chave primária (nome → tipo), posições editáveis no resultado e
/// posições `NOT NULL`. Chave vazia quando a tabela não é InnoDB ou a chave não aparece toda no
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
        return Ok((HashMap::new(), vec![], vec![]));
    }
    let editable: Vec<&str> = rows
        .iter()
        .filter(|(name, ty, _, extra, _)| {
            let extra = extra.to_uppercase();
            !keys.contains_key(name) && editable_type(ty) && !GENERATED.iter().any(|g| extra.contains(g))
        })
        .map(|r| r.0.as_str())
        .collect();
    let positions =
        columns.iter().enumerate().filter(|(_, c)| editable.contains(&c.as_str())).map(|(i, _)| i).collect();
    let not_null = columns
        .iter()
        .enumerate()
        .filter(|(_, c)| rows.iter().any(|r| r.0 == **c && r.4 == "NO"))
        .map(|(i, _)| i)
        .collect();
    Ok((keys, positions, not_null))
}

/// A chave, as colunas editáveis e as `NOT NULL` de `db.table` para as colunas do resultado.
/// Lê o que a grade precisa para gravar; qualquer falha de leitura vira erro legível.
fn read_table_edit(conn: &mut Conn, db: &str, table: &str, columns: &[String]) -> DbResult<TableEdit> {
    let (keys, editable, not_null) = edit_columns(conn, db, table, columns).map_err(|e| match e {
        DbError::Cancelled => DbError::Cancelled,
        _ => err("Os metadados da tabela estão indisponíveis."),
    })?;
    if keys.is_empty() {
        return Err(err("A edição exige uma tabela InnoDB com chave primária visível e compatível."));
    }
    if editable.is_empty() {
        return Err(err("A tabela não tem colunas compatíveis para edição."));
    }
    let keys = columns
        .iter()
        .enumerate()
        .filter_map(|(j, c)| {
            let ty = keys.get(c)?;
            let kind = if INTEGER_TYPES.contains(&ty.as_str()) {
                KeyKind::Integer
            } else if ty == "decimal" {
                KeyKind::Decimal
            } else {
                KeyKind::Text
            };
            Some((j, kind))
        })
        .collect();
    Ok(TableEdit { db: db.into(), table: table.into(), keys, editable, not_null })
}

impl Session {
    /// A tabela da consulta é permanente e não há transação aberta nesta sessão? `Err(DbError::Edit)`
    /// traz o motivo, como a v1 mostra em "Edição indisponível"; `Err(DbError::Cancelled)` preserva
    /// o cancelamento (`KILL QUERY` / erro 1317) sem mascará-lo.
    pub fn check_edit_table(&mut self, db: Option<&str>, table: &str) -> DbResult<()> {
        self.check_no_open_transaction()?;
        self.check_permanent_table(db, table)
    }

    /// A tabela é permanente? (`SHOW CREATE TABLE`: view e tabela temporária não trazem `CREATE TABLE `.)
    /// Mesmos `Err` de [`Session::check_edit_table`]. Não olha transação: a pré-checagem da consulta
    /// usa só isto, porque o `innodb_trx` tem cache e a conferência depois do `SELECT` é a que vale.
    pub fn check_permanent_table(&mut self, db: Option<&str>, table: &str) -> DbResult<()> {
        let Some(sql) = show_create_table_sql(db, table) else {
            return Err(err("A definição da tabela está indisponível."));
        };
        let conn = self.conn().map_err(|e| match e {
            DbError::Cancelled => DbError::Cancelled,
            _ => err("A definição da tabela está indisponível."),
        })?;
        // view devolve 4 colunas; tabela, 2: a definição é sempre a segunda
        match conn.query_first::<mysql::Row, _>(sql) {
            Ok(Some(r)) => match r.get_opt::<String, _>(1).and_then(Result::ok) {
                Some(d) if d.starts_with("CREATE TABLE ") => Ok(()),
                Some(_) => Err(err("A edição está disponível para tabelas permanentes.")),
                None => Err(err("A definição da tabela está indisponível.")),
            },
            Ok(None) => Err(err("A definição da tabela está indisponível.")),
            Err(e) => match DbError::from(e) {
                DbError::Cancelled => Err(DbError::Cancelled),
                _ => Err(err("A definição da tabela está indisponível.")),
            },
        }
    }

    /// Não há transação aberta nesta sessão? Uma gravação por outra conexão esperaria os locks dela.
    /// `Err(DbError::Edit)` traz o motivo; `Err(DbError::Cancelled)` preserva o cancelamento. Sem
    /// `PROCESS`, o servidor recusa `innodb_trx` (1227) até para a própria sessão: aí segue, e a
    /// espera por lock aparece na gravação como erro 1205 (`explain_lock`). A aba só a usa depois de
    /// uma consulta sem corte, ou com corte que drenou o resultado (sessão com estado ou transação, que
    /// continua conectada). O `BEGIN` só entra no `innodb_trx` com a primeira leitura. Depois de um corte,
    /// quem chama confere `is_connected` antes: sem conexão, `conn()` reconectaria, e a transação não existe
    /// na conexão nova.
    pub fn check_no_open_transaction(&mut self) -> DbResult<()> {
        let conn = self.conn().map_err(|e| match e {
            DbError::Cancelled => DbError::Cancelled,
            _ => err("A definição da tabela está indisponível."),
        })?;
        match conn.query_first::<u8, _>(
            "SELECT 1 FROM information_schema.innodb_trx WHERE trx_mysql_thread_id = CONNECTION_ID()",
        ) {
            Ok(Some(_)) => Err(err("Finalize a transação do editor antes de editar pela tabela.")),
            Ok(None) => Ok(()),
            Err(e) => match DbError::from(e) {
                DbError::Cancelled => Err(DbError::Cancelled),
                _ => Ok(()),
            },
        }
    }

    /// Chave primária e colunas editáveis de `db.table` para as colunas do resultado.
    /// `Err(DbError::Cancelled)` é preservado sem mascaramento quando interrompida por `KILL QUERY`.
    pub fn table_edit(&mut self, db: &str, table: &str, columns: &[String]) -> DbResult<TableEdit> {
        let conn = self.conn().map_err(|e| match e {
            DbError::Cancelled => DbError::Cancelled,
            _ => err("Os metadados da tabela estão indisponíveis."),
        })?;
        read_table_edit(conn, db, table, columns)
    }
}

/// Traduz a espera por lock e o deadlock para o usuário: quem segura a linha é outra transação
/// (em geral a da aba do editor). A gravação não aconteceu.
fn explain_lock(e: DbError) -> DbError {
    let code = match &e {
        DbError::Mysql(mysql::Error::MySqlError(m)) => m.code,
        _ => return e,
    };
    match code {
        // ER_LOCK_WAIT_TIMEOUT
        1205 => err("Outra transação está segurando linhas desta tabela (tempo de espera esgotado). \
             Finalize a transação do editor ou de outra aba e tente de novo."),
        // ER_LOCK_DEADLOCK
        1213 => err("Conflito com outra transação (deadlock). Nada foi gravado; tente de novo."),
        _ => e,
    }
}

/// Conexão só para gravar: transação e espera curta por locks.
pub(crate) fn writer(info: &ConnInfo) -> DbResult<Conn> {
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
/// como na v1. `Note` é informativo e não desfaz nada.
pub(crate) fn check_warnings(conn: &mut Conn) -> DbResult<()> {
    let warnings = conn.query::<(String, u32, String), _>("SHOW WARNINGS")?;
    match warnings.into_iter().find(|(level, _, _)| !level.eq_ignore_ascii_case("Note")) {
        Some((level, code, message)) => Err(err(format!("{level} {code}: {message}"))),
        None => Ok(()),
    }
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
        // a chave, a engine e as colunas editáveis também podem ter mudado desde a consulta
        let mudou = || err("A tabela mudou desde a consulta. Execute a consulta de novo antes de editar.");
        let now = read_table_edit(&mut conn, &edit.db, &edit.table, columns).map_err(|e| match e {
            DbError::Cancelled => e,
            _ => mudou(),
        })?;
        if now != *edit {
            return Err(mudou());
        }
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
        Ok(saved) => conn
            .query_drop("COMMIT")
            .map(|()| saved)
            .map_err(|e| err(format!("Conexão perdida ao confirmar ({e}). Confira a tabela antes de tentar de novo."))),
        Err(e) => {
            _ = conn.query_drop("ROLLBACK");
            Err(explain_lock(e))
        }
    }
}

/// Colunas para a linha nova: as que a grade edita (sem as geradas nem BIT e binários), na ordem
/// da tabela.
pub fn insert_fields(info: &ConnInfo, db: &str, table: &str) -> DbResult<Vec<InsertField>> {
    let mut conn = info.connect()?;
    read_insert_fields(&mut conn, db, table)
}

pub(crate) fn read_insert_fields(conn: &mut Conn, db: &str, table: &str) -> DbResult<Vec<InsertField>> {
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
        .filter(|(_, _, data_type, _, _, extra)| {
            let extra = extra.to_uppercase();
            !GENERATED.iter().any(|g| extra.contains(g)) && editable_type(data_type)
        })
        .map(|(name, ty, _, nullable, default, extra)| InsertField {
            required: nullable == "NO" && default.is_none() && !extra.to_lowercase().contains("auto_increment"),
            nullable: nullable == "YES",
            name,
            ty,
        })
        .collect())
}

/// Confere os valores da linha nova antes do `INSERT`: colunas da tabela e sem repetição, NULL
/// só onde cabe, e as obrigatórias preenchidas.
pub(crate) fn check_insert(fields: &[InsertField], values: &[(String, Option<String>)]) -> DbResult<()> {
    let mut seen = HashSet::new();
    for (name, v) in values {
        if !seen.insert(name.as_str()) {
            return Err(err(format!("A coluna {name} aparece mais de uma vez.")));
        }
        let Some(f) = fields.iter().find(|f| &f.name == name) else {
            return Err(err("Há colunas indisponíveis para inclusão. Execute a consulta de novo."));
        };
        if v.is_none() && !f.nullable {
            return Err(err(format!("A coluna {name} não aceita NULL.")));
        }
    }
    if let Some(f) = fields.iter().find(|f| f.required && !values.iter().any(|(n, _)| n == &f.name)) {
        return Err(err(format!("Informe um valor para {}.", f.name)));
    }
    Ok(())
}

/// `INSERT` da linha nova; coluna fora de `values` fica com o `DEFAULT`.
pub fn insert_sql(db: &str, table: &str, values: &[(String, Option<String>)]) -> String {
    let target = format!("{}.{}", ident(db), ident(table));
    if values.is_empty() {
        return format!("INSERT INTO {target} () VALUES ()");
    }
    let names: Vec<String> = values.iter().map(|(n, _)| ident(n)).collect();
    let literals: Vec<String> = values.iter().map(|(_, v)| value(v.as_deref())).collect();
    format!("INSERT INTO {target} ({}) VALUES ({})", names.join(", "), literals.join(", "))
}

/// Inclui a linha. Tudo (o lock de metadados, a leitura das colunas e o `INSERT`) acontece numa
/// conexão e numa transação só, então a tabela não muda entre a conferência e a gravação.
pub fn insert_row(info: &ConnInfo, db: &str, table: &str, values: &[(String, Option<String>)]) -> DbResult<()> {
    let mut conn = writer(info)?;
    conn.query_drop("START TRANSACTION")?;
    let r = (|| {
        // o LIMIT 0 segura o lock de metadados até o COMMIT
        conn.query_drop(format!("SELECT * FROM {}.{} LIMIT 0", ident(db), ident(table)))?;
        let fields = read_insert_fields(&mut conn, db, table)?;
        check_insert(&fields, values)?;
        conn.query_drop(insert_sql(db, table, values))?;
        check_warnings(&mut conn)
    })();
    match r {
        Ok(()) => conn
            .query_drop("COMMIT")
            .map_err(|e| err(format!("Conexão perdida ao confirmar ({e}). Confira a tabela antes de tentar de novo."))),
        Err(e) => {
            _ = conn.query_drop("ROLLBACK");
            Err(explain_lock(e))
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

    #[test]
    fn insert_com_default() {
        assert_eq!(insert_sql("a", "t", &[]), "INSERT INTO `a`.`t` () VALUES ()");
        assert_eq!(
            insert_sql("a", "t", &[("n".into(), Some("x".into())), ("m".into(), None)]),
            "INSERT INTO `a`.`t` (`n`, `m`) VALUES ('x', NULL)"
        );
    }

    #[test]
    fn where_equals_escapa_e_trata_null() {
        assert_eq!(where_equals("id", Some("42"), true), "`id` = 42");
        assert_eq!(where_equals("id", Some("4e2x"), true), "`id` = '4e2x'");
        assert_eq!(where_equals("nome", Some("O'Neil"), false), "`nome` = 'O''Neil'");
        assert_eq!(where_equals("a`b", None, false), "`a``b` IS NULL");
        assert!(!where_equals("c", Some("a\\b"), false).contains('\\'));
    }

    #[test]
    fn quote_seguro_sem_barra_nem_nulo() {
        assert_eq!(quote("O'Brien"), "'O''Brien'");
        assert_eq!(quote("\\"), "CHAR(92 USING ascii)");
        assert_eq!(quote("\0"), "CHAR(0 USING ascii)");
        assert_eq!(quote("a\\\0b"), "CONCAT('a', CHAR(92, 0 USING ascii), 'b')");
        let sql = insert_sql("a", "t", &[("n".into(), Some("O'Brien \\ \0 x".into()))]);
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

    #[test]
    fn espera_de_lock_vira_mensagem_para_o_usuario() {
        let lock = DbError::from(mysql::Error::MySqlError(mysql::MySqlError {
            state: "HY000".into(),
            code: 1205,
            message: "Lock wait timeout exceeded".into(),
        }));
        assert!(explain_lock(lock).to_string().contains("Outra transação"));

        let syntax = DbError::from(mysql::Error::MySqlError(mysql::MySqlError {
            state: "42000".into(),
            code: 1064,
            message: "syntax".into(),
        }));
        assert!(matches!(explain_lock(syntax), DbError::Mysql(_)), "outros erros passam como estão");
    }

    #[test]
    fn grade_nao_edita_bit_nem_binario() {
        for ty in ["bit", "binary", "varbinary", "blob", "longblob", "geometry", "point"] {
            assert!(!editable_type(ty), "{ty} não deve ser editável pela grade");
        }
        for ty in ["int", "bigint", "decimal", "varchar", "date", "datetime", "json", "enum", "time"] {
            assert!(editable_type(ty), "{ty} deve ser editável");
        }
    }

    fn field(name: &str, nullable: bool, required: bool) -> InsertField {
        InsertField { name: name.into(), ty: "varchar(10)".into(), nullable, required }
    }

    #[test]
    fn insert_recusa_coluna_repetida_null_e_obrigatoria_faltando() {
        let fields = [field("id", false, true), field("obs", true, false)];
        let ok = [("id".to_string(), Some("1".to_string()))];
        assert!(check_insert(&fields, &ok).is_ok());

        let repetida = [("id".into(), Some("1".into())), ("id".into(), Some("2".into()))];
        assert!(check_insert(&fields, &repetida).unwrap_err().to_string().contains("mais de uma vez"));

        let nulo = [("id".into(), None)];
        assert!(check_insert(&fields, &nulo).unwrap_err().to_string().contains("não aceita NULL"));

        let so_obs = [("obs".into(), Some("x".into()))];
        assert!(check_insert(&fields, &so_obs).unwrap_err().to_string().contains("Informe um valor para id"));

        let desconhecida = [("nada".into(), Some("x".into()))];
        assert!(check_insert(&fields, &desconhecida).is_err());
    }
}
