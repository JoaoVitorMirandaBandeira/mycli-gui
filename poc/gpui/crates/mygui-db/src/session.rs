use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime};

use mygui_core::er::{ErColumn, ErTable, Origin as ErOrigin, Relation};
use mysql::Conn;
use mysql::consts::ColumnType;
use mysql::prelude::Queryable;

use crate::fk::FkLine;
use crate::value::{is_binary, row_cells};
use crate::{ColumnInfo, ConnInfo, DbResult, ForeignKey, Schema};

/// Uma linha: células formatadas como texto (`None` = NULL).
pub type Row = Box<[Option<Box<str>>]>;

/// De onde vem uma coluna do resultado (metadados do protocolo), para saber se dá para editar.
#[derive(Debug, Default, Clone)]
pub struct Origin {
    pub db: String,
    /// A tabela como a consulta a chama (o alias, se houver): separa `u1` de `u2` num auto-JOIN.
    pub table: String,
    pub org_table: String,
    pub name: String,
    pub org_name: String,
}

/// Um resultado: colunas e linhas já formatadas como texto.
#[derive(Debug, Default, Clone)]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub origins: Vec<Origin>,
    /// Coluna numérica (a grade alinha à direita, como a v1).
    pub numeric: Vec<bool>,
    /// Data ou instante (usado para sugerir eixo temporal no gráfico).
    pub temporal: Vec<bool>,
    /// Coluna do tipo `JSON`: só ela exige JSON válido ao editar.
    pub json: Vec<bool>,
    /// Coluna de bytes (`0x…` na grade): "Perguntar ao resultado" manda só o tamanho dela.
    pub binary: Vec<bool>,
    pub rows: Vec<Row>,
    pub truncated: bool,
    pub affected: u64,
    pub elapsed: Duration,
}

impl ResultSet {
    pub(crate) fn from_columns(cols: &[mysql::Column]) -> Self {
        Self {
            columns: cols.iter().map(|c| c.name_str().into_owned()).collect(),
            numeric: cols.iter().map(|c| is_numeric(c.column_type())).collect(),
            temporal: cols
                .iter()
                .map(|c| {
                    matches!(
                        c.column_type(),
                        ColumnType::MYSQL_TYPE_DATE
                            | ColumnType::MYSQL_TYPE_NEWDATE
                            | ColumnType::MYSQL_TYPE_DATETIME
                            | ColumnType::MYSQL_TYPE_DATETIME2
                            | ColumnType::MYSQL_TYPE_TIMESTAMP
                            | ColumnType::MYSQL_TYPE_TIMESTAMP2
                    )
                })
                .collect(),
            json: cols.iter().map(|c| c.column_type() == ColumnType::MYSQL_TYPE_JSON).collect(),
            binary: cols.iter().map(|c| is_binary(c.column_type(), c.flags(), c.character_set())).collect(),
            origins: cols
                .iter()
                .map(|c| Origin {
                    db: c.schema_str().into_owned(),
                    table: c.table_str().into_owned(),
                    org_table: c.org_table_str().into_owned(),
                    name: c.name_str().into_owned(),
                    org_name: c.org_name_str().into_owned(),
                })
                .collect(),
            ..Self::default()
        }
    }
}

fn is_numeric(t: ColumnType) -> bool {
    use ColumnType::*;
    matches!(
        t,
        MYSQL_TYPE_TINY
            | MYSQL_TYPE_SHORT
            | MYSQL_TYPE_LONG
            | MYSQL_TYPE_INT24
            | MYSQL_TYPE_LONGLONG
            | MYSQL_TYPE_FLOAT
            | MYSQL_TYPE_DOUBLE
            | MYSQL_TYPE_DECIMAL
            | MYSQL_TYPE_NEWDECIMAL
            | MYSQL_TYPE_YEAR
    )
}

/// Uma sessão por aba: a conexão e o id dela, para cancelar por outra conexão.
pub struct Session {
    info: ConnInfo,
    conn: Option<Conn>,
    /// Rótulo para a UI, p.ex. `MariaDB 10.11.6` (ver [`label_from_version`]).
    server_label: String,
    /// Início da última operação. `SystemTime` e não `Instant`: o relógio monotônico não anda com o
    /// notebook suspenso, e a VPN costuma cair nesse caso.
    usada_em: SystemTime,
}

impl Session {
    /// Abre a sessão. O rótulo inicial vem do handshake (provisório: MariaDB aparece como
    /// `MySQL 5.5.5`); [`Session::read_server_label`] troca pelo `VERSION()`, que diz a verdade.
    pub fn connect(info: &ConnInfo) -> DbResult<Self> {
        let conn = info.connect()?;
        let (a, b, c) = conn.server_version();
        let server_label = format!("MySQL {a}.{b}.{c}");
        Ok(Session { info: info.clone(), conn: Some(conn), server_label, usada_em: SystemTime::now() })
    }

