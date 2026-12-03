//! A sessão de uma aba e a execução em segundo plano (a interface nunca espera o banco).
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use mygui_core::sql::{ColumnOrigin, select_source, select_target_parts, statements};
use mygui_db::{ConnInfo, DbResult, ForeignKey, ResultSet, Session, TableEdit, kill_query};

/// O que dá para fazer pela grade com o resultado (como o `edit`, `insert_target` e
/// `edit_reason` da v1).
#[derive(Debug, Default)]
pub struct Editable {
    /// Alterar e excluir linhas: `SELECT *` de uma tabela InnoDB com chave primária.
    pub table: Option<TableEdit>,
    /// Incluir linhas: `(banco, tabela)`.
    pub insert: Option<(String, String)>,
    /// Por que não dá para editar.
    pub reason: Option<String>,
}

pub enum Answer {
    /// Os resultados e, para o último com colunas, o que dá para editar.
    Sets(Vec<ResultSet>, Editable),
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

    /// Conexão das gravações pela grade (cada uma abre a sua).
    pub fn info(&self) -> &Arc<ConnInfo> {
        &self.info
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
            Request::Query { sql, limit } => session.query(&sql, limit).map(|sets| {
                let editable = match sets.iter().rfind(|s| !s.columns.is_empty()) {
                    Some(set) => editable(session, &sql, set),
                    None => Editable::default(),
                };
                Answer::Sets(sets, editable)
            }),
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

/// A regra do `run_query` da v1 para o resultado de uma instrução só: o texto diz a tabela
/// (`tests/spec/editable-select.json`), os metadados das colunas confirmam e o banco confere a
/// tabela (permanente, sem transação aberta na aba, InnoDB com chave primária).
fn editable(session: &mut Session, sql: &str, set: &ResultSet) -> Editable {
    let mut out = Editable::default();
    let single = match statements(sql) {
        Ok(list) if list.len() == 1 => sql[list[0].from..list[0].body_end].trim().to_string(),
        _ => return out,
    };
    let is_select = single.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("select"));
    let only_star = "A edição direta está disponível em SELECT * de uma única tabela.";
    let Some((target_db, target_table, star)) = select_target_parts(&single) else {
        out.reason = is_select.then(|| only_star.into());
        return out;
    };
    let eligible = session.check_edit_table(target_db.as_deref(), &target_table);
    let origins: Vec<ColumnOrigin> = set
        .origins
        .iter()
        .map(|o| ColumnOrigin { db: &o.db, org_table: &o.org_table, name: &o.name, org_name: &o.org_name })
        .collect();
    let Some((db, table)) = select_source(&origins) else {
        out.reason = Some(only_star.into());
        return out;
    };
    if eligible.is_ok() {
        out.insert = Some((db.clone(), table.clone()));
    }
    if !star {
        out.reason = Some(only_star.into());
    } else if set.rows.is_empty() {
        out.reason = Some("A consulta não retornou linhas para editar.".into());
    } else if set.truncated {
        out.reason = Some("Use LIMIT para carregar o resultado completo antes de editar.".into());
    } else if let Err(reason) = eligible {
        out.reason = Some(reason);
    } else {
        match session.table_edit(&db, &table, &set.columns) {
            Ok(edit) => out.table = Some(edit),
            Err(reason) => out.reason = Some(reason),
        }
    }
    out
}
