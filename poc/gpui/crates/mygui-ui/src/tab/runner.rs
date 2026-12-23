//! A sessão de uma aba e a execução em segundo plano (a interface nunca espera o banco).
use std::sync::{Arc, Mutex, PoisonError};

use mygui_core::sql::production::{ManualSql, manual_sql};
use mygui_core::sql::{ColumnOrigin, allowed_on_read_only, select_source, select_target_parts, statements};
use mygui_db::{
    ConnInfo, DbError, DbResult, ForeignKey, Measure, PlanReport, ResultSet, Session, TableEdit, kill_query,
};

/// O que dá para fazer pela grade com o resultado (como o `edit`, `insert_target` e
/// `edit_reason` da v1).
#[derive(Debug, Default)]
pub struct Editable {
    /// Alterar e excluir linhas: `SELECT *` de uma tabela InnoDB com chave primária.
    pub table: Option<TableEdit>,
    /// Incluir linhas: `(banco, tabela)`. Vale também em resultado cortado: a tabela é conferida antes da consulta.
    pub insert: Option<(String, String)>,
    /// Por que não dá para editar.
    pub reason: Option<String>,
}

pub enum Answer {
    /// Os resultados e, para o último com colunas, o que dá para editar.
    Sets(Vec<ResultSet>, Editable),
    Plan(Box<PlanReport>),
    Measure(Measure),
    ForeignKeys(Vec<ForeignKey>),
}

#[derive(Clone)]
pub enum Request {
    Query {
        sql: String,
        limit: usize,
    },
    Explain {
        sql: String,
    },
    /// "Medir de verdade": executa a consulta de leitura com `EXPLAIN ANALYZE`.
    Measure {
        sql: String,
    },
    ForeignKeys {
        db: String,
        table: String,
    },
    FinishTransaction {
        commit: bool,
    },
}

impl Request {
    /// Dá para repetir sozinho depois que a conexão cai? Só leitura (`SELECT`/`SHOW`/`EXPLAIN`…).
    pub fn is_read_only(&self) -> bool {
        match self {
            Request::Query { sql, .. } => mygui_core::sql::is_read_only(sql),
            Request::Explain { .. } | Request::ForeignKeys { .. } => true,
            Request::Measure { .. } | Request::FinishTransaction { .. } => false,
        }
    }
}

/// Ação devolvida por [`Runner::request_cancel`] para a aba saber como cancelar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelAction {
    /// Sessão já conectada: enviar `KILL QUERY <id>` em outra conexão.
    Kill(u32),
    /// Ainda em `Session::connect`: nenhuma consulta foi enviada ao servidor.
    AbortConnect,
    /// Nenhuma execução cancelável em andamento.
    None,
}

#[derive(Default)]
struct ActiveState {
    /// `connection_id` da sessão ativa (`0` quando desconectada ou ainda conectando).
    connection_id: u32,
    /// Identificador da execução do usuário em andamento (`0` quando ociosa).
    active_run: u64,
    /// Usuário solicitou cancelamento para `active_run`.
    cancelled: bool,
    /// Próximo identificador de execução.
    next_run: u64,
    transaction: Option<usize>,
    closed: bool,
}

struct RunGuard<'a> {
    state: &'a Mutex<ActiveState>,
    run_id: Option<u64>,
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.run_id {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if st.active_run == id {
                st.active_run = 0;
                st.cancelled = false;
            }
        }
    }
}

/// Aberta na primeira execução; uma por aba, para uma aba não esperar a outra.
#[derive(Clone)]
pub struct Runner {
    info: Arc<ConnInfo>,
    read_only: bool,
    manual: bool,
    session: Arc<Mutex<Option<Session>>>,
    state: Arc<Mutex<ActiveState>>,
}

impl Runner {
    #[cfg(test)]
    pub fn new(info: Arc<ConnInfo>) -> Self {
        Self::protected(info, false, false)
    }

    pub fn protected(info: Arc<ConnInfo>, read_only: bool, manual: bool) -> Self {
        Runner { info, read_only, manual: manual && !read_only, session: Arc::default(), state: Arc::default() }
    }

    pub fn policy(&self) -> (bool, bool) {
        (self.read_only, self.manual)
    }

