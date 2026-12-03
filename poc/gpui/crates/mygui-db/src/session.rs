use std::time::{Duration, Instant};

use mysql::Conn;
use mysql::consts::ColumnType;
use mysql::prelude::Queryable;

use crate::value::cell;
use crate::{ConnInfo, DbError, DbResult, ForeignKey, Schema};

/// Uma linha: células formatadas como texto (`None` = NULL).
pub type Row = Box<[Option<Box<str>>]>;

/// De onde vem uma coluna do resultado (metadados do protocolo), para saber se dá para editar.
#[derive(Debug, Default, Clone)]
pub struct Origin {
    pub db: String,
    pub org_table: String,
    pub name: String,
    pub org_name: String,
}

/// Um resultado: colunas e linhas já formatadas como texto.
#[derive(Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub origins: Vec<Origin>,
    /// Coluna numérica (a grade alinha à direita, como a v1).
    pub numeric: Vec<bool>,
    pub rows: Vec<Row>,
    pub truncated: bool,
    pub affected: u64,
    pub elapsed: Duration,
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
    conn: Conn,
}

impl Session {
    pub fn connect(info: &ConnInfo) -> DbResult<Self> {
        Ok(Session { info: info.clone(), conn: Conn::new(info.opts())? })
    }

    pub(crate) fn conn(&mut self) -> &mut Conn {
        &mut self.conn
    }

    pub fn info(&self) -> &ConnInfo {
        &self.info
    }

    /// A conexão ainda responde?
    pub fn ping(&mut self) -> bool {
        self.conn.ping().is_ok()
    }

    pub fn connection_id(&self) -> u32 {
        self.conn.connection_id()
    }

    pub fn server_version(&self) -> String {
        let (a, b, c) = self.conn.server_version();
        format!("{a}.{b}.{c}")
    }

    pub fn current_db(&mut self) -> DbResult<Option<String>> {
        Ok(self.conn.query_first::<Option<String>, _>("SELECT DATABASE()")?.flatten())
    }

    /// Roda uma instrução e devolve todos os resultados, cada um com no máximo `limit` linhas.
    pub fn query(&mut self, sql: &str, limit: usize) -> DbResult<Vec<ResultSet>> {
        let start = Instant::now();
        let mut out = vec![];
        let mut result = self.conn.query_iter(sql)?;
        while let Some(set) = result.iter() {
            let columns = set.columns().as_ref().iter().map(|c| c.name_str().into_owned()).collect();
            let numeric = set.columns().as_ref().iter().map(|c| is_numeric(c.column_type())).collect();
            let origins = set
                .columns()
                .as_ref()
                .iter()
                .map(|c| Origin {
                    db: c.schema_str().into_owned(),
                    org_table: c.org_table_str().into_owned(),
                    name: c.name_str().into_owned(),
                    org_name: c.org_name_str().into_owned(),
                })
                .collect();
            let affected = set.affected_rows();
            let mut rows = Vec::new();
            let mut truncated = false;
            for row in set {
                let row = row?;
                if rows.len() == limit {
                    truncated = true;
                    continue; // o resto é descartado ao ler o fim do resultado
                }
                rows.push(row.unwrap().into_iter().map(cell).collect());
            }
            out.push(ResultSet { columns, origins, numeric, rows, truncated, affected, elapsed: start.elapsed() });
        }
        Ok(out)
    }

    /// `EXPLAIN FORMAT=JSON` da instrução, sem executá-la.
    pub fn explain(&mut self, sql: &str) -> DbResult<serde_json::Value> {
        let target = mygui_core::sql::explain_target_with_mode(sql, self.conn.no_backslash_escape())
            .map_err(|e| DbError::Explain(e.0))?;
        let json: Option<String> = self.conn.query_first(format!("EXPLAIN FORMAT=JSON {target}"))?;
        Ok(serde_json::from_str(&json.ok_or(DbError::EmptyPlan)?)?)
    }

    /// Tabelas do banco atual e colunas de cada uma.
    pub fn schema(&mut self) -> DbResult<Schema> {
        let rows: Vec<(String, String, String, String)> = self.conn.query(
            "SELECT c.table_name, c.column_name, c.column_type, c.column_key FROM information_schema.columns c \
             WHERE c.table_schema = DATABASE() ORDER BY c.table_name, c.ordinal_position",
        )?;
        Ok(Schema::from_rows(rows))
    }
}

impl Session {
    /// Bancos que o usuário enxerga, para o seletor do cabeçalho.
    pub fn databases(&mut self) -> DbResult<Vec<String>> {
        Ok(self.conn.query("SHOW DATABASES")?)
    }

    /// FKs que saem de `db.table`, numa consulta só. O filtro é por constantes para o MySQL
    /// usar os índices do `information_schema` (como a v1).
    pub fn foreign_keys(&mut self, db: &str, table: &str) -> DbResult<Vec<ForeignKey>> {
        let rows = self.conn.exec(
            "SELECT k.constraint_name, k.column_name, k.referenced_table_schema, k.referenced_table_name, \
             k.referenced_column_name FROM information_schema.key_column_usage k \
             WHERE k.table_schema = ? AND k.table_name = ? AND k.referenced_table_name IS NOT NULL \
             ORDER BY k.constraint_name, k.ordinal_position",
            (db, table),
        )?;
        Ok(ForeignKey::group(rows))
    }
}

/// Cancela a consulta em andamento de uma sessão, por outra conexão (`KILL QUERY`).
pub fn kill_query(info: &ConnInfo, connection_id: u32) -> DbResult<()> {
    Conn::new(info.opts())?.query_drop(format!("KILL QUERY {connection_id}"))?;
    Ok(())
}
