//! Leituras do `information_schema` para descrever uma tabela de fora da janela (modo MCP, #41):
//! índices, quem aponta para ela e a trava de somente leitura da sessão.
use mysql::prelude::Queryable;

use crate::{DbResult, ForeignKey, LinkKind, Session};

/// Um índice da tabela, com as colunas na ordem do índice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexInfo {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
}

/// Uma FK de outra tabela que aponta para a tabela descrita: `db.table` e a FK como ela é
/// declarada lá (`columns` são as de `table`; `ref_*`, as da tabela descrita).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingFk {
    pub db: String,
    pub table: String,
    pub fk: ForeignKey,
}

/// Linha de `incoming_foreign_keys`: banco, tabela, restrição, coluna, banco/tabela/coluna
/// referenciados e as regras de exclusão e atualização.
type IncomingRow = (String, String, String, String, String, String, String, String, String);

/// Linha de `indexes`: tabela, índice, `non_unique` e coluna (anuláveis no MariaDB).
type IndexRow = (Option<String>, Option<String>, Option<i64>, Option<String>);

impl Session {
    /// Prepara a sessão para consultas de fora do app (modo MCP): tira `NO_BACKSLASH_ESCAPES` e
    /// `ANSI_QUOTES` do `sql_mode` (o servidor passa a ler os textos como o filtro do app leu), liga
    /// `SET SESSION TRANSACTION READ ONLY` (o servidor recusa escrita que escape do filtro) e põe um
    /// teto de `MCP_STATEMENT_SECS` por instrução. Vale para a conexão atual; quem reconecta precisa
    /// chamar de novo.
    pub fn set_read_only(&mut self) -> DbResult<()> {
        let conn = self.conn()?;
        let mode: Option<String> = conn.query_first("SELECT @@SESSION.sql_mode")?;
        let mode = mode.unwrap_or_default();
        let kept = safe_sql_mode(&mode);
        if kept != mode {
            conn.exec_drop("SET SESSION sql_mode = ?", (kept,))?;
        }
        conn.query_drop("SET SESSION TRANSACTION READ ONLY")?;
        // MySQL: `max_execution_time` (ms, só SELECT); MariaDB: `max_statement_time` (s). Cada
        // servidor recusa a variável do outro: o erro é esperado e não derruba a sessão.
        _ = conn.query_drop(format!("SET SESSION max_execution_time = {}", MCP_STATEMENT_SECS * 1000));
        _ = conn.query_drop(format!("SET SESSION max_statement_time = {MCP_STATEMENT_SECS}"));
        Ok(())
    }

    /// Índices de `db.table`, na ordem do nome (o `PRIMARY` vem como os outros).
    pub fn indexes(&mut self, db: &str, table: &str) -> DbResult<Vec<IndexInfo>> {
        let rows: Vec<IndexRow> = self.conn()?.exec(
            "SELECT table_name, index_name, non_unique, column_name FROM information_schema.statistics \
             WHERE table_schema = ? AND table_name = ? ORDER BY index_name, seq_in_index",
            (db, table),
        )?;
        Ok(group_indexes(
            rows.into_iter()
                .filter(|r| r.0.as_deref() == Some(table))
                .filter_map(|(_, n, u, c)| Some((n?, u.unwrap_or(1) == 0, c.unwrap_or_default()))),
        ))
    }

    /// FKs (de qualquer banco) que apontam para `db.table`.
    pub fn incoming_foreign_keys(&mut self, db: &str, table: &str) -> DbResult<Vec<IncomingFk>> {
        let rows: Vec<IncomingRow> = self.conn()?.exec(
            "SELECT k.table_schema, k.table_name, k.constraint_name, k.column_name, k.referenced_table_schema, \
             k.referenced_table_name, k.referenced_column_name, r.delete_rule, r.update_rule \
             FROM information_schema.key_column_usage k \
             JOIN information_schema.referential_constraints r ON r.constraint_schema = k.constraint_schema \
             AND r.constraint_name = k.constraint_name AND r.table_name = k.table_name \
             WHERE k.referenced_table_schema = ? AND k.referenced_table_name = ? \
             ORDER BY k.table_schema, k.table_name, k.constraint_name, k.ordinal_position",
            (db, table),
        )?;
        // o filtro do servidor ignora a caixa no Linux: fica só o nome exato
        Ok(group_incoming(rows.into_iter().filter(|r| r.4 == db && r.5 == table)))
    }
}