    pub fn transaction(&self) -> Option<usize> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).transaction
    }

    fn set_transaction(&self, pending: Option<usize>) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).transaction = pending;
    }

    pub fn close(&self) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            state.transaction = None;
        }
        // Se há uma operação em andamento, execute_once fecha a conexão ao terminar.
        if let Ok(mut guard) = self.session.try_lock() {
            *guard = None;
        }
    }

    /// A sessão foi aberta com estes dados? (troca de conexão ou de banco cria um `Arc` novo)
    pub fn uses(&self, info: &Arc<ConnInfo>) -> bool {
        Arc::ptr_eq(&self.info, info)
    }

    /// Conexão das gravações pela grade (cada uma abre a sua).
    pub fn info(&self) -> &Arc<ConnInfo> {
        &self.info
    }

    /// `connection_id` atual (`0` quando desconectada).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn connection_id(&self) -> u32 {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).connection_id
    }

    /// Registra uma execução cancelável pelo usuário antes de disparar o trabalho em segundo plano.
    pub fn begin_run(&self) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.next_run += 1;
        let id = st.next_run;
        st.active_run = id;
        st.cancelled = false;
        id
    }

    /// Desfaz um `begin_run` cuja execução não chegou a começar.
    pub fn end_run(&self, run_id: u64) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if st.active_run == run_id {
            st.active_run = 0;
            st.cancelled = false;
        }
    }

    fn is_cancelled(&self, run_id: Option<u64>) -> bool {
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.closed || run_id.is_some_and(|id| st.active_run == id && st.cancelled)
    }

    pub(super) fn set_connection_id(&self, id: u32) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).connection_id = id;
    }

    fn ensure_connected<'a>(&self, guard: &'a mut Option<Session>, run_id: Option<u64>) -> DbResult<&'a mut Session> {
        if self.is_cancelled(run_id) {
            return Err(DbError::Cancelled);
        }
        if guard.as_ref().is_some_and(|s| !s.is_connected()) {
            *guard = None;
            self.set_connection_id(0);
        }
        if guard.is_none() {
            let mut s = match Session::connect(&self.info) {
                Ok(s) => s,
                Err(e) => {
                    return Err(if self.is_cancelled(run_id) { DbError::Cancelled } else { e });
                }
            };
            if self.read_only {
                s.set_transaction_read_only()?;
            }
            // Publica `connection_id` e checa cancelamento sob o mesmo lock para evitar
            // corrida com `request_cancel()` durante o `Session::connect()`.
            {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if st.closed || run_id.is_some_and(|id| st.active_run == id && st.cancelled) {
                    st.connection_id = 0;
                    return Err(DbError::Cancelled);
                }
                st.connection_id = s.connection_id();
            }
            *guard = Some(s);
        }
        Ok(guard.as_mut().expect("sessão conectada"))
    }

    /// Bloqueia: chamar fora da thread da interface. Se a conexão cair no meio de uma leitura, a
    /// sessão é refeita e a leitura repetida uma vez; uma escrita nunca é repetida (o servidor
    /// pode ter aplicado antes de a conexão cair) e o erro avisa isso.
    pub fn execute(&self, run_id: Option<u64>, request: Request) -> DbResult<Answer> {
        let _run_guard = RunGuard { state: &self.state, run_id };
        let was_transaction = self.transaction().is_some();
        let read_only = request.is_read_only() && !was_transaction;
        let (first, lost) = self.execute_once(run_id, request.clone());
        if !lost {
            return first;
        }
        if read_only && !self.is_cancelled(run_id) {
            return self.execute_once(run_id, request).0;
        }
        match first {
            Err(e) if !read_only => Err(DbError::ConnectionLost(e.to_string())),
            other => other,
        }
    }

    /// Uma tentativa; o `bool` diz que o transporte caiu (a sessão já foi descartada).
    fn execute_once(&self, run_id: Option<u64>, request: Request) -> (DbResult<Answer>, bool) {
        let mut guard = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_cancelled(run_id) {
            return (Err(DbError::Cancelled), false);
        }
        let mut transport_err = false;
        let r = self.run_request(&mut guard, run_id, request, &mut transport_err);
        let closed = self.state.lock().unwrap_or_else(PoisonError::into_inner).closed;
        let drop_session = closed
            || match guard.as_mut() {
                None => true,
                Some(session) => !session.is_connected() || transport_err || (r.is_err() && !session.ping()),
            };
        if drop_session {
            *guard = None; // a conexão caiu ou foi descartada no truncamento: a próxima execução reconecta
            self.set_transaction(None);
            self.set_connection_id(0);
        } else if let Some(session) = guard.as_ref() {
            self.set_connection_id(session.connection_id());
        }
        drop(guard);
        if self.state.lock().unwrap_or_else(PoisonError::into_inner).closed {
            self.close();
        }
        (r, transport_err)
    }

    fn run_request(
        &self,
        guard: &mut Option<Session>,
        run_id: Option<u64>,
        request: Request,
        transport_err: &mut bool,
    ) -> DbResult<Answer> {
        match request {
            Request::Query { sql, limit } => {
                let (pre, query_res) = match self.insert_precheck(guard, run_id, &sql) {
                    Ok(pre) => (pre, self.query(guard, run_id, &sql, limit)),
                    Err(e) => (None, Err(e)),
                };
                match query_res {
                    Ok(_) if self.is_cancelled(run_id) => {
                        if guard.as_ref().is_some_and(|s| !s.is_connected()) {
                            *guard = None;
                            self.set_connection_id(0);
                        }
                        Err(DbError::Cancelled)
                    }
                    Ok(sets) => {
                        if guard.as_ref().is_some_and(|s| !s.is_connected()) {
                            *guard = None;
                            self.set_connection_id(0);
                        }
                        let ed = match sets.iter().rfind(|s| !s.columns.is_empty()) {
                            Some(_) if self.read_only || self.manual => Ok(Editable {
                                reason: Some(
                                    if self.read_only {
                                        "Conexão somente leitura."
                                    } else {
                                        "Use o editor SQL para gravar durante o modo transação manual."
                                    }
                                    .into(),
                                ),
                                ..Editable::default()
                            }),
                            Some(set) => self.editable(guard, run_id, &sql, set, pre),
                            None => Ok(Editable::default()),
                        };
                        match ed {
                            Err(e) => Err(if self.is_cancelled(run_id) { DbError::Cancelled } else { e }),
                            Ok(_) if self.is_cancelled(run_id) => Err(DbError::Cancelled),
                            Ok(editable) => Ok(Answer::Sets(sets, editable)),
                        }
                    }
                    Err(e) => {
                        *transport_err = e.is_connectivity_error();
                        Err(if self.is_cancelled(run_id) { DbError::Cancelled } else { e })
                    }
                }
            }
            Request::Explain { sql } => {
                let explain_res = self.ensure_connected(guard, run_id)?.explain(&sql);
                match explain_res {
                    Ok(_) if self.is_cancelled(run_id) => Err(DbError::Cancelled),
                    Ok(report) => Ok(Answer::Plan(Box::new(report))),
                    Err(e) => {
                        *transport_err = e.is_connectivity_error();
                        Err(if self.is_cancelled(run_id) { DbError::Cancelled } else { e })
                    }
                }
            }
            Request::Measure { sql } => {
                let measure_res =
                    self.ensure_connected(guard, run_id)?.measure_query(&sql, &|| self.is_cancelled(run_id));
                match measure_res {
                    Ok(_) if self.is_cancelled(run_id) => Err(DbError::Cancelled),
                    Ok(m) => Ok(Answer::Measure(m)),
                    Err(e) => {
                        *transport_err = e.is_connectivity_error();
                        Err(if self.is_cancelled(run_id) { DbError::Cancelled } else { e })
                    }
                }
            }
            Request::FinishTransaction { commit } => {
                if self.transaction().is_none() {
                    return Err(DbError::Edit("Não há transação aberta nesta aba.".into()));
                }
                let session = guard
                    .as_mut()
                    .filter(|s| s.is_connected())
                    .ok_or_else(|| DbError::Edit("A sessão da transação foi encerrada.".into()))?;
                let result = session.finish_manual_transaction(commit);
                self.set_transaction(None);
                if let Err(error) = result {
                    *transport_err = error.is_connectivity_error();
                    *guard = None;
                    return Err(error);
                }
                Ok(Answer::Sets(Vec::new(), Editable::default()))
            }
            Request::ForeignKeys { db, table } => {
                self.ensure_connected(guard, run_id)?.links(&db, &table).map(Answer::ForeignKeys).inspect_err(|e| {
                    *transport_err = e.is_connectivity_error();
                })
            }
        }
    }

    fn query(
        &self,
        guard: &mut Option<Session>,
        run_id: Option<u64>,
        sql: &str,
        limit: usize,
    ) -> DbResult<Vec<ResultSet>> {
        if self.read_only && !allowed_on_read_only(sql) {
            return Err(DbError::Edit("A conexão está em somente leitura.".into()));
        }
        if !self.manual {
            return self.ensure_connected(guard, run_id)?.query(sql, limit);
        }
        let kind = manual_sql(sql).ok_or_else(|| DbError::Edit(
            "O modo manual aceita consultas de leitura e DML de uma tabela. Use Commit/Rollback para encerrar a transação; para outros comandos, desligue o modo manual.".into()
        ))?;
        let pending = self.transaction();
        if pending.is_some() && kind == ManualSql::Standalone {
            return Err(DbError::Edit("Encerre a transação antes de trocar de banco ou alterar a estrutura.".into()));
        }
        if pending.is_some() && !guard.as_ref().is_some_and(Session::is_connected) {
            self.set_transaction(None);
            return Err(DbError::Edit("A sessão da transação foi encerrada.".into()));
        }
        let session = self.ensure_connected(guard, run_id)?;
        let write = if let ManualSql::Write { db, table } = &kind {
            session.require_transactional_table(db.as_deref(), table)?;
            if pending.is_none() {
                session.begin_manual_transaction()?;
                self.set_transaction(Some(0));
            }
            true
        } else {
            false
        };
        if self.transaction().is_none() {
            if kind == ManualSql::Standalone {
                return session.query(sql, limit);
            }
            session.begin_read_only_transaction()?;
            let result = session.query_in_transaction(sql, limit);
            let ended = session.finish_manual_transaction(false);
            if ended.is_err() {
                *guard = None;
            }
            return result.and_then(|sets| ended.map(|()| sets));
        }
        let result =
            if self.is_cancelled(run_id) { Err(DbError::Cancelled) } else { session.query_in_transaction(sql, limit) };
        match result {
            Ok(sets) if !self.is_cancelled(run_id) => {
                if write {
                    self.set_transaction(Some(pending.unwrap_or_default() + 1));
                }
                Ok(sets)
            }
            result => {
                let error = result.err().unwrap_or(DbError::Cancelled);
                // Em MySQL/MariaDB alguns erros encerram a transação inteira. Fazemos rollback
                // também nos demais, para nunca apresentar escritas cuja situação é incerta.
                let rolled_back = session.finish_manual_transaction(false).is_ok();
                self.set_transaction(None);
                if !rolled_back {
                    *guard = None;
                }
                if error.is_connectivity_error() || error.is_senha_expirada() || matches!(error, DbError::Cancelled) {
                    Err(error)
                } else {
                    Err(DbError::Edit(format!("Transação encerrada após erro: {error}")))
                }
            }
        }
    }

    /// A regra do `run_query` da v1 para o resultado de uma instrução só: o texto diz a tabela
    /// (`tests/spec/editable-select.json`), os metadados das colunas confirmam e o banco confere a
    /// tabela (permanente, sem transação aberta na aba, InnoDB com chave primária). `pre` é a
    /// conferência feita antes da consulta por [`Runner::insert_precheck`].
    fn editable(
        &self,
        guard: &mut Option<Session>,
        run_id: Option<u64>,
        sql: &str,
        set: &ResultSet,
        pre: Option<Result<(), String>>,
    ) -> DbResult<Editable> {
        let mut out = Editable::default();
        let single = match statements(sql) {
            Ok(list) if list.len() == 1 => sql[list[0].from..list[0].body_end].trim().to_string(),
            _ => return Ok(out),
        };
        let is_select = single.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("select"));
        let only_star = "A edição direta está disponível em SELECT * de uma única tabela.";
        let Some((_, _, star)) = select_target_parts(&single) else {
            out.reason = is_select.then(|| only_star.into());
            return Ok(out);
        };
        let origins: Vec<ColumnOrigin> = set
            .origins
            .iter()
            .map(|o| ColumnOrigin { db: &o.db, org_table: &o.org_table, name: &o.name, org_name: &o.org_name })
            .collect();
        let Some((db, table)) = select_source(&origins) else {
            out.reason = Some(only_star.into());
            return Ok(out);
        };
        // Sem conferência prévia não há inclusão nem edição (a aba só lê, ou é manual: não chega aqui).
        let Some(pre) = pre else { return Ok(out) };
        // Resultado truncado já descartou o socket em `Session::query`: a inclusão usa a conferência de
        // antes da consulta, e a edição não reconecta só para ver metadados de uma grade que não pode
        // ser editada, preservando a mensagem esperada.
        if set.truncated {
            if pre.is_ok() {
                out.insert = Some((db, table));
            }
            out.reason = Some(if !star {
                only_star.into()
            } else if set.rows.is_empty() {
                "A consulta não retornou linhas para editar.".into()
            } else {
                "Use LIMIT para carregar o resultado completo antes de editar.".into()
            });
            return Ok(out);
        }
        // `BEGIN` seguido de `SELECT` só abre a transação na leitura, por isso a transação é conferida aqui,
        // depois da consulta, e não na pré-checagem.
        let eligible = match pre {
            Ok(()) => {
                let session = self.ensure_connected(guard, run_id)?;
                motivo(session.check_no_open_transaction())?
            }
            Err(reason) => Err(reason),
        };
        if self.is_cancelled(run_id) {
            return Err(DbError::Cancelled);
        }
        if eligible.is_ok() {
            out.insert = Some((db.clone(), table.clone()));
        }
        if !star {
            out.reason = Some(only_star.into());
        } else if set.rows.is_empty() {
            out.reason = Some("A consulta não retornou linhas para editar.".into());
        } else if let Err(reason) = eligible {
            out.reason = Some(reason);
        } else {
            let session = self.ensure_connected(guard, run_id)?;
            match session.table_edit(&db, &table, &set.columns) {
                Ok(edit) => out.table = Some(edit),
                Err(DbError::Cancelled) => return Err(DbError::Cancelled),
                Err(DbError::Edit(reason)) => out.reason = Some(reason),
                Err(e) => out.reason = Some(e.to_string()),
            }
        }
        Ok(out)
    }

    /// Confere antes da consulta, na mesma sessão, se a tabela da inclusão é permanente (como a v1,
    /// que confere antes do cursor): um resultado cortado descarta a conexão, e depois não há como
    /// conferir. A transação aberta é conferida depois, em `editable`, sem corte. Só roda na aba que
    /// pode gravar e para `SELECT` de uma tabela; `None` quando não há o que conferir.
    fn insert_precheck(
        &self,
        guard: &mut Option<Session>,
        run_id: Option<u64>,
        sql: &str,
    ) -> DbResult<Option<Result<(), String>>> {
        if self.read_only || self.manual {
            return Ok(None);
        }
        let Some((db, table, _)) = single_target(sql) else { return Ok(None) };
        let check = self.ensure_connected(guard, run_id)?.check_permanent_table(db.as_deref(), &table);
        // Cancelado durante a conferência: a consulta nem chega a ser enviada.
        if self.is_cancelled(run_id) {
            return Err(DbError::Cancelled);
        }
        motivo(check).map(Some)
    }

    /// Marca a execução atual como cancelada e devolve a ação para interrompê-la. Não bloqueia.
    pub fn request_cancel(&self) -> CancelAction {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if st.active_run == 0 {
            return CancelAction::None;
        }
        st.cancelled = true;
        if st.connection_id != 0 { CancelAction::Kill(st.connection_id) } else { CancelAction::AbortConnect }
    }

    /// Cancela a consulta em andamento por outra conexão (`KILL QUERY`). Bloqueia.
    pub fn kill(&self, connection_id: u32) {
        if connection_id != 0 {
            _ = kill_query(&self.info, connection_id);
        }
    }
}