    /// Lê `SELECT VERSION()` e guarda o rótulo `MySQL x.y.z` ou `MariaDB x.y.z`.
    pub fn read_server_label(&mut self) -> DbResult<()> {
        let raw: Option<String> = self.conn()?.query_first("SELECT VERSION()")?;
        self.server_label = label_from_version(&raw.unwrap_or_default());
        Ok(())
    }

    /// A cifra TLS da sessão (`SHOW SESSION STATUS LIKE 'Ssl_cipher'`); `None` = sem TLS (#23).
    pub fn ssl_cipher(&mut self) -> DbResult<Option<String>> {
        let row: Option<(String, String)> = self.conn()?.query_first("SHOW SESSION STATUS LIKE 'Ssl_cipher'")?;
        Ok(row.map(|(_, cipher)| cipher).filter(|c| !c.is_empty()))
    }

    pub(crate) fn conn(&mut self) -> DbResult<&mut Conn> {
        self.usada_em = SystemTime::now();
        match self.conn {
            Some(ref mut conn) => Ok(conn),
            None => {
                // o servidor não muda de sabor no meio da sessão: o rótulo fica como está
                let conn = self.info.connect()?;
                Ok(self.conn.insert(conn))
            }
        }
    }

    pub fn info(&self) -> &ConnInfo {
        &self.info
    }

    /// A sessão ainda mantém um socket aberto? (`false` após truncamento que descartou a conexão).
    pub fn is_connected(&self) -> bool {
        self.conn.is_some()
    }

    /// A conexão ainda responde?
    pub fn ping(&mut self) -> bool {
        self.conn.as_mut().is_some_and(|c| c.ping().is_ok())
    }

    /// Como [`Session::ping`], mas espera no máximo `limite` e não muda o `read_timeout` das consultas.
    pub fn ping_within(&mut self, limite: Duration) -> bool {
        self.conn.as_mut().is_some_and(|c| c.ping_within(limite).is_ok())
    }

    /// A última operação começou há mais que `limite`? Relógio que voltou conta como parada.
    pub fn parada_ha_mais_de(&self, limite: Duration) -> bool {
        !self.usada_em.elapsed().is_ok_and(|parada| parada <= limite)
    }

    /// O servidor diz que a sessão tem transação aberta (ver `Conn::in_transaction`).
    pub fn in_transaction(&self) -> bool {
        self.conn.as_ref().is_some_and(Conn::in_transaction)
    }

    pub fn connection_id(&self) -> u32 {
        self.conn.as_ref().map_or(0, Conn::connection_id)
    }

    /// `MySQL 8.4.0` ou `MariaDB 10.11.6`, o que a janela mostra no cabeçalho.
    pub fn server_label(&self) -> &str {
        &self.server_label
    }

    pub fn current_db(&mut self) -> DbResult<Option<String>> {
        Ok(self.conn()?.query_first::<Option<String>, _>("SELECT DATABASE()")?.flatten())
    }

    /// Roda uma instrução e devolve todos os resultados, cada um com no máximo `limit` linhas.
    /// Ao atingir `limit` e receber mais uma linha, interrompe imediatamente sem drenar o restante
    /// do result set pela rede e descarta o socket (como a v1); a próxima operação reconecta.
    pub fn query(&mut self, sql: &str, limit: usize) -> DbResult<Vec<ResultSet>> {
        self.query_inner(sql, limit, false)
    }

    /// Drena o resultado para preservar a mesma conexão após o limite: na transação manual e numa sessão
    /// com estado (USE, variáveis), que a conexão nova não refaz.
    pub fn query_in_transaction(&mut self, sql: &str, limit: usize) -> DbResult<Vec<ResultSet>> {
        self.query_inner(sql, limit, true)
    }

    fn query_inner(&mut self, sql: &str, limit: usize, keep_session: bool) -> DbResult<Vec<ResultSet>> {
        let start = Instant::now();
        let mut out = vec![];
        let mut truncated_any = false;
        {
            let conn = self.conn()?;
            let mut result = conn.query_iter(sql)?;
            while let Some(mut set) = result.iter() {
                let mut meta = ResultSet::from_columns(set.columns().as_ref());
                let affected = set.affected_rows();
                let mut rows = Vec::new();
                let mut truncated = false;
                for row in &mut set {
                    let row = row?;
                    if rows.len() == limit {
                        truncated = true;
                        if keep_session {
                            continue;
                        }
                        break;
                    }
                    rows.push(row_cells(row));
                }
                meta.rows = rows;
                meta.truncated = truncated;
                meta.affected = affected;
                meta.elapsed = start.elapsed();
                out.push(meta);
                if truncated && !keep_session {
                    // `ResultSet::drop` e `QueryResult::drop` drenam todos os pacotes restantes
                    // do socket. Esquecer ambos (contêm apenas `&mut Conn` e metadados das
                    // colunas) e derrubar `self.conn` logo abaixo fecha o socket imediatamente.
                    std::mem::forget(set);
                    truncated_any = true;
                    break;
                }
            }
            if truncated_any {
                std::mem::forget(result);
            }
        }
        if truncated_any {
            self.conn = None;
        }
        Ok(out)
    }

