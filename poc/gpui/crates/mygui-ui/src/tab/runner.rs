//! A sessão de uma aba e a execução em segundo plano (a interface nunca espera o banco).
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mygui_core::sql::production::{ManualSql, manual_sql};
use mygui_core::sql::{
    ColumnOrigin, allowed_on_read_only, muda_estado, select_source, select_target_parts, statements,
};
use mygui_core::target::use_database;
use mygui_db::{
    ConnInfo, DbError, DbResult, ForeignKey, Measure, PlanReport, ResultSet, Session, TableEdit, kill_query,
};

/// Sessão parada por mais que isto é checada com ping antes de ser reutilizada (a VPN pode ter caído
/// sem o socket saber). Um ping por consulta seria caro; a v1 usa 120 s, aqui são 10 s.
const VERIFICAR_APOS: Duration = Duration::from_secs(10);

/// Quanto o ping de verificação espera. Sem resposta nesse tempo, a sessão é descartada e a
/// consulta reconecta (ou, numa transação, avisa), em vez de esperar o `read_timeout` de 15 min.
const TEMPO_VERIFICACAO: Duration = Duration::from_secs(5);

/// Aviso quando uma sessão com estado se perde. A conexão nova não refaz o que o `USE` e os `SET`
/// fizeram, e rodar a instrução sem isso pode gravar no banco errado.
const ESTADO_PERDIDO: &str = "A sessão tinha estado (USE, variáveis, tabelas temporárias, travas ou transação) que a conexão nova não refaz. Confira o que ficou gravado e refaça o USE e os SET (e o BEGIN, se havia transação) antes de executar de novo.";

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
    /// A sessão atual executou instrução que muda o estado (USE, SET, tabela temporária…). Zera quando
    /// uma conexão nova é aberta, ou quando o aviso de perda chega a quem pediu a execução. Só vale
    /// com sessão aberta: sem ela, quem pede consulta o aviso antes de conectar de novo.
    com_estado: bool,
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

/// Resultado de uma tentativa de [`Runner::execute_once`].
struct Tentativa {
    resultado: DbResult<Answer>,
    /// O transporte caiu no meio da instrução (a sessão já foi descartada).
    perdida: bool,
    /// A sessão tinha transação aberta antes de a instrução ser enviada.
    em_transacao: bool,
    /// A sessão tinha estado (USE, variáveis…) antes de a instrução ser enviada.
    com_estado: bool,
}

impl Tentativa {
    fn sem_perda(resultado: DbResult<Answer>, em_transacao: bool, com_estado: bool) -> Self {
        Self { resultado, perdida: false, em_transacao, com_estado }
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
    /// Sessão parada por mais que isto é checada antes de ser reutilizada.
    verificar_apos: Duration,
    /// Limite do ping de verificação; sem resposta, a sessão é descartada.
    tempo_verificacao: Duration,
}

impl Runner {
    #[cfg(test)]
    pub fn new(info: Arc<ConnInfo>) -> Self {
        Self::protected(info, false, false)
    }

    pub fn protected(info: Arc<ConnInfo>, read_only: bool, manual: bool) -> Self {
        Runner {
            info,
            read_only,
            manual: manual && !read_only,
            session: Arc::default(),
            state: Arc::default(),
            verificar_apos: VERIFICAR_APOS,
            tempo_verificacao: TEMPO_VERIFICACAO,
        }
    }

    /// Limites curtos para os testes da verificação de sessão parada.
    #[cfg(test)]
    fn com_limites(mut self, verificar_apos: Duration, tempo_verificacao: Duration) -> Self {
        self.verificar_apos = verificar_apos;
        self.tempo_verificacao = tempo_verificacao;
        self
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

    fn com_estado(&self) -> bool {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).com_estado
    }

    /// O pedido pode mudar o estado da sessão (ver `mygui_core::sql::muda_estado`). Um `USE` do próprio
    /// banco da aba não muda nada: a conexão nova já abre nele.
    fn pedido_muda_estado(&self, request: &Request) -> bool {
        match request {
            Request::Query { sql, .. } | Request::Measure { sql } => {
                muda_estado(sql) && !use_database(sql).is_some_and(|db| self.info.db.as_deref() == Some(db.as_str()))
            }
            Request::Explain { .. } | Request::ForeignKeys { .. } | Request::FinishTransaction { .. } => false,
        }
    }

    fn marca_estado(&self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).com_estado = true;
    }