/// `(banco, tabela, SELECT *)` do `SELECT` de uma tabela só que é `sql` (ver `select_target_parts`).
fn single_target(sql: &str) -> Option<(Option<String>, String, bool)> {
    match statements(sql) {
        Ok(list) if list.len() == 1 => select_target_parts(sql[list[0].from..list[0].body_end].trim()),
        _ => None,
    }
}

/// O motivo que a grade mostra quando a conferência da tabela falha. Só o cancelamento sai como erro.
fn motivo(check: DbResult<()>) -> DbResult<Result<(), String>> {
    match check {
        Ok(()) => Ok(Ok(())),
        Err(DbError::Cancelled) => Err(DbError::Cancelled),
        Err(DbError::Edit(reason)) => Ok(Err(reason)),
        Err(e) => Ok(Err(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn protecao_de_sessao_no_servidor() {
        let Ok(url) = std::env::var("MYGUI_TEST_DSN") else { return };
        let info = Arc::new(ConnInfo::from_url(&url).expect("DSN"));
        let mut admin = Session::connect(&info).expect("conectar fixture");
        let table = "mygui_175_transaction";
        let function = "mygui_175_write";
        for sql in [
            format!("DROP FUNCTION IF EXISTS {function}"),
            format!("DROP TABLE IF EXISTS {table}"),
            format!("CREATE TABLE {table} (id INT PRIMARY KEY, value INT NOT NULL) ENGINE=InnoDB"),
            format!("INSERT INTO {table} VALUES (1, 10), (2, 20)"),
            format!(
                "CREATE FUNCTION {function}() RETURNS INT MODIFIES SQL DATA BEGIN UPDATE {table} SET value = 88 WHERE id = 1; RETURN 1; END"
            ),
        ] {
            admin.query(&sql, 10).unwrap();
        }
        let value = |admin: &mut Session| {
            admin.query(&format!("SELECT value FROM {table} WHERE id = 1"), 1).unwrap()[0].rows[0][0].clone()
        };
        let update = format!("UPDATE {table} SET value = 15 WHERE id = 1");
        let query = |runner: &Runner, sql: &str, limit| runner.execute(None, Request::Query { sql: sql.into(), limit });
        let read_only = Runner::protected(info.clone(), true, false);
        let select = format!("SELECT * FROM {table} ORDER BY id");
        for _ in 0..2 {
            let Answer::Sets(sets, editable) = query(&read_only, &select, 1).unwrap() else { panic!("grade") };
            assert!(sets[0].truncated);
            assert!(editable.table.is_none() && editable.insert.is_none());
            assert!(query(&read_only, &update, 1).is_err());
            let error =
                query(&read_only, &format!("SELECT {function}()"), 1).err().expect("SET SESSION impediu DML na função");
            assert!(error.to_string().to_ascii_lowercase().contains("read only"), "{error}");
            assert_eq!(value(&mut admin).as_deref(), Some("10"));
        }

        let manual = Runner::protected(info.clone(), false, true);
        let error = query(&manual, &format!("SELECT {function}()"), 1).err().expect("leitura manual sem transação");
        assert!(error.to_string().to_ascii_lowercase().contains("read only"), "{error}");
        query(&manual, &update, 1).unwrap();
        assert_eq!(manual.transaction(), Some(1));
        assert_eq!(value(&mut admin).as_deref(), Some("10"));
        let before = manual.connection_id();
        let Answer::Sets(sets, editable) = query(&manual, &select, 1).unwrap() else { panic!("grade") };
        assert!(sets[0].truncated);
        assert_eq!(sets[0].rows[0][1].as_deref(), Some("15"));
        assert!(editable.table.is_none() && editable.insert.is_none());
        assert_eq!(manual.connection_id(), before);
        assert!(query(&manual, "CREATE TABLE mygui_175_implicit (id INT)", 1).is_err());
        assert!(query(&manual, "COMMIT", 1).is_err());
        assert_eq!(manual.transaction(), Some(1));
        manual.execute(None, Request::FinishTransaction { commit: false }).unwrap();
        assert_eq!(manual.transaction(), None);
        assert_eq!(value(&mut admin).as_deref(), Some("10"));

        query(&manual, &update, 1).unwrap();
        manual.execute(None, Request::FinishTransaction { commit: true }).unwrap();
        assert_eq!(value(&mut admin).as_deref(), Some("15"));
        query(&manual, &format!("DELETE FROM {table} WHERE id = 1"), 1).unwrap();
        manual.close();
        assert_eq!(manual.transaction(), None);
        assert_eq!(value(&mut admin).as_deref(), Some("15"));
        assert!(query(&manual, &select, 1).is_err());

        admin.query(&format!("DROP FUNCTION {function}"), 1).unwrap();
        admin.query(&format!("DROP TABLE {table}"), 1).unwrap();
    }

    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;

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
        buf.push(s.len() as u8);
        buf.extend_from_slice(s);
    }

    fn col_def_packet(name: &str) -> Vec<u8> {
        col_def_packet_origin("", "", name)
    }

    fn col_def_packet_origin(db: &str, table: &str, name: &str) -> Vec<u8> {
        let mut p = Vec::new();
        lenenc_str(&mut p, b"def");
        lenenc_str(&mut p, db.as_bytes());
        lenenc_str(&mut p, table.as_bytes());
        lenenc_str(&mut p, table.as_bytes());
        lenenc_str(&mut p, name.as_bytes());
        lenenc_str(&mut p, name.as_bytes());
        p.push(0x0c);
        p.extend_from_slice(&33u16.to_le_bytes());
        p.extend_from_slice(&255u32.to_le_bytes());
        p.push(0xfd);
        p.extend_from_slice(&0u16.to_le_bytes());
        p.push(0);
        p.extend_from_slice(&[0, 0]);
        p
    }

    fn err_packet(code: u16, state: &str, msg: &str) -> Vec<u8> {
        let mut p = vec![0xff];
        p.extend_from_slice(&code.to_le_bytes());
        p.push(b'#');
        p.extend_from_slice(state.as_bytes());
        p.extend_from_slice(msg.as_bytes());
        p
    }

    fn ok_packet() -> Vec<u8> {
        vec![0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00]
    }

    fn eof_packet() -> Vec<u8> {
        vec![0xfe, 0x00, 0x00, 0x02, 0x00]
    }

    fn server_handshake(stream: &mut TcpStream, conn_id: u32) -> std::io::Result<()> {
        let mut hs = Vec::new();
        hs.push(10);
        hs.extend_from_slice(b"8.0.36-mock\0");
        hs.extend_from_slice(&conn_id.to_le_bytes());
        hs.extend_from_slice(b"12345678");
        hs.push(0);
        hs.extend_from_slice(&0xa209u16.to_le_bytes());
        hs.push(45);
        hs.extend_from_slice(&0x0002u16.to_le_bytes());
        hs.extend_from_slice(&0x0008u16.to_le_bytes());
        hs.push(21);
        hs.extend_from_slice(&[0u8; 10]);
        hs.extend_from_slice(b"123456789012\0");
        hs.extend_from_slice(b"mysql_native_password\0");
        write_packet(stream, 0, &hs)?;
        let _ = read_packet(stream)?;
        write_packet(stream, 2, &ok_packet())?;

        // `SELECT @@max_allowed_packet` e `SELECT @@socket` (em loopback)
        for _ in 0..2 {
            let (_, cmd) = read_packet(stream)?;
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
        Ok(())
    }

    fn mock_info(port: u16) -> Arc<ConnInfo> {
        Arc::new(ConnInfo::from_url(&format!("mysql://root@127.0.0.1:{port}/demo")).unwrap())
    }

    #[test]
    fn zera_connection_id_ao_derrubar_sessao_morta() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 321).unwrap();
            // Primeira query funciona
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            // Segunda query: servidor derruba o socket abruptamente
            let _ = read_packet(&mut s).unwrap();
            drop(s);
        });

        let runner = Runner::new(mock_info(port));
        let r1 = runner.begin_run();
        runner.execute(Some(r1), Request::Query { sql: "DO 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 321);

        let r2 = runner.begin_run();
        let err = runner.execute(Some(r2), Request::Query { sql: "DO 2".into(), limit: 10 }).err().unwrap();
        assert!(err.is_connectivity_error(), "{err:?}");
        // Após queda, connection_id precisa voltar para 0 (não pode matar outro thread_id)
        assert_eq!(runner.connection_id(), 0);
        assert_eq!(runner.request_cancel(), CancelAction::None);

        server.join().unwrap();
    }

    /// Responde a um `SELECT 1` com uma linha.
    fn answer_select_one(s: &mut TcpStream) {
        write_packet(s, 1, &[1]).unwrap();
        write_packet(s, 2, &col_def_packet("1")).unwrap();
        write_packet(s, 3, &eof_packet()).unwrap();
        let mut row = Vec::new();
        lenenc_str(&mut row, b"1");
        write_packet(s, 4, &row).unwrap();
        write_packet(s, 5, &eof_packet()).unwrap();
    }

    #[test]
    fn leitura_repete_uma_vez_quando_a_conexao_cai() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            // 1ª conexão: recebe a consulta e cai (o servidor fechou a conexão ociosa)
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 11).unwrap();
            let _ = read_packet(&mut s).unwrap();
            drop(s);
            // 2ª conexão: a repetição da mesma leitura
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 12).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            let _ = read_packet(&mut s);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "a leitura deveria ter sido repetida");
        assert_eq!(runner.connection_id(), 12);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn escrita_nunca_repete_e_avisa_que_pode_ter_sido_aplicada() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(false).unwrap();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 21).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "UPDATE t SET a = 1");
            drop(s);
            // nenhuma 2ª conexão pode chegar: quem tentar repetir a escrita aparece aqui
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(600));
            assert!(listener.accept().is_err(), "a escrita foi repetida sozinha");
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "UPDATE t SET a = 1".into(), limit: 10 })
            .err()
            .expect("a escrita deveria falhar");
        assert!(matches!(err, DbError::ConnectionLost(_)), "{err:?}");
        assert!(err.to_string().contains("pode ter sido aplicada"), "{err}");
        server.join().unwrap();
    }

    #[test]
    fn sleep_cancelado_que_retorna_1_vira_consulta_cancelada() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (query_started_tx, query_started_rx) = mpsc::channel();
        let (killed_tx, killed_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            let (mut s_main, _) = listener.accept().unwrap();
            server_handshake(&mut s_main, 888).unwrap();

            // Thread auxiliar aceita a conexão de `KILL QUERY 888`
            let killer_srv = thread::spawn(move || {
                let (mut s_kill, _) = listener.accept().unwrap();
                server_handshake(&mut s_kill, 889).unwrap();
                let (_, cmd) = read_packet(&mut s_kill).unwrap();
                assert_eq!(String::from_utf8_lossy(&cmd[1..]), "KILL QUERY 888");
                write_packet(&mut s_kill, 1, &ok_packet()).unwrap();
                let _ = killed_tx.send(());
                let _ = read_packet(&mut s_kill);
            });

            // Recebe `SELECT SLEEP(10)`, sinaliza início e espera o KILL QUERY chegar
            let (_, cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(cmd[0], 0x03);
            query_started_tx.send(()).unwrap();
            killed_rx.recv_timeout(Duration::from_secs(3)).unwrap();

            // Como o MySQL real faz com SLEEP(): devolve 1 linha com valor "1" sem erro
            write_packet(&mut s_main, 1, &[1]).unwrap();
            write_packet(&mut s_main, 2, &col_def_packet("SLEEP(10)")).unwrap();
            write_packet(&mut s_main, 3, &eof_packet()).unwrap();
            let mut row = Vec::new();
            lenenc_str(&mut row, b"1");
            write_packet(&mut s_main, 4, &row).unwrap();
            write_packet(&mut s_main, 5, &eof_packet()).unwrap();

            // Runner chama ping() para conferir se a sessão continua viva
            let (_, ping_cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(ping_cmd[0], 0x0e); // COM_PING
            write_packet(&mut s_main, 1, &ok_packet()).unwrap();

            killer_srv.join().unwrap();
            let _ = read_packet(&mut s_main);
        });

        let runner = Runner::new(mock_info(port));
        let run_id = runner.begin_run();
        let r_exec = runner.clone();
        let handle = thread::spawn(move || {
            r_exec.execute(Some(run_id), Request::Query { sql: "SELECT SLEEP(10)".into(), limit: 10 })
        });

        query_started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let action = runner.request_cancel();
        assert_eq!(action, CancelAction::Kill(888));
        runner.kill(888);

        let err = handle.join().unwrap().err().unwrap();
        assert!(matches!(err, DbError::Cancelled), "esperava Cancelled, veio {err:?}");
        assert_eq!(err.to_string(), "Consulta cancelada");
        // Sessão segue viva após KILL QUERY
        assert_eq!(runner.connection_id(), 888);

        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn cancelamento_durante_connect_aborta_sem_executar_query() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted_tx, accepted_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            accepted_tx.send(()).unwrap();
            // Segura o handshake até o cliente pedir cancelamento
            release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            server_handshake(&mut s, 505).unwrap();
            // O cliente deve fechar a conexão (COM_QUIT ou EOF) SEM enviar COM_QUERY
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            if let Ok((_, cmd)) = read_packet(&mut s) {
                assert_ne!(cmd[0], 0x03, "não deveria enviar COM_QUERY após cancelamento no connect");
            }
        });

        let runner = Runner::new(mock_info(port));
        let run_id = runner.begin_run();
        let r_exec = runner.clone();
        let handle =
            thread::spawn(move || r_exec.execute(Some(run_id), Request::Query { sql: "SELECT 1".into(), limit: 10 }));

        accepted_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(runner.connection_id(), 0);
        assert_eq!(runner.request_cancel(), CancelAction::AbortConnect);
        release_tx.send(()).unwrap();

        let err = handle.join().unwrap().err().unwrap();
        assert!(matches!(err, DbError::Cancelled), "esperava Cancelled, veio {err:?}");
        assert_eq!(runner.connection_id(), 0);

        server.join().unwrap();
    }

    #[test]
    fn truncamento_zera_connection_id_e_nao_reconecta_em_editable() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let connections_srv = connections.clone();

        let server = thread::spawn(move || {
            // Conexão 1: conferência da inclusão antes da consulta, depois `SELECT * FROM itens`, que
            // trunca no limite 2 (envia 3 linhas e espera fechar o socket).
            let (mut s1, _) = listener.accept().unwrap();
            connections_srv.fetch_add(1, Ordering::SeqCst);
            server_handshake(&mut s1, 401).unwrap();
            answer_show_create(&mut s1, "CREATE TABLE `itens` (`id` int PRIMARY KEY)");
            let (_, cmd) = read_packet(&mut s1).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s1, 1, &[1]).unwrap();
            write_packet(&mut s1, 2, &col_def_packet_origin("demo", "itens", "id")).unwrap();
            write_packet(&mut s1, 3, &eof_packet()).unwrap();
            for n in 0..3 {
                let mut row = Vec::new();
                lenenc_str(&mut row, format!("{n}").as_bytes());
                write_packet(&mut s1, 4 + n as u8, &row).unwrap();
            }
            let _ = s1.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = [0u8; 64];
            while let Ok(n) = s1.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }

            // Conexão 2: só deve abrir na próxima execução do usuário.
            let (mut s2, _) = listener.accept().unwrap();
            connections_srv.fetch_add(1, Ordering::SeqCst);
            server_handshake(&mut s2, 402).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s2, 1, &ok_packet()).unwrap();
            let _ = read_packet(&mut s2);
        });

        let runner = Runner::new(mock_info(port));
        let r1 = runner.begin_run();
        let answer = runner.execute(Some(r1), Request::Query { sql: "SELECT * FROM itens".into(), limit: 2 }).unwrap();
        match answer {
            Answer::Sets(sets, ed) => {
                assert!(sets[0].truncated);
                assert_eq!(sets[0].rows.len(), 2);
                assert!(ed.table.is_none());
                assert_eq!(ed.insert, Some(("demo".to_string(), "itens".to_string())));
                assert_eq!(ed.reason.as_deref(), Some("Use LIMIT para carregar o resultado completo antes de editar."));
            }
            _ => panic!("esperava Answer::Sets"),
        }
        // Truncamento zera connection_id e não dispara reconexão oculta em `editable()`.
        assert_eq!(runner.connection_id(), 0);
        assert_eq!(connections.load(Ordering::SeqCst), 1);

        let r2 = runner.begin_run();
        runner.execute(Some(r2), Request::Query { sql: "DO 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 402);
        assert_eq!(connections.load(Ordering::SeqCst), 2);

        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn cancelamento_durante_editable_check_edit_table_retorna_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (in_editable_tx, in_editable_rx) = mpsc::channel();
        let (killed_tx, killed_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            let (mut s_main, _) = listener.accept().unwrap();
            server_handshake(&mut s_main, 601).unwrap();

            let killer_srv = thread::spawn(move || {
                let (mut s_kill, _) = listener.accept().unwrap();
                server_handshake(&mut s_kill, 602).unwrap();
                let (_, cmd) = read_packet(&mut s_kill).unwrap();
                assert_eq!(String::from_utf8_lossy(&cmd[1..]), "KILL QUERY 601");
                write_packet(&mut s_kill, 1, &ok_packet()).unwrap();
                let _ = killed_tx.send(());
                let _ = read_packet(&mut s_kill);
            });

            // 1. Conferência antes da consulta: a tabela é permanente
            answer_show_create(&mut s_main, "CREATE TABLE `itens` (`id` int PRIMARY KEY)");

            // 2. A consulta: 1 linha de `demo.itens`
            let (_, cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s_main, 1, &[1]).unwrap();
            write_packet(&mut s_main, 2, &col_def_packet_origin("demo", "itens", "id")).unwrap();
            write_packet(&mut s_main, 3, &eof_packet()).unwrap();
            let mut row = Vec::new();
            lenenc_str(&mut row, b"1");
            write_packet(&mut s_main, 4, &row).unwrap();
            write_packet(&mut s_main, 5, &eof_packet()).unwrap();

            // 3. Conferência depois da consulta: `innodb_trx` pausa até o KILL QUERY
            let (_, meta_cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(meta_cmd[0], 0x03);
            assert!(String::from_utf8_lossy(&meta_cmd[1..]).contains("innodb_trx"));
            in_editable_tx.send(()).unwrap();
            killed_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            write_packet(&mut s_main, 1, &err_packet(1317, "70100", "Query execution was interrupted")).unwrap();

            // 4. Runner checa se a sessão continua viva via COM_PING
            let (_, ping_cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(ping_cmd[0], 0x0e);
            write_packet(&mut s_main, 1, &ok_packet()).unwrap();

            killer_srv.join().unwrap();
            let _ = read_packet(&mut s_main);
        });

        let runner = Runner::new(mock_info(port));
        let run_id = runner.begin_run();
        let r_exec = runner.clone();
        let handle = thread::spawn(move || {
            r_exec.execute(Some(run_id), Request::Query { sql: "SELECT * FROM itens".into(), limit: 10 })
        });

        in_editable_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(runner.request_cancel(), CancelAction::Kill(601));
        runner.kill(601);

        let err = handle.join().unwrap().err().unwrap();
        assert!(matches!(err, DbError::Cancelled), "esperava Cancelled, veio {err:?}");
        assert_eq!(err.to_string(), "Consulta cancelada");
        assert_eq!(runner.connection_id(), 601);

        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn cancelamento_durante_editable_table_edit_retorna_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (in_table_edit_tx, in_table_edit_rx) = mpsc::channel();
        let (killed_tx, killed_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            let (mut s_main, _) = listener.accept().unwrap();
            server_handshake(&mut s_main, 701).unwrap();

            let killer_srv = thread::spawn(move || {
                let (mut s_kill, _) = listener.accept().unwrap();
                server_handshake(&mut s_kill, 702).unwrap();
                let (_, cmd) = read_packet(&mut s_kill).unwrap();
                assert_eq!(String::from_utf8_lossy(&cmd[1..]), "KILL QUERY 701");
                write_packet(&mut s_kill, 1, &ok_packet()).unwrap();
                let _ = killed_tx.send(());
                let _ = read_packet(&mut s_kill);
            });

            // 1. Conferência antes da consulta: a tabela é permanente
            answer_show_create(&mut s_main, "CREATE TABLE `itens` (`id` int PRIMARY KEY)");

            // 2. A consulta: 1 linha de `demo.itens`
            let (_, cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s_main, 1, &[1]).unwrap();
            write_packet(&mut s_main, 2, &col_def_packet_origin("demo", "itens", "id")).unwrap();
            write_packet(&mut s_main, 3, &eof_packet()).unwrap();
            let mut row = Vec::new();
            lenenc_str(&mut row, b"1");
            write_packet(&mut s_main, 4, &row).unwrap();
            write_packet(&mut s_main, 5, &eof_packet()).unwrap();

            // 3. Conferência depois da consulta (sem corte): ainda sem transação aberta
            answer_sem_transacao(&mut s_main);

            // 4. `table_edit()` -> `COM_STMT_PREPARE` em `information_schema`: cancela com erro 1317
            let (_, prep_cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(prep_cmd[0], 0x16); // COM_STMT_PREPARE
            in_table_edit_tx.send(()).unwrap();
            killed_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            write_packet(&mut s_main, 1, &err_packet(1317, "70100", "Query execution was interrupted")).unwrap();

            // 5. Runner valida a sessão via COM_PING
            let (_, ping_cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(ping_cmd[0], 0x0e);
            write_packet(&mut s_main, 1, &ok_packet()).unwrap();

            killer_srv.join().unwrap();
            let _ = read_packet(&mut s_main);
        });

        let runner = Runner::new(mock_info(port));
        let run_id = runner.begin_run();
        let r_exec = runner.clone();
        let handle = thread::spawn(move || {
            r_exec.execute(Some(run_id), Request::Query { sql: "SELECT * FROM itens".into(), limit: 10 })
        });

        in_table_edit_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(runner.request_cancel(), CancelAction::Kill(701));
        runner.kill(701);

        let err = handle.join().unwrap().err().unwrap();
        assert!(matches!(err, DbError::Cancelled), "esperava Cancelled, veio {err:?}");
        assert_eq!(err.to_string(), "Consulta cancelada");
        assert_eq!(runner.connection_id(), 701);

        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn cancelamento_tardio_na_pre_checagem_retorna_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (in_show_tx, in_show_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            let (mut s_main, _) = listener.accept().unwrap();
            server_handshake(&mut s_main, 801).unwrap();

            // 1. Conferência antes da consulta: `SHOW CREATE TABLE` espera o usuário acionar Esc, mas
            //    responde Ok (simulando corrida em que a consulta de metadados terminou antes de o KILL
            //    QUERY chegar). Sem consulta enviada depois: o próximo pacote é o PING.
            let _ = read_packet(&mut s_main).unwrap();
            in_show_tx.send(()).unwrap();
            resume_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            write_packet(&mut s_main, 1, &[2]).unwrap();
            write_packet(&mut s_main, 2, &col_def_packet("Table")).unwrap();
            write_packet(&mut s_main, 3, &col_def_packet("Create Table")).unwrap();
            write_packet(&mut s_main, 4, &eof_packet()).unwrap();
            let mut show_row = Vec::new();
            lenenc_str(&mut show_row, b"itens");
            lenenc_str(&mut show_row, b"CREATE VIEW `itens` AS SELECT 1");
            write_packet(&mut s_main, 5, &show_row).unwrap();
            write_packet(&mut s_main, 6, &eof_packet()).unwrap();

            // 2. Runner valida a sessão via COM_PING (não deve nem chegar a chamar `table_edit`)
            let (_, ping_cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(ping_cmd[0], 0x0e);
            write_packet(&mut s_main, 1, &ok_packet()).unwrap();

            let _ = read_packet(&mut s_main);
        });

        let runner = Runner::new(mock_info(port));
        let run_id = runner.begin_run();
        let r_exec = runner.clone();
        let handle = thread::spawn(move || {
            r_exec.execute(Some(run_id), Request::Query { sql: "SELECT * FROM itens".into(), limit: 10 })
        });

        in_show_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(runner.request_cancel(), CancelAction::Kill(801));
        resume_tx.send(()).unwrap();

        let err = handle.join().unwrap().err().unwrap();
        assert!(matches!(err, DbError::Cancelled), "esperava Cancelled, veio {err:?}");
        assert_eq!(runner.connection_id(), 801);

        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn cancelamento_tardio_em_editable_sem_erro_1317_retorna_cancelled() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (in_trx_tx, in_trx_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            let (mut s_main, _) = listener.accept().unwrap();
            server_handshake(&mut s_main, 811).unwrap();

            // 1. Conferência antes da consulta: a tabela é permanente
            answer_show_create(&mut s_main, "CREATE TABLE `itens` (`id` int PRIMARY KEY)");

            // 2. A consulta: 1 linha de `demo.itens`
            let (_, cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(cmd[0], 0x03);
            write_packet(&mut s_main, 1, &[1]).unwrap();
            write_packet(&mut s_main, 2, &col_def_packet_origin("demo", "itens", "id")).unwrap();
            write_packet(&mut s_main, 3, &eof_packet()).unwrap();
            let mut row = Vec::new();
            lenenc_str(&mut row, b"1");
            write_packet(&mut s_main, 4, &row).unwrap();
            write_packet(&mut s_main, 5, &eof_packet()).unwrap();

            // 3. Conferência depois da consulta: `innodb_trx` espera o Esc e responde sem erro, como
            //    quando a consulta terminou antes do KILL QUERY chegar
            let (_, trx_cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(trx_cmd[0], 0x03);
            assert!(String::from_utf8_lossy(&trx_cmd[1..]).contains("innodb_trx"));
            in_trx_tx.send(()).unwrap();
            resume_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            write_packet(&mut s_main, 1, &[1]).unwrap();
            write_packet(&mut s_main, 2, &col_def_packet("1")).unwrap();
            write_packet(&mut s_main, 3, &eof_packet()).unwrap();
            write_packet(&mut s_main, 4, &eof_packet()).unwrap();

            // 4. Runner valida a sessão via COM_PING: o `table_edit` nem começa
            let (_, ping_cmd) = read_packet(&mut s_main).unwrap();
            assert_eq!(ping_cmd[0], 0x0e);
            write_packet(&mut s_main, 1, &ok_packet()).unwrap();

            let _ = read_packet(&mut s_main);
        });

        let runner = Runner::new(mock_info(port));
        let run_id = runner.begin_run();
        let r_exec = runner.clone();
        let handle = thread::spawn(move || {
            r_exec.execute(Some(run_id), Request::Query { sql: "SELECT * FROM itens".into(), limit: 10 })
        });

        in_trx_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(runner.request_cancel(), CancelAction::Kill(811));
        resume_tx.send(()).unwrap();

        let err = handle.join().unwrap().err().unwrap();
        assert!(matches!(err, DbError::Cancelled), "esperava Cancelled, veio {err:?}");
        assert_eq!(runner.connection_id(), 811);

        drop(runner);
        server.join().unwrap();
    }

    /// Conferência de transação aberta (`innodb_trx`): nenhuma linha, ou seja, nada aberto.
    fn answer_sem_transacao(s: &mut TcpStream) {
        let (_, cmd) = read_packet(s).unwrap();
        assert_eq!(cmd[0], 0x03);
        assert!(String::from_utf8_lossy(&cmd[1..]).contains("innodb_trx"));
        write_packet(s, 1, &[1]).unwrap();
        write_packet(s, 2, &col_def_packet("1")).unwrap();
        write_packet(s, 3, &eof_packet()).unwrap();
        write_packet(s, 4, &eof_packet()).unwrap();
    }

    /// `SHOW CREATE TABLE` da conferência de `itens`, com a definição `create` (tabela ou view).
    fn answer_show_create(s: &mut TcpStream, create: &str) {
        let (_, cmd) = read_packet(s).unwrap();
        assert_eq!(cmd[0], 0x03);
        assert!(String::from_utf8_lossy(&cmd[1..]).starts_with("SHOW CREATE TABLE"));
        write_packet(s, 1, &[2]).unwrap();
        write_packet(s, 2, &col_def_packet("Table")).unwrap();
        write_packet(s, 3, &col_def_packet("Create Table")).unwrap();
        write_packet(s, 4, &eof_packet()).unwrap();
        let mut row = Vec::new();
        lenenc_str(&mut row, b"itens");
        lenenc_str(&mut row, create.as_bytes());
        write_packet(s, 5, &row).unwrap();
        write_packet(s, 6, &eof_packet()).unwrap();
    }

    /// `SELECT * FROM itens` com `linhas` linhas de `demo.itens`, sem o EOF final: o cliente corta
    /// e fecha o socket, então o servidor espera a conexão fechar.
    fn answer_itens_cortado(s: &mut TcpStream, linhas: u8) {
        let (_, cmd) = read_packet(s).unwrap();
        assert_eq!(cmd[0], 0x03);
        assert!(String::from_utf8_lossy(&cmd[1..]).starts_with("SELECT * FROM itens"));
        write_packet(s, 1, &[1]).unwrap();
        write_packet(s, 2, &col_def_packet_origin("demo", "itens", "id")).unwrap();
        write_packet(s, 3, &eof_packet()).unwrap();
        for n in 0..linhas {
            let mut row = Vec::new();
            lenenc_str(&mut row, format!("{n}").as_bytes());
            write_packet(s, 4 + n, &row).unwrap();
        }
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = [0u8; 64];
        while let Ok(n) = s.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
    }

    #[test]
    fn cortado_de_visao_nao_oferece_insercao() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 901).unwrap();
            answer_show_create(&mut s, "CREATE VIEW `itens` AS SELECT 1");
            answer_itens_cortado(&mut s, 2);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT * FROM itens".into(), limit: 1 }).unwrap();
        let Answer::Sets(sets, ed) = answer else { panic!("esperava Answer::Sets") };
        assert!(sets[0].truncated);
        assert!(ed.insert.is_none() && ed.table.is_none());
        assert_eq!(ed.reason.as_deref(), Some("Use LIMIT para carregar o resultado completo antes de editar."));
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn conexao_ociosa_caida_repete_leitura_e_preenche_insercao() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            // 1ª conexão: responde o `SELECT 1` e cai; a conferência seguinte encontra o socket morto.
            let (mut s1, _) = listener.accept().unwrap();
            server_handshake(&mut s1, 31).unwrap();
            let (_, cmd) = read_packet(&mut s1).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s1);
            drop(s1);
            // 2ª conexão: a conferência e a repetição da leitura.
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 32).unwrap();
            answer_show_create(&mut s2, "CREATE TABLE `itens` (`id` int PRIMARY KEY)");
            answer_itens_cortado(&mut s2, 2);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 31);

        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT * FROM itens".into(), limit: 1 }).unwrap();
        let Answer::Sets(sets, ed) = answer else { panic!("esperava Answer::Sets") };
        assert!(sets[0].truncated);
        assert_eq!(ed.insert, Some(("demo".to_string(), "itens".to_string())));
        assert_eq!(runner.connection_id(), 0);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn somente_leitura_nao_confere_tabela_antes_da_consulta() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 51).unwrap();
            // Ao conectar, a sessão vira somente leitura; a consulta vem logo depois, sem conferência.
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SET SESSION TRANSACTION READ ONLY");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            answer_itens_cortado(&mut s, 2);
        });
        let runner = Runner::protected(mock_info(port), true, false);
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT * FROM itens".into(), limit: 1 }).unwrap();
        let Answer::Sets(sets, ed) = answer else { panic!("esperava Answer::Sets") };
        assert!(sets[0].truncated);
        assert!(ed.insert.is_none() && ed.table.is_none());
        assert_eq!(ed.reason.as_deref(), Some("Conexão somente leitura."));
        drop(runner);
        server.join().unwrap();
    }
}
