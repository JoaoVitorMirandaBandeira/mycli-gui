//! A sessão de uma aba e a execução em segundo plano (a interface nunca espera o banco).
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use mygui_db::{ConnInfo, DbResult, ForeignKey, ResultSet, Session, kill_query};

pub enum Answer {
    Sets(Vec<ResultSet>),
    Plan(serde_json::Value),
    ForeignKeys(Vec<ForeignKey>),
}

pub enum Request {
    Query { sql: String, limit: usize },
    Explain { sql: String },
    ForeignKeys { db: String, table: String },
}

/// Aberta na primeira execução; uma por aba, para uma aba não esperar a outra.
#[derive(Clone)]
pub struct Runner {
    info: Arc<ConnInfo>,
    session: Arc<Mutex<Option<Session>>>,
    connection_id: Arc<AtomicU32>,
}

impl Runner {
    pub fn new(info: Arc<ConnInfo>) -> Self {
        Runner { info, session: Arc::default(), connection_id: Arc::default() }
    }

    /// A sessão foi aberta com estes dados? (troca de conexão ou de banco cria um `Arc` novo)
    pub fn uses(&self, info: &Arc<ConnInfo>) -> bool {
        Arc::ptr_eq(&self.info, info)
    }

    /// Bloqueia: chamar fora da thread da interface.
    pub fn execute(&self, request: Request) -> DbResult<Answer> {
        let mut guard = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        let session = match guard.as_mut() {
            Some(s) => s,
            None => {
                let s = Session::connect(&self.info)?;
                self.connection_id.store(s.connection_id(), Ordering::Relaxed);
                guard.insert(s)
            }
        };
        let r = match request {
            Request::Query { sql, limit } => session.query(&sql, limit).map(Answer::Sets),
            Request::Explain { sql } => session.explain(&sql).map(Answer::Plan),
            Request::ForeignKeys { db, table } => session.foreign_keys(&db, &table).map(Answer::ForeignKeys),
        };
        if r.is_err() && !session.ping() {
            *guard = None; // a conexão caiu: a próxima execução reconecta
        }
        r
    }

    /// Cancela a execução em andamento por outra conexão (`KILL QUERY`). Bloqueia.
    pub fn cancel(&self) {
        let id = self.connection_id.load(Ordering::Relaxed);
        if id != 0 {
            _ = kill_query(&self.info, id);
        }
    }
}