    /// O aviso de perda chegou a quem pediu a execução: a próxima conecta. Execução de fundo (sem
    /// `run_id`) não consome o aviso, para o pedido do usuário ainda receber a recusa.
    fn consome_perda(&self, run_id: Option<u64>) {
        if run_id.is_some() {
            self.state.lock().unwrap_or_else(PoisonError::into_inner).com_estado = false;
        }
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
                // conexão nova: o estado da anterior não vale mais
                st.com_estado = false;
            }
            *guard = Some(s);
        }
        Ok(guard.as_mut().expect("sessão conectada"))
    }

    /// Bloqueia: chamar fora da thread da interface. Se a conexão cair no meio de uma leitura fora de
    /// transação, a sessão é refeita e a leitura repetida uma vez; uma escrita nunca é repetida (o
    /// servidor pode ter aplicado antes de a conexão cair) e o erro avisa isso. Numa transação a queda
    /// não é repetida: a transação não existe mais no servidor. Com estado (USE, variáveis, tabelas
    /// temporárias) a conexão nova não serve: nada é reconectado em silêncio, e a perda é avisada.
    pub fn execute(&self, run_id: Option<u64>, request: Request) -> DbResult<Answer> {
        let _run_guard = RunGuard { state: &self.state, run_id };
        let primeira = self.execute_once(run_id, request.clone());
        if !primeira.perdida {
            return primeira.resultado;
        }
        // a perda vai a quem pediu a execução: a próxima conecta (ou, com estado, é avisada aqui)
        self.consome_perda(run_id);
        if primeira.com_estado {
            // a sessão com estado caiu no meio da instrução: nada é repetido, e a perda é avisada
            return match primeira.resultado {
                Err(e) => Err(DbError::ConnectionLost(format!("{e} {ESTADO_PERDIDO}"))),
                outro => outro,
            };
        }
        let repetivel = request.is_read_only() && !primeira.em_transacao && !self.pedido_muda_estado(&request);
        if repetivel && !self.is_cancelled(run_id) {
            return self.execute_once(run_id, request).resultado;
        }
        match primeira.resultado {
            Err(e) if !repetivel => Err(DbError::ConnectionLost(e.to_string())),
            outro => outro,
        }
    }

    /// Uma tentativa. `perdida` diz que o transporte caiu no meio da instrução (a sessão já foi
    /// descartada); `em_transacao` diz se havia transação aberta antes de enviá-la; `com_estado` diz se
    /// a sessão tinha estado antes. Sessão com estado ou transação que não está mais de pé não é
    /// reconectada: a tentativa é recusada antes do envio, com o aviso (nada foi enviado).
    fn execute_once(&self, run_id: Option<u64>, request: Request) -> Tentativa {
        let mut guard = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_cancelled(run_id) {
            return Tentativa::sem_perda(Err(DbError::Cancelled), false, false);
        }
        let em_transacao = self.transaction().is_some() || guard.as_ref().is_some_and(Session::in_transaction);
        let com_estado = self.com_estado();
        // Parada há mais que `verificar_apos`, a conexão pode estar morta sem o socket saber: ping curto
        // antes de reutilizá-la. Se não responde, descarta. Numa transação, avisa: não há como
        // continuá-la sem reconectar, e reconectar em silêncio fingiria que ela existe.
        let morta = guard
            .as_mut()
            .is_some_and(|s| s.parada_ha_mais_de(self.verificar_apos) && !s.ping_within(self.tempo_verificacao));
        if morta {
            *guard = None;
            self.set_transaction(None);
            self.set_connection_id(0);
        }
        // Sem sessão (morta agora, ou já descartada, p.ex. por truncamento), numa transação ou com estado,
        // não se reconecta: a transação e o `USE`/`SET` não existem na conexão nova. Nada é enviado.
        let sem_sessao = guard.as_ref().is_none_or(|s| !s.is_connected());
        if sem_sessao && em_transacao {
            *guard = None;
            self.set_transaction(None);
            self.set_connection_id(0);
            let mut aviso = "A conexão da transação parou de responder e foi descartada. A transação foi perdida e nada \
                 foi enviado: o servidor desfaz o que não foi confirmado com COMMIT. Confira o que ficou gravado antes de refazer."
                .to_string();
            if com_estado {
                aviso = format!("{aviso} {ESTADO_PERDIDO}");
            }
            // execução de fundo não recebe a recusa do usuário: a marca fica para a próxima execução dele
            if run_id.is_none() {
                self.marca_estado();
            } else {
                self.consome_perda(run_id);
            }
            return Tentativa::sem_perda(Err(DbError::Edit(aviso)), true, com_estado);
        }
        if sem_sessao && com_estado {
            *guard = None;
            self.set_connection_id(0);
            self.consome_perda(run_id);
            return Tentativa::sem_perda(
                Err(DbError::Edit(format!("A conexão da aba foi descartada e nada foi enviado. {ESTADO_PERDIDO}"))),
                false,
                true,
            );
        }
        // Sem sessão e sem estado, conecta antes de enviar: uma falha aqui não foi perda no meio da
        // instrução, então não é repetida nem vira `ConnectionLost`. `FinishTransaction` não conecta.
        if guard.is_none()
            && !matches!(request, Request::FinishTransaction { .. })
            && let Err(e) = self.ensure_connected(&mut guard, run_id)
        {
            return Tentativa::sem_perda(Err(e), false, false);
        }
        let muda = self.pedido_muda_estado(&request);
        let mut transport_err = false;
        let r = self.run_request(&mut guard, run_id, request, &mut transport_err);
        // a instrução foi enviada e a sessão continua de pé: o estado pode ter mudado, mesmo se deu erro
        if muda && !transport_err && guard.as_ref().is_some_and(Session::is_connected) {
            self.marca_estado();
        }
        let closed = self.state.lock().unwrap_or_else(PoisonError::into_inner).closed;
        let drop_session = closed
            || match guard.as_mut() {
                None => true,
                Some(session) => {
                    !session.is_connected()
                        || transport_err
                        || (r.is_err() && !session.ping_within(self.tempo_verificacao))
                }
            };
        if drop_session {
            // descartar com transação aberta deixa aviso: a próxima execução não pode autocommit em outra conexão
            if guard.as_ref().is_some_and(Session::in_transaction) {
                self.marca_estado();
            }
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
        Tentativa { resultado: r, perdida: transport_err, em_transacao, com_estado }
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
            // com estado ou transação aberta, o resultado truncado é drenado: descartar a conexão apagaria o
            // USE/SET (ou a transação) sem aviso, e a instrução seguinte iria a outra conexão
            let drenar = self.com_estado() || muda_estado(sql) || guard.as_ref().is_some_and(Session::in_transaction);
            let session = self.ensure_connected(guard, run_id)?;
            return if drenar { session.query_in_transaction(sql, limit) } else { session.query(sql, limit) };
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
        // Resultado truncado: sem estado nem transação, `Session::query` já descartou o socket, e a inclusão
        // usa a conferência de antes da consulta. Com estado ou transação o resultado foi drenado e a sessão
        // continua: a transação é conferida como no caminho sem corte, sem reconectar. A edição não reconecta
        // só para ver metadados de uma grade que não pode ser editada, preservando a mensagem esperada.
        if set.truncated {
            let transacao = match (pre.is_ok(), guard.as_mut().filter(|s| s.is_connected())) {
                (true, Some(session)) => motivo(session.check_no_open_transaction())?.err(),
                _ => None,
            };
            if self.is_cancelled(run_id) {
                return Err(DbError::Cancelled);
            }
            if pre.is_ok() && transacao.is_none() {
                out.insert = Some((db, table));
            }
            // o motivo da transação vem primeiro; o caminho sem corte mostra o de `SELECT *` antes dele
            out.reason = Some(if let Some(reason) = transacao {
                reason
            } else if !star {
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
    /// que confere antes do cursor): um resultado cortado sem estado nem transação descarta a conexão, e
    /// depois não há como conferir. Com estado ou transação o resultado é drenado, e a transação aberta é
    /// conferida depois, em `editable`, na mesma sessão. Só roda na aba que pode gravar e para `SELECT` de
    /// uma tabela; `None` quando não há o que conferir.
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
        // Com estado ou transação, a falha da conferência pode ser queda da conexão. Se o ping não responde,
        // a consulta não é enviada: a sessão é descartada e o aviso diz que nada foi enviado, como em
        // `execute_once`. Se o ping responde, o motivo da conferência segue para a grade.
        let em_transacao = self.transaction().is_some() || guard.as_ref().is_some_and(Session::in_transaction);
        let com_estado = self.com_estado();
        let morta = matches!(check, Err(DbError::Edit(_)))
            && (em_transacao || com_estado)
            && !guard.as_mut().is_some_and(|s| s.ping_within(self.tempo_verificacao));
        if morta {
            *guard = None;
            self.set_transaction(None);
            self.set_connection_id(0);
            let mut aviso = if em_transacao {
                "A conexão da transação parou de responder e foi descartada. A transação foi perdida e nada foi \
                 enviado: o servidor desfaz o que não foi confirmado com COMMIT."
                    .to_string()
            } else {
                "A conexão da aba foi descartada e nada foi enviado.".to_string()
            };
            if com_estado {
                aviso = format!("{aviso} {ESTADO_PERDIDO}");
            }
            // sem quem receba o aviso (execução de fundo ou cancelada), a marca fica para a próxima execução do usuário
            if run_id.is_none() || self.is_cancelled(run_id) {
                self.marca_estado();
            } else {
                self.consome_perda(run_id);
            }
            return Err(DbError::Edit(aviso));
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

    /// Handshake do servidor falso; devolve o `db_name` que o cliente enviou (se houver).
    fn server_handshake(stream: &mut TcpStream, conn_id: u32) -> std::io::Result<Option<String>> {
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
        // resposta do cliente: flags(4), max_packet(4), charset(1), reservado(23), usuário, autenticação, banco
        let (_, resp) = read_packet(stream)?;
        let flags = u32::from_le_bytes([resp[0], resp[1], resp[2], resp[3]]);
        let mut i = 32;
        while i < resp.len() && resp[i] != 0 {
            i += 1;
        }
        i += 1;
        if i < resp.len() {
            i += 1 + resp[i] as usize;
        }
        let db = if flags & 0x0008 != 0 && i < resp.len() {
            let fim = resp[i..].iter().position(|&b| b == 0).map_or(resp.len(), |p| i + p);
            Some(String::from_utf8_lossy(&resp[i..fim]).into_owned())
        } else {
            None
        };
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
        Ok(db)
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

    /// `OK` com `SERVER_STATUS_IN_TRANS` (0x0001) e autocommit (0x0002): o que o servidor manda no `BEGIN`.
    fn ok_em_transacao() -> Vec<u8> {
        vec![0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00]
    }

    /// EOF com o bit de transação aberta: o servidor real o mantém enquanto a transação existe.
    fn eof_em_transacao() -> Vec<u8> {
        vec![0xfe, 0x00, 0x00, 0x03, 0x00]
    }

    /// Lê o `COM_PING` da verificação de sessão parada (0x0e).
    fn le_ping(s: &mut TcpStream) {
        let (_, cmd) = read_packet(s).unwrap();
        assert_eq!(cmd[0], 0x0e, "a verificação deveria ser um COM_PING");
    }

    #[test]
    fn sessao_parada_e_muda_detecta_no_limite_e_repete_a_leitura() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            // 1ª conexão: responde a primeira consulta e depois não responde ao ping (VPN caiu)
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 31).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            le_ping(&mut s);
            // 2ª conexão: a leitura é repetida aqui, uma vez
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 32).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
            drop(s);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 31);

        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let inicio = std::time::Instant::now();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        let decorrido = inicio.elapsed();
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 32);
        // a verificação esperou o limite curto (300 ms), não o read_timeout de 15 min
        assert!(decorrido >= Duration::from_millis(300), "{decorrido:?}");
        assert!(decorrido < Duration::from_secs(3), "{decorrido:?}");
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn escrita_em_sessao_parada_roda_uma_vez_e_nunca_repete() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 41).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            // a escrita nunca vai para esta conexão: a verificação não recebe resposta
            le_ping(&mut s);
            // 2ª conexão: a escrita roda aqui uma única vez
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 42).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "UPDATE t SET a = 1");
            write_packet(&mut s2, 1, &ok_packet()).unwrap();
            // nenhuma 3ª conexão e nenhuma repetição da escrita
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(400));
            assert!(listener.accept().is_err(), "a escrita foi repetida");
            drop(s);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "UPDATE t SET a = 1".into(), limit: 10 });
        assert!(answer.is_ok(), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 42);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn consulta_longa_depois_da_verificacao_nao_e_derrubada() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 51).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            // a verificação responde: a conexão está viva
            le_ping(&mut s);
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            // a consulta longa demora mais que o limite do ping: tem de chegar mesmo assim
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT SLEEP(0.5)");
            thread::sleep(Duration::from_millis(500));
            answer_select_one(&mut s);
            let _ = read_packet(&mut s);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT SLEEP(0.5)".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        // a verificação não derrubou a conexão: nenhuma reconexão
        assert_eq!(runner.connection_id(), 51);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn transacao_aberta_com_sessao_parada_avisa_e_nao_reconecta() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 61).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            // a verificação não recebe resposta; nenhuma nova conexão pode aparecer
            le_ping(&mut s);
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(400));
            assert!(listener.accept().is_err(), "a transação foi recriada em outra conexão");
            drop(s);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 })
            .err()
            .expect("a transação perdida deveria ser avisada");
        assert!(matches!(err, DbError::Edit(_)), "{err:?}");
        assert!(err.to_string().contains("transação"), "{err}");
        assert_eq!(runner.connection_id(), 0);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn erro_sql_na_transacao_nao_apaga_o_aviso_de_transacao() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 81).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            // erro de digitação dentro da transação: o servidor mantém a transação aberta
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "UPDATE a SET x = 1");
            write_packet(&mut s, 1, &err_packet(1064, "42000", "You have an error in your SQL syntax")).unwrap();
            // a verificação pós-erro responde com OK de transação aberta: o status volta a valer
            le_ping(&mut s);
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            // depois, a sessão fica parada e muda: a verificação antes do UPDATE não recebe resposta
            le_ping(&mut s);
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(400));
            assert!(listener.accept().is_err(), "a transação foi recriada em outra conexão");
            drop(s);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let erro = runner.execute(Some(run), Request::Query { sql: "UPDATE a SET x = 1".into(), limit: 10 });
        assert!(erro.as_ref().is_err_and(|e| !e.is_connectivity_error()), "{:?}", erro.as_ref().err());
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "UPDATE b SET x = 1".into(), limit: 10 })
            .err()
            .expect("a transação perdida deveria ser avisada");
        assert!(matches!(err, DbError::Edit(_)), "{err:?}");
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn queda_no_meio_da_leitura_numa_transacao_nao_repete() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 91).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            // a leitura chega e a conexão cai no meio dela
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            drop(s);
            // nenhuma 2ª conexão: a transação não pode ser refeita em silêncio
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(400));
            assert!(listener.accept().is_err(), "a leitura foi repetida dentro da transação");
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 })
            .err()
            .expect("a queda no meio da transação deveria ser avisada");
        assert!(matches!(err, DbError::ConnectionLost(_)), "{err:?}");
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn falha_ao_reconectar_nao_vira_perda_nem_repete_a_escrita() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 71).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            le_ping(&mut s);
            // o servidor some de vez: a porta fecha e a reconexão é recusada
            drop(listener);
            thread::sleep(Duration::from_millis(400));
            drop(s);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "UPDATE t SET a = 1".into(), limit: 10 })
            .err()
            .expect("sem servidor, a escrita deveria falhar");
        // a escrita nunca chegou ao servidor: o erro não pode dizer que ela pode ter sido aplicada
        assert!(!matches!(err, DbError::ConnectionLost(_)), "{err:?}");
        assert!(!err.to_string().contains("pode ter sido aplicada"), "{err}");
        drop(runner);
        server.join().unwrap();
    }

    /// Depois de um ping sem resposta, a conexão antiga só pode receber a saída (`COM_QUIT`) ou ver o
    /// fechamento: nenhuma consulta. Quem chama fecha `s` depois.
    fn so_saida_ou_fechamento(s: &mut TcpStream) {
        if let Ok((_, cmd)) = read_packet(s) {
            assert_eq!(cmd[0], 0x01, "a conexão antiga recebeu uma consulta depois da recusa");
        }
    }

    /// Sessão com estado: `primeiro` roda e a conexão para de responder ao ping (como a VPN caindo).
    /// `depois` é recusada sem envio e sem reconectar nessa execução; a seguinte conecta no banco padrão.
    fn recusa_sessao_com_estado(primeiro: &'static str, depois: &'static str) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 101).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), primeiro);
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            le_ping(&mut s);
            so_saida_ou_fechamento(&mut s);
            drop(s);
            // a execução recusada não abre conexão nova
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a execução recusada reconectou");
            listener.set_nonblocking(false).unwrap();
            tx.send(()).unwrap();
            // a execução seguinte conecta no banco da conexão (`demo`), sem o estado perdido
            let (mut s2, _) = listener.accept().unwrap();
            assert_eq!(server_handshake(&mut s2, 102).unwrap().as_deref(), Some("demo"));
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), depois);
            write_packet(&mut s2, 1, &ok_packet()).unwrap();
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: primeiro.into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: depois.into(), limit: 10 })
            .err()
            .expect("a sessão com estado deveria ser recusada");
        assert!(matches!(err, DbError::Edit(_)), "{err:?}");
        assert!(err.to_string().contains("nada foi enviado"), "{err}");
        assert_eq!(runner.connection_id(), 0);
        rx.recv().unwrap();
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: depois.into(), limit: 10 });
        assert!(answer.is_ok(), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 102);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn use_em_script_e_escrita_com_sessao_morta_nao_envia() {
        recusa_sessao_com_estado("USE outro", "DELETE FROM t WHERE id = 1");
    }

    #[test]
    fn set_de_variavel_e_leitura_com_sessao_morta_nao_envia() {
        recusa_sessao_com_estado("SET @x = 1", "SELECT @x");
    }

    #[test]
    fn use_com_comentario_na_frente_e_escrita_com_sessao_morta_nao_envia() {
        recusa_sessao_com_estado("/* c */ USE outro", "UPDATE t SET a = 1");
    }

    #[test]
    fn commit_depois_de_begin_com_sessao_morta_reconecta() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 151).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "COMMIT");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            le_ping(&mut s);
            drop(s);
            // BEGIN e COMMIT não são estado da sessão: a conexão nova atende a leitura, sem recusa
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 152).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "COMMIT".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 152);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn execucao_de_fundo_nao_consome_o_aviso() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let (tx2, rx2) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 111).unwrap();
            let _ = read_packet(&mut s).unwrap();
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            le_ping(&mut s);
            drop(s);
            // a execução de fundo é recusada sem reconectar
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a execução de fundo reconectou");
            listener.set_nonblocking(false).unwrap();
            tx.send(()).unwrap();
            // a recusa do usuário também não reconecta: só a execução seguinte conecta
            rx2.recv().unwrap();
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 112).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SET @x = 1".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let fundo = runner.execute(None, Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(fundo, Err(DbError::Edit(_))), "{:?}", fundo.as_ref().err());
        rx.recv().unwrap();
        let run = runner.begin_run();
        let usuario = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(usuario, Err(DbError::Edit(_))), "{:?}", usuario.as_ref().err());
        tx2.send(()).unwrap();
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 112);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn queda_no_meio_da_leitura_com_estado_avisa_sem_repetir() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 121).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SET @x = 1");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            // a leitura chega e a conexão cai no meio dela
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT @x");
            drop(s);
            // nenhuma repetição nesta execução; a seguinte conecta
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a leitura foi repetida sem o estado");
            listener.set_nonblocking(false).unwrap();
            tx.send(()).unwrap();
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 122).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SET @x = 1".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "SELECT @x".into(), limit: 10 })
            .err()
            .expect("a queda no meio da leitura com estado deveria ser avisada");
        assert!(matches!(err, DbError::ConnectionLost(_)), "{err:?}");
        assert!(err.to_string().contains("refaça o USE e os SET"), "{err}");
        rx.recv().unwrap();
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 122);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn leitura_truncada_com_estado_nao_derruba_a_sessao() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 131).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "USE outro");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            // conferência antes da consulta: a tabela é permanente
            answer_show_create(&mut s, "CREATE TABLE `t` (`id` int PRIMARY KEY)");
            // três linhas com limite 1: a leitura tem de ser drenada, e a conexão continua a mesma
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT id FROM t");
            write_packet(&mut s, 1, &[1]).unwrap();
            write_packet(&mut s, 2, &col_def_packet("id")).unwrap();
            write_packet(&mut s, 3, &eof_packet()).unwrap();
            for (seq, valor) in [(4u8, "1"), (5, "2"), (6, "3")] {
                let mut row = Vec::new();
                lenenc_str(&mut row, valor.as_bytes());
                write_packet(&mut s, seq, &row).unwrap();
            }
            write_packet(&mut s, 7, &eof_packet()).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            let _ = read_packet(&mut s);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "USE outro".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let Ok(Answer::Sets(sets, _)) =
            runner.execute(Some(run), Request::Query { sql: "SELECT id FROM t".into(), limit: 1 })
        else {
            panic!("a leitura truncada deveria voltar com resultado");
        };
        assert!(sets[0].truncated);
        assert_eq!(sets[0].rows.len(), 1);
        assert_eq!(runner.connection_id(), 131);
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 131);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn conexao_nova_abre_no_banco_da_aba() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            assert_eq!(server_handshake(&mut s, 141).unwrap().as_deref(), Some("outro"));
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            let _ = read_packet(&mut s);
        });
        // o destino do `USE outro` sai de `com_banco`, como em `target()`, e a conexão nova abre nele
        let base = ConnInfo::from_url(&format!("mysql://root@127.0.0.1:{port}/demo")).unwrap();
        let info = Arc::new(crate::window::com_banco(base, use_database("USE outro")));
        let runner = Runner::new(info);
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 141);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn set_seguido_de_begin_com_sessao_morta_avisa_as_duas_perdas() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 171).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SET @x = 1");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            le_ping(&mut s);
            so_saida_ou_fechamento(&mut s);
            drop(s);
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a execução recusada reconectou");
            listener.set_nonblocking(false).unwrap();
            tx.send(()).unwrap();
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 172).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SET @x = 1".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 })
            .err()
            .expect("a transação e o SET perdidos deveriam ser avisados");
        assert!(matches!(err, DbError::Edit(_)), "{err:?}");
        // a mensagem cita as duas perdas: a transação e o estado (o SET)
        assert!(err.to_string().contains("transação foi perdida"), "{err}");
        assert!(err.to_string().contains("refaça o USE e os SET"), "{err}");
        assert_eq!(runner.connection_id(), 0);
        rx.recv().unwrap();
        // o aviso foi entregue: a execução seguinte conecta normalmente
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 172);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn erro_sql_em_transacao_com_ping_morto_deixa_aviso() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 181).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "UPDATE a SET x = 1");
            write_packet(&mut s, 1, &err_packet(1064, "42000", "You have an error in your SQL syntax")).unwrap();
            // a verificação depois do erro não recebe resposta: a sessão é descartada, com a transação aberta
            le_ping(&mut s);
            so_saida_ou_fechamento(&mut s);
            drop(s);
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a execução recusada reconectou");
            listener.set_nonblocking(false).unwrap();
            tx.send(()).unwrap();
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 182).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let erro = runner.execute(Some(run), Request::Query { sql: "UPDATE a SET x = 1".into(), limit: 10 });
        assert!(erro.as_ref().is_err_and(|e| !e.is_connectivity_error()), "{:?}", erro.as_ref().err());
        // a sessão caiu com a transação aberta: a próxima execução avisa, em vez de autocommit em outra conexão
        let run = runner.begin_run();
        let recusa = runner
            .execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 })
            .err()
            .expect("a sessão descartada com transação aberta deveria avisar");
        assert!(matches!(recusa, DbError::Edit(_)), "{recusa:?}");
        assert!(recusa.to_string().contains("nada foi enviado"), "{recusa}");
        rx.recv().unwrap();
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 182);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn leitura_truncada_em_transacao_nao_perde_a_transacao() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 161).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            // conferência antes da consulta, dentro da transação: o EOF mantém o bit de transação
            answer_show_create_eof(&mut s, "CREATE TABLE `t` (`id` int PRIMARY KEY)", &eof_em_transacao());
            // três linhas com limite 1: a leitura é drenada e o último EOF diz que a transação continua
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT id FROM t");
            write_packet(&mut s, 1, &[1]).unwrap();
            write_packet(&mut s, 2, &col_def_packet("id")).unwrap();
            write_packet(&mut s, 3, &eof_packet()).unwrap();
            for (seq, valor) in [(4u8, "1"), (5, "2"), (6, "3")] {
                let mut row = Vec::new();
                lenenc_str(&mut row, valor.as_bytes());
                write_packet(&mut s, seq, &row).unwrap();
            }
            write_packet(&mut s, 7, &[0xfe, 0x00, 0x00, 0x03, 0x00]).unwrap();
            // a instrução seguinte cai na mesma conexão, dentro da transação
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            let _ = read_packet(&mut s);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let Ok(Answer::Sets(sets, _)) =
            runner.execute(Some(run), Request::Query { sql: "SELECT id FROM t".into(), limit: 1 })
        else {
            panic!("a leitura truncada deveria voltar com resultado");
        };
        assert!(sets[0].truncated);
        assert_eq!(runner.connection_id(), 161, "a leitura truncada derrubou a transação");
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 161);
        drop(runner);
        server.join().unwrap();
    }

    /// A consulta `sql` com 3 linhas de `demo.itens` e o `eof` final. Com limite 1 o cliente corta o
    /// resultado, mas drena o restante: a sessão continua.
    fn answer_itens_drenado(s: &mut TcpStream, sql: &str, eof: &[u8]) {
        let (_, cmd) = read_packet(s).unwrap();
        assert_eq!(cmd[0], 0x03);
        assert_eq!(String::from_utf8_lossy(&cmd[1..]), sql);
        write_packet(s, 1, &[1]).unwrap();
        write_packet(s, 2, &col_def_packet_origin("demo", "itens", "id")).unwrap();
        write_packet(s, 3, &eof_packet()).unwrap();
        for (seq, valor) in [(4u8, "1"), (5, "2"), (6, "3")] {
            let mut row = Vec::new();
            lenenc_str(&mut row, valor.as_bytes());
            write_packet(s, seq, &row).unwrap();
        }
        write_packet(s, 7, eof).unwrap();
    }

    #[test]
    fn leitura_truncada_em_transacao_mantem_sessao_e_recusa_insercao() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 151).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            for sql in ["SELECT * FROM itens", "SELECT id FROM itens"] {
                answer_show_create_eof(&mut s, "CREATE TABLE `itens` (`id` int PRIMARY KEY)", &eof_em_transacao());
                answer_itens_drenado(&mut s, sql, &eof_em_transacao());
                // a conferência da transação acha a transação desta sessão
                answer_transacao_aberta(&mut s);
            }
            // a instrução seguinte cai na mesma conexão, dentro da transação
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            let _ = read_packet(&mut s);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        for sql in ["SELECT * FROM itens", "SELECT id FROM itens"] {
            let run = runner.begin_run();
            let Ok(Answer::Sets(sets, ed)) = runner.execute(Some(run), Request::Query { sql: sql.into(), limit: 1 })
            else {
                panic!("a leitura truncada deveria voltar com resultado");
            };
            assert!(sets[0].truncated);
            assert_eq!(sets[0].rows.len(), 1);
            assert!(ed.insert.is_none() && ed.table.is_none());
            // o motivo da transação aparece também em `SELECT id`, em vez do "só SELECT *"
            assert_eq!(
                ed.reason.as_deref(),
                Some("Finalize a transação do editor antes de editar pela tabela."),
                "{sql}"
            );
        }
        assert_eq!(runner.connection_id(), 151, "a leitura truncada derrubou a transação");
        assert!(runner.session.lock().unwrap().as_ref().is_some_and(Session::in_transaction));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 151);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn leitura_truncada_com_estado_libera_insercao_sem_transacao() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 152).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "USE outro");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            answer_show_create(&mut s, "CREATE TABLE `itens` (`id` int PRIMARY KEY)");
            answer_itens_drenado(&mut s, "SELECT * FROM itens", &eof_packet());
            // sem transação aberta: a conferência confirma e a sessão segue
            answer_sem_transacao(&mut s);
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s);
            let _ = read_packet(&mut s);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "USE outro".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let Ok(Answer::Sets(sets, ed)) =
            runner.execute(Some(run), Request::Query { sql: "SELECT * FROM itens".into(), limit: 1 })
        else {
            panic!("a leitura truncada deveria voltar com resultado");
        };
        assert!(sets[0].truncated);
        assert_eq!(ed.insert, Some(("demo".to_string(), "itens".to_string())));
        assert!(ed.table.is_none());
        assert_eq!(ed.reason.as_deref(), Some("Use LIMIT para carregar o resultado completo antes de editar."));
        assert_eq!(runner.connection_id(), 152, "a leitura truncada derrubou a sessão com estado");
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 }).unwrap();
        assert_eq!(runner.connection_id(), 152);
        drop(runner);
        server.join().unwrap();
    }

    /// Queda da conexão na conferência antes da consulta, com `preparo` (`USE outro` ou `BEGIN`) na sessão.
    /// A consulta não é enviada: a execução recusa com "nada foi enviado", sem reconectar em silêncio, e a
    /// seguinte conecta normalmente. Devolve o aviso.
    fn queda_na_conferencia(id: u32, preparo: &str) -> DbError {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let preparo_resposta = if preparo == "BEGIN" { ok_em_transacao() } else { ok_packet() };
        let preparo_sql = preparo.to_string();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, id).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), preparo_sql);
            write_packet(&mut s, 1, &preparo_resposta).unwrap();
            // a conferência antes da consulta chega e a conexão cai no meio dela: a consulta nunca chega
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert!(String::from_utf8_lossy(&cmd[1..]).starts_with("SHOW CREATE TABLE"));
            drop(s);
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a sessão com estado foi reconectada em silêncio");
            listener.set_nonblocking(false).unwrap();
            tx.send(()).unwrap();
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, id + 1).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: preparo.into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "SELECT * FROM itens".into(), limit: 10 })
            .err()
            .expect("a queda na conferência com estado deveria ser avisada");
        assert!(matches!(err, DbError::Edit(_)), "{err:?}");
        assert!(err.to_string().contains("nada foi enviado"), "{err}");
        assert_eq!(runner.connection_id(), 0);
        rx.recv().unwrap();
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), id + 1);
        drop(runner);
        server.join().unwrap();
        err
    }

    #[test]
    fn queda_na_conferencia_com_estado_avisa_sem_reconectar() {
        let err = queda_na_conferencia(221, "USE outro");
        assert!(err.to_string().contains("refaça o USE e os SET"), "{err}");
    }

    #[test]
    fn queda_na_conferencia_em_transacao_avisa_sem_reconectar() {
        let err = queda_na_conferencia(231, "BEGIN");
        assert!(err.to_string().contains("transação foi perdida"), "{err}");
    }

    #[test]
    fn cancelamento_durante_ping_da_conferencia_mantem_o_aviso() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx_ping, rx_ping) = mpsc::channel();
        let (tx_fim, rx_fim) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 241).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "USE outro");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            // a conferência diz que é uma view: a aba confere a conexão com um ping, que não é respondido
            answer_show_create(&mut s, "CREATE VIEW `itens` AS SELECT 1");
            le_ping(&mut s);
            tx_ping.send(()).unwrap();
            // o cliente descarta a sessão quando o ping vence
            so_saida_ou_fechamento(&mut s);
            drop(s);
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a recusa reconectou");
            listener.set_nonblocking(false).unwrap();
            tx_fim.send(()).unwrap();
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 242).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_secs(10), Duration::from_secs(1));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "USE outro".into(), limit: 10 }).unwrap();
        let run_id = runner.begin_run();
        let r_exec = runner.clone();
        let handle = thread::spawn(move || {
            r_exec.execute(Some(run_id), Request::Query { sql: "SELECT * FROM itens".into(), limit: 10 })
        });
        rx_ping.recv_timeout(Duration::from_secs(3)).unwrap();
        // o usuário cancela enquanto o ping espera a resposta
        assert_eq!(runner.request_cancel(), CancelAction::Kill(241));
        let err = handle.join().unwrap().err().expect("o cancelamento deveria interromper a execução");
        assert!(matches!(err, DbError::Cancelled), "{err:?}");
        // o aviso de perda não se perdeu no cancelamento: a execução seguinte recusa com o aviso
        let run = runner.begin_run();
        let recusa = runner
            .execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 })
            .err()
            .expect("a sessão com estado descartada deveria avisar");
        assert!(matches!(recusa, DbError::Edit(_)), "{recusa:?}");
        assert!(recusa.to_string().contains("refaça o USE e os SET"), "{recusa}");
        rx_fim.recv().unwrap();
        // a seguinte conecta normalmente
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 242);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn conferencia_falha_com_ping_respondido_segue_a_consulta_com_estado() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 251).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "USE outro");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            // a conferência diz que é uma view, mas a conexão responde ao ping: a consulta segue na mesma sessão
            answer_show_create(&mut s, "CREATE VIEW `itens` AS SELECT 1");
            le_ping(&mut s);
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            answer_itens_drenado(&mut s, "SELECT * FROM itens", &eof_packet());
            let _ = read_packet(&mut s);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_secs(10), Duration::from_secs(1));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "USE outro".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let Ok(Answer::Sets(sets, ed)) =
            runner.execute(Some(run), Request::Query { sql: "SELECT * FROM itens".into(), limit: 1 })
        else {
            panic!("a consulta deveria seguir mesmo com a conferência recusada");
        };
        assert!(sets[0].truncated);
        assert!(ed.insert.is_none() && ed.table.is_none());
        assert_eq!(ed.reason.as_deref(), Some("Use LIMIT para carregar o resultado completo antes de editar."));
        assert_eq!(runner.connection_id(), 251, "a conferência recusada derrubou a sessão com estado");
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn queda_no_meio_da_leitura_em_transacao_avisa_uma_vez() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 211).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            // a leitura chega e a conexão cai no meio dela
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            drop(s);
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a leitura foi repetida dentro da transação");
            listener.set_nonblocking(false).unwrap();
            tx.send(()).unwrap();
            // a perda já foi avisada: a execução seguinte conecta e roda
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 212).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 2");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        let run = runner.begin_run();
        let err = runner
            .execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 })
            .err()
            .expect("a queda no meio da transação deveria ser avisada");
        assert!(matches!(err, DbError::ConnectionLost(_)), "{err:?}");
        rx.recv().unwrap();
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 2".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 212);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn transacao_perdida_em_execucao_de_fundo_avisa_o_usuario() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 201).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "BEGIN");
            write_packet(&mut s, 1, &ok_em_transacao()).unwrap();
            le_ping(&mut s);
            so_saida_ou_fechamento(&mut s);
            drop(s);
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(200));
            assert!(listener.accept().is_err(), "a execução recusada reconectou");
            listener.set_nonblocking(false).unwrap();
            tx.send(()).unwrap();
            let (mut s2, _) = listener.accept().unwrap();
            server_handshake(&mut s2, 202).unwrap();
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "BEGIN".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        // a execução de fundo (sem `run_id`) recebe o aviso, mas não o consome
        let fundo = runner.execute(None, Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(fundo, Err(DbError::Edit(_))), "{:?}", fundo.as_ref().err());
        // o pedido do usuário ainda é recusado, sem enviar nada
        let run = runner.begin_run();
        let usuario = runner
            .execute(Some(run), Request::Query { sql: "UPDATE t SET a = 1".into(), limit: 10 })
            .err()
            .expect("a transação perdida deveria ser recusada também para o usuário");
        assert!(usuario.to_string().contains("nada foi enviado"), "{usuario}");
        rx.recv().unwrap();
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 202);
        drop(runner);
        server.join().unwrap();
    }

    #[test]
    fn use_do_proprio_banco_da_aba_nao_marca_estado() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            server_handshake(&mut s, 191).unwrap();
            let (_, cmd) = read_packet(&mut s).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "USE demo");
            write_packet(&mut s, 1, &ok_packet()).unwrap();
            le_ping(&mut s);
            so_saida_ou_fechamento(&mut s);
            drop(s);
            // sem estado, a sessão morta reconecta: a conexão nova já abre em `demo`
            let (mut s2, _) = listener.accept().unwrap();
            assert_eq!(server_handshake(&mut s2, 192).unwrap().as_deref(), Some("demo"));
            let (_, cmd) = read_packet(&mut s2).unwrap();
            assert_eq!(String::from_utf8_lossy(&cmd[1..]), "SELECT 1");
            answer_select_one(&mut s2);
            let _ = read_packet(&mut s2);
        });
        let runner = Runner::new(mock_info(port)).com_limites(Duration::from_millis(100), Duration::from_millis(300));
        let run = runner.begin_run();
        runner.execute(Some(run), Request::Query { sql: "USE demo".into(), limit: 10 }).unwrap();
        thread::sleep(Duration::from_millis(150));
        let run = runner.begin_run();
        let answer = runner.execute(Some(run), Request::Query { sql: "SELECT 1".into(), limit: 10 });
        assert!(matches!(answer, Ok(Answer::Sets(..))), "{:?}", answer.as_ref().err());
        assert_eq!(runner.connection_id(), 192);
        drop(runner);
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

    /// Conferência de transação aberta (`innodb_trx`) com a transação desta sessão: uma linha, e o EOF
    /// diz que a transação continua.
    fn answer_transacao_aberta(s: &mut TcpStream) {
        let (_, cmd) = read_packet(s).unwrap();
        assert_eq!(cmd[0], 0x03);
        assert!(String::from_utf8_lossy(&cmd[1..]).contains("innodb_trx"));
        write_packet(s, 1, &[1]).unwrap();
        write_packet(s, 2, &col_def_packet("1")).unwrap();
        write_packet(s, 3, &eof_packet()).unwrap();
        let mut row = Vec::new();
        lenenc_str(&mut row, b"1");
        write_packet(s, 4, &row).unwrap();
        write_packet(s, 5, &eof_em_transacao()).unwrap();
    }

    /// `SHOW CREATE TABLE` da conferência de `itens`, com a definição `create` (tabela ou view).
    fn answer_show_create(s: &mut TcpStream, create: &str) {
        answer_show_create_eof(s, create, &eof_packet());
    }

    /// Como [`answer_show_create`], com o EOF `eof` (com transação aberta, traz o bit de transação).
    fn answer_show_create_eof(s: &mut TcpStream, create: &str, eof: &[u8]) {
        let (_, cmd) = read_packet(s).unwrap();
        assert_eq!(cmd[0], 0x03);
        assert!(String::from_utf8_lossy(&cmd[1..]).starts_with("SHOW CREATE TABLE"));
        write_packet(s, 1, &[2]).unwrap();
        write_packet(s, 2, &col_def_packet("Table")).unwrap();
        write_packet(s, 3, &col_def_packet("Create Table")).unwrap();
        write_packet(s, 4, eof).unwrap();
        let mut row = Vec::new();
        lenenc_str(&mut row, b"itens");
        lenenc_str(&mut row, create.as_bytes());
        write_packet(s, 5, &row).unwrap();
        write_packet(s, 6, eof).unwrap();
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