    /// Tabelas do banco atual (nome e tipo), sem colunas: ver [`Session::columns`].
    pub fn schema(&mut self) -> DbResult<Schema> {
        // conexão sem banco (o formulário de conexões não pede um): não há tabelas a listar, e
        // `SHOW FULL TABLES` falharia com o erro 1046
        let db: Option<Option<String>> = self.conn()?.query_first("SELECT DATABASE()")?;
        let Some(db) = db.flatten().filter(|d| !d.is_empty()) else { return Ok(Schema::default()) };
        let listed: Vec<(String, String)> = self.conn()?.query("SHOW FULL TABLES")?;
        Ok(Schema::from_listed(db, listed))
    }

    /// Colunas das tabelas pedidas (no máximo `COLUMNS_BATCH` por consulta), com o filtro por
    /// constantes para o MySQL usar os índices do `information_schema`, como a v1.
    /// Devolve (tabela, coluna) na ordem da tabela; o chamador guarda em `Schema::set_columns`.
    pub fn columns(&mut self, db: &str, tables: &[String]) -> DbResult<Vec<(String, ColumnInfo)>> {
        let mut out = vec![];
        for chunk in tables.chunks(COLUMNS_BATCH) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT table_name, column_name, column_type, column_key FROM information_schema.columns \
                 WHERE table_schema = ? AND table_name IN ({marks}) ORDER BY table_name, ordinal_position"
            );
            let mut params: Vec<mysql::Value> = vec![db.into()];
            params.extend(chunk.iter().map(|t| mysql::Value::from(t.as_str())));
            let rows: Vec<SchemaRow> = self.conn()?.exec(sql, params)?;
            // NULL nessas colunas (views quebradas, MariaDB) não derruba a lista: sem nome de
            // tabela a linha não tem onde entrar; o resto vira texto vazio
            out.extend(rows.into_iter().filter_map(|(table, column, ty, key)| {
                Some((
                    table?,
                    ColumnInfo::from_row(column.unwrap_or_default(), ty.unwrap_or_default(), key.unwrap_or_default()),
                ))
            }));
        }
        Ok(out)
    }
}

/// Tabelas por consulta em `columns` (o mesmo teto da v1).
const COLUMNS_BATCH: usize = 60;

impl Session {
    /// Bancos que o usuário enxerga, para o seletor do cabeçalho.
    pub fn databases(&mut self) -> DbResult<Vec<String>> {
        Ok(self.conn()?.query("SHOW DATABASES")?)
    }

    /// FKs que saem de `db.table`, numa consulta só. O filtro é por constantes para o MySQL
    /// usar os índices do `information_schema` (como a v1).
    pub fn foreign_keys(&mut self, db: &str, table: &str) -> DbResult<Vec<ForeignKey>> {
        let rows: Vec<FkRow> = self.conn()?.exec(
            "SELECT k.table_schema, k.table_name, k.constraint_name, k.column_name, k.referenced_table_schema, \
             k.referenced_table_name, k.referenced_column_name, r.delete_rule, r.update_rule \
             FROM information_schema.key_column_usage k \
             JOIN information_schema.referential_constraints r ON r.constraint_schema = k.constraint_schema \
             AND r.constraint_name = k.constraint_name AND r.table_name = k.table_name \
             WHERE k.table_schema = ? AND k.table_name = ? AND k.referenced_table_name IS NOT NULL \
             ORDER BY k.constraint_name, k.ordinal_position",
            (db, table),
        )?;
        Ok(ForeignKey::group(exact_fk_rows(rows, db, table)))
    }

    /// O que liga as colunas de `db.table` a um registro: as FKs declaradas, as deduzidas pelo
    /// nome (`sentence_id` → PK de `sentence`, quando o banco não declara a FK) e a PK da própria
    /// tabela. Três consultas ao `information_schema`, filtradas por constantes.
    pub fn links(&mut self, db: &str, table: &str) -> DbResult<Vec<ForeignKey>> {
        let mut out = self.foreign_keys(db, table)?;
        let rows: Vec<(Option<String>, Option<String>)> = self.conn()?.exec(
            "SELECT table_name, column_name FROM information_schema.columns \
             WHERE table_schema = ? AND table_name = ? ORDER BY ordinal_position",
            (db, table),
        )?;
        let columns: Vec<String> =
            rows.into_iter().filter(|(t, _)| t.as_deref() == Some(table)).filter_map(|(_, c)| c).collect();
        let mut wanted: Vec<String> = vec![table.to_string()];
        wanted.extend(columns.iter().flat_map(|c| crate::fk::candidate_tables(c)));
        wanted.sort();
        wanted.dedup();
        let marks = vec!["?"; wanted.len()].join(",");
        let mut params: Vec<mysql::Value> = vec![db.into()];
        params.extend(wanted.iter().map(|t| mysql::Value::from(t.as_str())));
        let rows: Vec<(Option<String>, Option<String>)> = self.conn()?.exec(
            format!(
                "SELECT table_name, column_name FROM information_schema.key_column_usage \
                 WHERE table_schema = ? AND constraint_name = 'PRIMARY' AND table_name IN ({marks}) \
                 ORDER BY table_name, ordinal_position"
            ),
            params,
        )?;
        let mut pks: HashMap<String, Vec<String>> = HashMap::new();
        for (t, c) in rows {
            if let (Some(t), Some(c)) = (t, c) {
                pks.entry(t).or_default().push(c);
            }
        }
        let extra = crate::fk::inferred_links(db, table, &columns, &out, &pks);
        out.extend(extra);
        Ok(out)
    }
}

