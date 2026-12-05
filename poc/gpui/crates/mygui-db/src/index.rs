//! Índices de uma tabela: criar (modal da v1) e excluir. O DDL faz commit implícito, então roda
//! numa conexão própria, com `lock_wait_timeout` curto para não ficar preso atrás de um lock de
//! metadados, e sem mexer na transação da aba.
use mysql::prelude::Queryable;

use crate::edit::ident;
use crate::{ConnInfo, DbError, DbResult};

/// Tamanho máximo do nome de um índice no MySQL.
const NAME_MAX: usize = 64;

/// Segundos que o DDL espera por um lock antes de desistir.
const LOCK_WAIT_SECS: u32 = 10;

fn refused(msg: &str) -> DbError {
    DbError::Edit(msg.to_string())
}

/// Um índice a criar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIndex {
    pub db: String,
    pub table: String,
    pub name: String,
    /// Colunas na ordem do índice.
    pub columns: Vec<String>,
    pub unique: bool,
}

impl NewIndex {
    /// `CREATE [UNIQUE] INDEX nome ON banco.tabela (colunas)`, depois de conferir as entradas
    /// (as mesmas regras do `create_index` da v1).
    pub fn sql(&self) -> DbResult<String> {
        let plain = |s: &str| !s.is_empty() && !s.contains('\0');
        if !plain(&self.db) || !plain(&self.table) {
            return Err(refused("Tabela inválida"));
        }
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > NAME_MAX || name.contains('\0') {
            return Err(refused("Informe um nome de índice com até 64 caracteres."));
        }
        let distinct = self.columns.iter().enumerate().all(|(i, c)| !self.columns[..i].contains(c));
        if self.columns.is_empty() || !self.columns.iter().all(|c| plain(c)) || !distinct {
            return Err(refused("Selecione uma ou mais colunas diferentes."));
        }
        let cols: Vec<String> = self.columns.iter().map(|c| ident(c)).collect();
        Ok(format!(
            "CREATE {}INDEX {} ON {}.{} ({})",
            if self.unique { "UNIQUE " } else { "" },
            ident(name),
            ident(&self.db),
            ident(&self.table),
            cols.join(", ")
        ))
    }
}

/// `ALTER TABLE banco.tabela DROP INDEX nome` (ou `DROP PRIMARY KEY` para o índice `PRIMARY`).
pub fn drop_index_sql(db: &str, table: &str, name: &str) -> DbResult<String> {
    if [db, table, name].iter().any(|s| s.is_empty() || s.contains('\0')) {
        return Err(refused("Índice inválido"));
    }
    let target = format!("{}.{}", ident(db), ident(table));
    Ok(if name == "PRIMARY" {
        format!("ALTER TABLE {target} DROP PRIMARY KEY")
    } else {
        format!("ALTER TABLE {target} DROP INDEX {}", ident(name))
    })
}

/// Roda um DDL de índice numa conexão separada. Conexão perdida no meio vira uma mensagem que
/// manda conferir os índices: o servidor pode ter aplicado a mudança.
fn run_ddl(info: &ConnInfo, sql: &str, verb: &str) -> DbResult<()> {
    let mut conn = info.connect()?;
    conn.query_drop(format!("SET SESSION lock_wait_timeout = {LOCK_WAIT_SECS}"))?;
    conn.query_drop(sql).map_err(|e| {
        let e = DbError::from(e);
        if e.is_connectivity_error() {
            DbError::Edit(format!("Conexão perdida durante {verb}. Confira os índices antes de tentar novamente."))
        } else {
            e
        }
    })
}

pub fn create_index(info: &ConnInfo, index: &NewIndex) -> DbResult<()> {
    run_ddl(info, &index.sql()?, "a criação")
}

pub fn drop_index(info: &ConnInfo, db: &str, table: &str, name: &str) -> DbResult<()> {
    run_ddl(info, &drop_index_sql(db, table, name)?, "a exclusão")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(name: &str, columns: &[&str], unique: bool) -> NewIndex {
        NewIndex {
            db: "app".into(),
            table: "pe`dido".into(),
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
        }
    }

    #[test]
    fn cria_indice_na_ordem_das_colunas() {
        assert_eq!(
            index("ix_a", &["b", "a"], true).sql().unwrap(),
            "CREATE UNIQUE INDEX `ix_a` ON `app`.`pe``dido` (`b`, `a`)"
        );
        assert_eq!(index(" ix ", &["a"], false).sql().unwrap(), "CREATE INDEX `ix` ON `app`.`pe``dido` (`a`)");
    }

    #[test]
    fn recusa_entradas_invalidas() {
        assert!(index("", &["a"], false).sql().is_err());
        assert!(index("   ", &["a"], false).sql().is_err());
        assert!(index(&"x".repeat(65), &["a"], false).sql().is_err());
        assert!(index(&"é".repeat(64), &["a"], false).sql().is_ok());
        assert!(index("ix", &[], false).sql().is_err());
        assert!(index("ix", &["a", "a"], false).sql().is_err());
        assert!(index("ix", &["a\0"], false).sql().is_err());
    }

    #[test]
    fn exclui_indice_e_chave_primaria() {
        assert_eq!(drop_index_sql("app", "t", "ix`a").unwrap(), "ALTER TABLE `app`.`t` DROP INDEX `ix``a`");
        assert_eq!(drop_index_sql("app", "t", "PRIMARY").unwrap(), "ALTER TABLE `app`.`t` DROP PRIMARY KEY");
        assert!(drop_index_sql("app", "t", "").is_err());
    }
}