/// Teto de tempo por instrução numa sessão preparada por [`Session::set_read_only`].
pub const MCP_STATEMENT_SECS: u64 = 30;

/// Modos que mudam como o texto é lido: os dois de verdade e as combinações que ligam
/// `ANSI_QUOTES` (o MariaDB mostra `ANSI`, `ORACLE`… sem expandir, e eles valeriam de novo).
const TEXT_MODES: [&str; 8] =
    ["NO_BACKSLASH_ESCAPES", "ANSI_QUOTES", "ANSI", "DB2", "MAXDB", "MSSQL", "ORACLE", "POSTGRESQL"];

/// `sql_mode` sem [`TEXT_MODES`].
fn safe_sql_mode(mode: &str) -> String {
    mode.split(',')
        .map(str::trim)
        .filter(|m| !m.is_empty() && !TEXT_MODES.iter().any(|t| m.eq_ignore_ascii_case(t)))
        .collect::<Vec<_>>()
        .join(",")
}

fn group_indexes(rows: impl IntoIterator<Item = (String, bool, String)>) -> Vec<IndexInfo> {
    let mut out: Vec<IndexInfo> = vec![];
    for (name, unique, column) in rows {
        match out.iter_mut().find(|i| i.name == name) {
            Some(i) => i.columns.push(column),
            None => out.push(IndexInfo { name, unique, columns: vec![column] }),
        }
    }
    out
}

fn group_incoming(rows: impl IntoIterator<Item = IncomingRow>) -> Vec<IncomingFk> {
    let mut out: Vec<IncomingFk> = vec![];
    for (db, table, name, column, ref_db, ref_table, ref_column, on_delete, on_update) in rows {
        match out.iter_mut().find(|i| i.db == db && i.table == table && i.fk.name == name) {
            Some(i) => {
                i.fk.columns.push(column);
                i.fk.ref_columns.push(ref_column);
            }
            None => out.push(IncomingFk {
                db,
                table,
                fk: ForeignKey {
                    name,
                    columns: vec![column],
                    ref_db,
                    ref_table,
                    ref_columns: vec![ref_column],
                    on_delete,
                    on_update,
                    kind: LinkKind::Declared,
                },
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_mode_seguro_tira_so_os_modos_de_leitura_de_texto() {
        assert_eq!(
            safe_sql_mode(
                "REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,NO_BACKSLASH_ESCAPES,STRICT_TRANS_TABLES"
            ),
            "REAL_AS_FLOAT,PIPES_AS_CONCAT,IGNORE_SPACE,STRICT_TRANS_TABLES"
        );
        assert_eq!(safe_sql_mode("PIPES_AS_CONCAT,ANSI,oracle,STRICT_ALL_TABLES"), "PIPES_AS_CONCAT,STRICT_ALL_TABLES");
        assert_eq!(safe_sql_mode(""), "");
        assert_eq!(safe_sql_mode("STRICT_TRANS_TABLES"), "STRICT_TRANS_TABLES");
    }

    #[test]
    fn indices_juntam_colunas_na_ordem() {
        let got = group_indexes([
            ("PRIMARY".to_string(), true, "id".to_string()),
            ("ix_ab".to_string(), false, "a".to_string()),
            ("ix_ab".to_string(), false, "b".to_string()),
        ]);
        assert_eq!(got.len(), 2);
        assert!(got[0].unique && !got[1].unique);
        assert_eq!(got[1].columns, ["a", "b"]);
    }

    #[test]
    fn fks_de_entrada_separam_tabela_e_restricao() {
        let row = |t: &str, n: &str, c: &str, rc: &str| -> IncomingRow {
            let s = |x: &str| x.to_string();
            (s("app"), s(t), s(n), s(c), s("app"), s("pedidos"), s(rc), s("CASCADE"), s("RESTRICT"))
        };
        let got = group_incoming([
            row("itens", "fk_pedido", "pedido_id", "id"),
            row("itens", "fk_pedido", "pedido_loja", "loja"),
            row("pagamentos", "fk_pedido", "pedido_id", "id"),
        ]);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].table.as_str(), got[0].fk.columns.len()), ("itens", 2));
        assert_eq!(got[0].fk.ref_columns, ["id", "loja"]);
        assert_eq!(got[1].table, "pagamentos");
        assert_eq!(got[1].fk.on_delete, "CASCADE");
    }
}