impl Session {
    /// O mapa de `db` (#38): tabelas com as colunas, FKs declaradas e as ligações deduzidas pelo
    /// nome. Duas consultas ao `information_schema` do banco inteiro, só quando o usuário pede.
    pub fn er_map(&mut self, db: &str) -> DbResult<(Vec<ErTable>, Vec<Relation>)> {
        let rows: Vec<ErColumnRow> = self.conn()?.exec(
            "SELECT table_schema, table_name, column_name, column_type, column_key \
                 FROM information_schema.columns WHERE table_schema = ? ORDER BY table_name, ordinal_position",
            (db,),
        )?;
        let mut tables: Vec<ErTable> = vec![];
        // pelo nome exato: conforme `lower_case_table_names` e a colação, o filtro do servidor
        // pode não diferenciar caixa e trazer `App` junto de `app`
        for (schema, table, column, ty, key) in rows {
            let (Some(table), Some(column)) = (table, column) else { continue };
            if schema.as_deref() != Some(db) {
                continue;
            }
            let key = key.unwrap_or_default();
            let col =
                ErColumn { name: column, ty: ty.unwrap_or_default(), primary: key == "PRI", indexed: !key.is_empty() };
            match tables.iter_mut().rev().find(|t| t.name == table) {
                Some(t) => t.columns.push(col),
                None => tables.push(ErTable { name: table, columns: vec![col] }),
            }
        }
        let rows: Vec<FkMapRow> = self.conn()?.exec(
            "SELECT table_schema, table_name, constraint_name, column_name, referenced_table_schema, \
             referenced_table_name, referenced_column_name FROM information_schema.key_column_usage \
             WHERE table_schema = ? AND referenced_table_name IS NOT NULL \
             ORDER BY table_name, constraint_name, ordinal_position",
            (db,),
        )?;
        let mut relations = declared_relations(rows, db);
        relations.extend(mygui_core::er::infer(&tables, &relations));
        Ok((tables, relations))
    }
}

/// Coluna de `er_map`: esquema, tabela, coluna, tipo e chave, cada um anulável.
type ErColumnRow = (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);

/// Linha de `er_map`: esquema e tabela de origem, restrição, coluna e a referência (esquema,
/// tabela, coluna).
type FkMapRow = (String, String, String, String, String, String, String);

/// FKs declaradas de `db` como ligações do mapa, agrupando as compostas por (tabela, restrição).
/// Só as que apontam para o próprio banco (o mapa é de um banco) e pelo nome exato do esquema.
fn declared_relations(rows: Vec<FkMapRow>, db: &str) -> Vec<Relation> {
    let mut out: Vec<Relation> = vec![];
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for (schema, table, name, column, ref_schema, ref_table, ref_column) in rows {
        if schema != db || ref_schema != db {
            continue;
        }
        let key = (table.clone(), name);
        match index.get(&key) {
            Some(&i) => {
                out[i].from_columns.push(column);
                out[i].to_columns.push(ref_column);
            }
            None => {
                index.insert(key, out.len());
                out.push(Relation {
                    from: table,
                    from_columns: vec![column],
                    to: ref_table,
                    to_columns: vec![ref_column],
                    origin: ErOrigin::Declared,
                });
            }
        }
    }
    out
}

/// Linha de `schema`: tabela, coluna, tipo e chave, cada uma anulável (NULL no `information_schema`).
type SchemaRow = (Option<String>, Option<String>, Option<String>, Option<String>);

/// Linha de `foreign_keys`: esquema e tabela de origem, restrição, coluna, referência (banco, tabela,
/// coluna) e as regras de exclusão e atualização.
type FkRow = (String, String, String, String, String, String, String, String, String);

/// Fica só o que é de `db.table` pelo nome exato. Conforme `lower_case_table_names` e a colação,
/// o `information_schema` pode comparar nomes sem diferença de caixa, e `Users` e `users` voltam
/// juntos do filtro do servidor.
fn exact_fk_rows(rows: Vec<FkRow>, db: &str, table: &str) -> Vec<FkLine> {
    rows.into_iter().filter(|r| r.0 == db && r.1 == table).map(|r| (r.2, r.3, r.4, r.5, r.6, r.7, r.8)).collect()
}

/// `VERSION()` → `MySQL 8.4.0` ou `MariaDB 10.11.6`. O MariaDB 10.x põe `5.5.5-` na frente por
/// compatibilidade com o MySQL 5.5 (`5.5.5-10.11.6-MariaDB`); esse prefixo sai antes de ler o número.
fn label_from_version(raw: &str) -> String {
    let raw = raw.trim();
    let mariadb = raw.to_ascii_lowercase().contains("mariadb");
    let flavor = if mariadb { "MariaDB" } else { "MySQL" };
    let number = match raw.strip_prefix("5.5.5-") {
        Some(rest) if mariadb => rest,
        _ => raw,
    };
    let end = number.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(number.len());
    let digits = number[..end].trim_end_matches('.');
    if digits.is_empty() { flavor.to_string() } else { format!("{flavor} {digits}") }
}

