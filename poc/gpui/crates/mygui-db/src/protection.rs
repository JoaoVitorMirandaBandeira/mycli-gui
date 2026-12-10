//! Primitivas da sessão para o modo protegido da interface.
use mysql::prelude::Queryable as _;

use crate::{DbError, DbResult, Session};

impl Session {
    /// Liga somente leitura sem mudar o dialeto SQL nem os timeouts do editor.
    pub fn set_transaction_read_only(&mut self) -> DbResult<()> {
        self.conn()?.query_drop("SET SESSION TRANSACTION READ ONLY")?;
        Ok(())
    }

    pub fn begin_read_only_transaction(&mut self) -> DbResult<()> {
        self.conn()?.query_drop("START TRANSACTION READ ONLY")?;
        Ok(())
    }

    pub fn begin_manual_transaction(&mut self) -> DbResult<()> {
        self.conn()?.query_drop("START TRANSACTION")?;
        Ok(())
    }

    pub fn finish_manual_transaction(&mut self, commit: bool) -> DbResult<()> {
        self.conn()?.query_drop(if commit { "COMMIT" } else { "ROLLBACK" })?;
        Ok(())
    }

    /// O botão Rollback só deve prometer controle para tabelas transacionais.
    pub fn require_transactional_table(&mut self, db: Option<&str>, table: &str) -> DbResult<()> {
        let engine: Option<Option<String>> = self.conn()?.exec_first(
            "SELECT t.engine FROM information_schema.tables t JOIN information_schema.engines e ON t.engine = e.engine \
             WHERE BINARY t.table_schema = BINARY COALESCE(?, DATABASE()) AND BINARY t.table_name = BINARY ? AND e.transactions = 'YES'",
            (db, table),
        )?;
        if engine.flatten().is_none() {
            return Err(DbError::Edit(format!(
                "A transação manual exige uma tabela transacional identificável. Confira o alvo “{table}”."
            )));
        }
        Ok(())
    }
}