/// Resultado de "Testar conexão": o servidor (`MariaDB 10.11.6`) e o tempo de uma ida e volta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionTest {
    pub server: String,
    pub latency: Duration,
}

/// Conecta, lê a versão e mede um `ping`, sem guardar nada: a prova de que os dados funcionam.
pub fn test_connection(info: &ConnInfo) -> DbResult<ConnectionTest> {
    let mut session = Session::connect(info)?;
    // se a leitura falhar, fica o rótulo provisório do handshake; o teste em si passou
    _ = session.read_server_label();
    let start = Instant::now();
    session.conn()?.ping()?;
    Ok(ConnectionTest { server: session.server_label().to_string(), latency: start.elapsed() })
}

/// Cancela a consulta em andamento de uma sessão, por outra conexão (`KILL QUERY`).
/// Conecta sem `db_name` (funciona mesmo se o banco da aba tiver sido removido) e com timeouts curtos.
pub fn kill_query(info: &ConnInfo, connection_id: u32) -> DbResult<()> {
    if connection_id == 0 {
        return Ok(());
    }
    info.connect_kill()?.query_drop(format!("KILL QUERY {connection_id}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::thread;

    use super::*;

    #[test]
    fn ligacoes_declaradas_do_mapa() {
        let r = |schema: &str, t: &str, n: &str, c: &str, rs: &str, rt: &str, rc: &str| -> FkMapRow {
            (schema.into(), t.into(), n.into(), c.into(), rs.into(), rt.into(), rc.into())
        };
        let got = declared_relations(
            vec![
                r("app", "itens", "fk_par", "a", "app", "pares", "x"),
                r("app", "itens", "fk_par", "b", "app", "pares", "y"),
                r("app", "itens", "fk_ped", "pedido_id", "app", "pedidos", "id"),
                r("App", "itens", "fk_outro", "c", "App", "pares", "x"),
                r("app", "itens", "fk_fora", "d", "outro", "t", "id"),
            ],
            "app",
        );
        assert_eq!(got.len(), 2);
        assert_eq!(
            (got[0].from_columns.clone(), got[0].to_columns.clone()),
            (vec!["a".into(), "b".into()], vec!["x".into(), "y".into()])
        );
        assert_eq!(got[1].to, "pedidos");
        assert_eq!(got[1].origin, ErOrigin::Declared);
    }
    use crate::DbError;

    #[test]
    fn rotulo_do_servidor_mysql_e_mariadb() {
        assert_eq!(label_from_version("8.4.0"), "MySQL 8.4.0");
        assert_eq!(label_from_version("8.0.36-0ubuntu0.22.04.1"), "MySQL 8.0.36");
        assert_eq!(label_from_version("5.5.5"), "MySQL 5.5.5");
        assert_eq!(label_from_version("10.11.6-MariaDB"), "MariaDB 10.11.6");
        assert_eq!(label_from_version("5.5.5-10.11.6-MariaDB"), "MariaDB 10.11.6");
        assert_eq!(label_from_version("5.5.5-10.11.6-MariaDB-1:10.11.6+maria~ubu2204"), "MariaDB 10.11.6");
        assert_eq!(label_from_version("11.4.2-MariaDB-log"), "MariaDB 11.4.2");
        // sem número legível cai no nome do servidor, sem panic
        assert_eq!(label_from_version(""), "MySQL");
        assert_eq!(label_from_version("MariaDB"), "MariaDB");
    }

    #[test]
    fn fk_so_do_nome_exato_da_tabela() {
        let row = |schema: &str, table: &str, name: &str| {
            (
                schema.into(),
                table.into(),
                name.into(),
                "col".into(),
                "app".into(),
                "ref".into(),
                "id".into(),
                "CASCADE".into(),
                "RESTRICT".into(),
            )
        };
        // o servidor devolve `Users` e `users` juntos (colação sem diferença de caixa)
        let rows = vec![
            row("app", "Users", "fk_u"),
            row("app", "users", "FK_users"),
            row("app", "users", "fk_users_2"),
            row("outra", "users", "fk_outro_banco"),
        ];
        let kept = exact_fk_rows(rows, "app", "users");
        let names: Vec<&str> = kept.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(names, ["FK_users", "fk_users_2"]);
    }

    fn write_packet(stream: &mut TcpStream, seq: u8, payload: &[u8]) -> std::io::Result<()> {
        let len = payload.len();
        let header = [(len & 0xff) as u8, ((len >> 8) & 0xff) as u8, ((len >> 16) & 0xff) as u8, seq];
        stream.write_all(&header)?;
        stream.write_all(payload)?;
        stream.flush()
    }

    fn read_packet(stream: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
        let mut header = [0u8; 4];
        stream.read_exact(&mut header)?;
        let len = (header[0] as usize) | ((header[1] as usize) << 8) | ((header[2] as usize) << 16);
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload)?;
        Ok((header[3], payload))
    }

    fn lenenc_str(buf: &mut Vec<u8>, s: &[u8]) {
        assert!(s.len() < 251);
        buf.push(s.len() as u8);
        buf.extend_from_slice(s);
    }

    fn col_def_packet(name: &str) -> Vec<u8> {
        let mut p = Vec::new();
        lenenc_str(&mut p, b"def");
        lenenc_str(&mut p, b"");
        lenenc_str(&mut p, b"");
        lenenc_str(&mut p, b"");
        lenenc_str(&mut p, name.as_bytes());
        lenenc_str(&mut p, name.as_bytes());
        p.push(0x0c);
        p.extend_from_slice(&33u16.to_le_bytes()); // utf8
        p.extend_from_slice(&255u32.to_le_bytes());
        p.push(0xfd); // VAR_STRING
        p.extend_from_slice(&0u16.to_le_bytes());
        p.push(0);
        p.extend_from_slice(&[0, 0]);
        p
    }

    fn ok_packet() -> Vec<u8> {
        vec![0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00]
    }

    fn eof_packet() -> Vec<u8> {
        vec![0xfe, 0x00, 0x00, 0x02, 0x00]
    }

    fn err_packet(code: u16, state: &str, msg: &str) -> Vec<u8> {
        let mut p = vec![0xff];
        p.extend_from_slice(&code.to_le_bytes());
        p.push(b'#');
        p.extend_from_slice(state.as_bytes());
        p.extend_from_slice(msg.as_bytes());
        p
    }

    /// Executa handshake MySQL v10 e devolve o `db_name` enviado pelo cliente (se houver).
    fn server_handshake(stream: &mut TcpStream, conn_id: u32) -> std::io::Result<Option<String>> {
        let mut hs = Vec::new();
        hs.push(10); // protocol v10
        hs.extend_from_slice(b"8.0.36-mock\0");
        hs.extend_from_slice(&conn_id.to_le_bytes());
        hs.extend_from_slice(b"12345678");
        hs.push(0);
        // CLIENT_LONG_PASSWORD | CLIENT_CONNECT_WITH_DB | CLIENT_PROTOCOL_41 | CLIENT_TRANSACTIONS | CLIENT_SECURE_CONNECTION
        hs.extend_from_slice(&0xa209u16.to_le_bytes());
        hs.push(45); // utf8mb4
        hs.extend_from_slice(&0x0002u16.to_le_bytes());
        // CLIENT_PLUGIN_AUTH
        hs.extend_from_slice(&0x0008u16.to_le_bytes());
        hs.push(21);
        hs.extend_from_slice(&[0u8; 10]);
        hs.extend_from_slice(b"123456789012\0");
        hs.extend_from_slice(b"mysql_native_password\0");
        write_packet(stream, 0, &hs)?;

        let (_, resp) = read_packet(stream)?;
        let flags = u32::from_le_bytes([resp[0], resp[1], resp[2], resp[3]]);
        let mut i = 32; // flags(4) + max_packet(4) + charset(1) + reserved(23)
        while i < resp.len() && resp[i] != 0 {
            i += 1;
        }
        i += 1; // null após user
        if i < resp.len() {
            let auth_len = resp[i] as usize;
            i += 1 + auth_len;
        }
        let db = if (flags & 0x0008) != 0 && i < resp.len() {
            let start = i;
            while i < resp.len() && resp[i] != 0 {
                i += 1;
            }
            Some(String::from_utf8_lossy(&resp[start..i]).into_owned())
        } else {
            None
        };

        write_packet(stream, 2, &ok_packet())?;

        // `mysql::Conn::new` consulta `SELECT @@max_allowed_packet` e, em loopback, `SELECT @@socket`.
        for _ in 0..2 {
            let (_, cmd) = read_packet(stream)?;
            assert_eq!(cmd[0], 0x03); // COM_QUERY
            let sql = String::from_utf8_lossy(&cmd[1..]);
            write_packet(stream, 1, &[1])?;
            if sql.contains("max_allowed_packet") {
                write_packet(stream, 2, &col_def_packet("@@max_allowed_packet"))?;
                write_packet(stream, 3, &eof_packet())?;
                let mut row = Vec::new();
                lenenc_str(&mut row, b"16777216");
                write_packet(stream, 4, &row)?;
                write_packet(stream, 5, &eof_packet())?;
            } else {
                write_packet(stream, 2, &col_def_packet("@@socket"))?;
                write_packet(stream, 3, &eof_packet())?;
                write_packet(stream, 4, &[0x00])?; // string vazia (sem unix socket)
                write_packet(stream, 5, &eof_packet())?;
            }
        }
        Ok(db)
    }

    fn mock_info(port: u16, db: Option<&str>) -> ConnInfo {
        let url = match db {
            Some(name) => format!("mysql://root@127.0.0.1:{port}/{name}"),
            None => format!("mysql://root@127.0.0.1:{port}"),
        };
        ConnInfo::from_url(&url).unwrap()
    }

    #[test]
    fn truncamento_para_imediatamente_sem_drenar_e_reconecta() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let next_id = Arc::new(AtomicU32::new(100));
        let rows_sent = Arc::new(AtomicUsize::new(0));
        let rows_sent_srv = rows_sent.clone();
        let next_id_srv = next_id.clone();

        let server = thread::spawn(move || {
            // Conexão 1: envia 5 linhas e depois BLOQUEIA tentando detectar que o cliente fechou o socket
            // (se o cliente drenasse todas as 100.000 linhas, o teste falharia / estouraria o contador).
            let (mut s1, _) = listener.accept().unwrap();
            let id1 = next_id_srv.fetch_add(1, Ordering::SeqCst);
            let _ = server_handshake(&mut s1, id1).unwrap();
            let (_, cmd) = read_packet(&mut s1).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s1, 1, &[1]).unwrap();
            write_packet(&mut s1, 2, &col_def_packet("v")).unwrap();
            write_packet(&mut s1, 3, &eof_packet()).unwrap();
            let mut seq = 4u8;
            // Envia exatamente `limit + 1` (= 4) linhas, depois aguarda o cliente fechar sem enviar EOF:
            // se o cliente tentasse drenar o result set, ficaria bloqueado esperando a linha 5!
            for n in 0..4 {
                let mut row = Vec::new();
                lenenc_str(&mut row, format!("r{n}").as_bytes());
                write_packet(&mut s1, seq, &row).unwrap();
                seq = seq.wrapping_add(1);
                rows_sent_srv.fetch_add(1, Ordering::SeqCst);
            }
            // Espera fechamento do socket pelo cliente (ou COM_QUIT seguido de EOF)
            let _ = s1.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = [0u8; 64];
            while let Ok(n) = s1.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }

            // Conexão 2: reconexão automática após truncamento, sem truncar (exatamente 2 linhas)
            let (mut s2, _) = listener.accept().unwrap();
            let id2 = next_id_srv.fetch_add(1, Ordering::SeqCst);
            let _ = server_handshake(&mut s2, id2).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s2, 1, &[1]).unwrap();
            write_packet(&mut s2, 2, &col_def_packet("v")).unwrap();
            write_packet(&mut s2, 3, &eof_packet()).unwrap();
            let mut r0 = Vec::new();
            lenenc_str(&mut r0, b"ok1");
            write_packet(&mut s2, 4, &r0).unwrap();
            let mut r1 = Vec::new();
            lenenc_str(&mut r1, b"ok2");
            write_packet(&mut s2, 5, &r1).unwrap();
            write_packet(&mut s2, 6, &eof_packet()).unwrap();
            let _ = read_packet(&mut s2);
        });

        let info = mock_info(port, Some("demo"));
        let mut session = Session::connect(&info).unwrap();
        assert_eq!(session.connection_id(), 100);

        let started = Instant::now();
        let sets = session.query("SELECT * FROM tabela_gigante", 3).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "truncamento não pode drenar o socket");
        assert_eq!(sets.len(), 1);
        assert!(sets[0].truncated);
        assert_eq!(sets[0].rows.len(), 3);
        assert_eq!(rows_sent.load(Ordering::SeqCst), 4);
        assert!(!session.is_connected());
        assert_eq!(session.connection_id(), 0);
        assert!(!session.ping());

        // Próxima consulta reconecta automaticamente em uma nova conexão e preserva o socket
        let sets2 = session.query("SELECT 'ok'", 2).unwrap();
        assert!(!sets2[0].truncated);
        assert_eq!(sets2[0].rows.len(), 2);
        assert!(session.is_connected());
        assert_eq!(session.connection_id(), 101);

        drop(session);
        server.join().unwrap();
    }

    #[test]
    fn kill_query_conecta_sem_db_name() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let db = server_handshake(&mut s, 77).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(cmd[0], 0x03);
            let sql = String::from_utf8_lossy(&cmd[1..]).into_owned();
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            let _ = read_packet(&mut s);
            (db, sql)
        });

        let info = mock_info(port, Some("banco_removido"));
        kill_query(&info, 42).unwrap();
        let (db, sql) = server.join().unwrap();
        assert_eq!(db, None);
        assert_eq!(sql, "KILL QUERY 42");
    }

    #[test]
    fn erro_1317_do_servidor_retorna_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = server_handshake(&mut s, 55).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s, 1, &err_packet(1317, "70100", "Query execution was interrupted")).unwrap();
            let _ = read_packet(&mut s);
        });

        let info = mock_info(port, None);
        let mut session = Session::connect(&info).unwrap();
        let err = session.query("SELECT SLEEP(10)", 10).unwrap_err();
        assert!(matches!(err, DbError::Cancelled));
        assert_eq!(err.to_string(), "Consulta cancelada");

        drop(session);
        server.join().unwrap();
    }

    #[test]
    fn edit_preserva_cancelled_em_erro_1317() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = server_handshake(&mut s, 66).unwrap();

            // 1. check_edit_table: erro 1317 em `innodb_trx` -> DbError::Cancelled
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(cmd[0], 0x03);
            assert!(String::from_utf8_lossy(&cmd[1..]).contains("innodb_trx"));
            write_packet(&mut s, 1, &err_packet(1317, "70100", "Query execution was interrupted")).unwrap();

            // 2. check_edit_table: `innodb_trx` vazio + erro 1317 em `SHOW CREATE TABLE` -> DbError::Cancelled
            let _ = read_packet(&mut s).unwrap();
            write_packet(&mut s, 1, &[1]).unwrap();
            write_packet(&mut s, 2, &col_def_packet("1")).unwrap();
            write_packet(&mut s, 3, &eof_packet()).unwrap();
            write_packet(&mut s, 4, &eof_packet()).unwrap();
            let (_, show_cmd) = read_packet(&mut s).unwrap();
            assert!(String::from_utf8_lossy(&show_cmd[1..]).starts_with("SHOW CREATE TABLE"));
            write_packet(&mut s, 1, &err_packet(1317, "70100", "Query execution was interrupted")).unwrap();

            // 3. check_edit_table: erro não-cancelamento em `SHOW CREATE TABLE` -> DbError::Edit
            let _ = read_packet(&mut s).unwrap();
            write_packet(&mut s, 1, &[1]).unwrap();
            write_packet(&mut s, 2, &col_def_packet("1")).unwrap();
            write_packet(&mut s, 3, &eof_packet()).unwrap();
            write_packet(&mut s, 4, &eof_packet()).unwrap();
            let _ = read_packet(&mut s).unwrap();
            write_packet(&mut s, 1, &err_packet(1146, "42S02", "Table doesn't exist")).unwrap();

            // 4. table_edit: erro 1317 em `COM_STMT_PREPARE` -> DbError::Cancelled
            let (_, prep_cmd) = read_packet(&mut s).unwrap();
            assert_eq!(prep_cmd[0], 0x16);
            write_packet(&mut s, 1, &err_packet(1317, "70100", "Query execution was interrupted")).unwrap();

            let _ = read_packet(&mut s);
        });

        let info = mock_info(port, Some("demo"));
        let mut session = Session::connect(&info).unwrap();

        let e1 = session.check_edit_table(Some("demo"), "itens").unwrap_err();
        assert!(matches!(e1, DbError::Cancelled), "esperava Cancelled em innodb_trx, veio {e1:?}");

        let e2 = session.check_edit_table(Some("demo"), "itens").unwrap_err();
        assert!(matches!(e2, DbError::Cancelled), "esperava Cancelled em SHOW CREATE TABLE, veio {e2:?}");

        let e3 = session.check_edit_table(Some("demo"), "itens").unwrap_err();
        assert!(matches!(e3, DbError::Edit(ref m) if m == "A definição da tabela está indisponível."), "{e3:?}");

        let e4 = session.table_edit("demo", "itens", &["id".into()]).unwrap_err();
        assert!(matches!(e4, DbError::Cancelled), "esperava Cancelled em table_edit, veio {e4:?}");

        drop(session);
        server.join().unwrap();
    }

    #[test]
    fn read_timeout_destrava_query_e_ping_em_conexao_silenciosa() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let mut held = Vec::new();
            // 3 conexões silenciosas após o handshake: query, ping e kill_query
            for id in 10..13 {
                let (mut s, _) = listener.accept().unwrap();
                let _ = server_handshake(&mut s, id).unwrap();
                let _ = read_packet(&mut s);
                // Mantém o socket aberto sem responder (simula queda silenciosa de VPN)
                held.push(s);
            }
            thread::sleep(Duration::from_millis(400));
            drop(held);
        });

        let info = mock_info(port, None);
        let short = info.opts().read_timeout(Some(Duration::from_millis(150)));
        let conn = Conn::new(short.clone()).unwrap();
        let mut s_query =
            Session { info: info.clone(), server_label: "MySQL".into(), conn: Some(conn), usada_em: SystemTime::now() };
        let t0 = Instant::now();
        let err = s_query.query("SELECT 1", 10).unwrap_err();
        assert!(err.is_connectivity_error(), "{err:?}");
        assert!(t0.elapsed() < Duration::from_secs(2));

        let conn2 = Conn::new(short).unwrap();
        let mut s_ping = Session {
            info: info.clone(),
            server_label: "MySQL".into(),
            conn: Some(conn2),
            usada_em: SystemTime::now(),
        };
        let t1 = Instant::now();
        assert!(!s_ping.ping());
        assert!(t1.elapsed() < Duration::from_secs(2));

        let short_kill = info.kill_opts().read_timeout(Some(Duration::from_millis(150)));
        let t2 = Instant::now();
        let err_kill: DbError =
            Conn::new(short_kill).and_then(|mut c| c.query_drop("KILL QUERY 99")).unwrap_err().into();
        assert!(err_kill.is_connectivity_error(), "{err_kill:?}");
        assert!(t2.elapsed() < Duration::from_secs(2));

        server.join().unwrap();
    }
}
