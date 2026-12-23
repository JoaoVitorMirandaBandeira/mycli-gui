//! Painel do servidor (#36): processos, bloqueios, pulsação, top consultas e variáveis da conexão
//! ativa, numa camada sobre a janela. Só a seção à vista é lida, a cada 2 s, por uma sessão própria
//! e reaproveitada; uma leitura por vez. Fechar o painel ou trocar de conexão encerra a leitura, a
//! sessão e a consulta em curso.
mod regras;
mod render;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use gpui_kit::component::input::{EditorState, InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EntityId, FocusHandle, KeyBinding, SharedString, Subscription, Task,
    WeakEntity, Window, actions,
};
use mygui_core::deadlock::Deadlock;
use mygui_db::server_panel::{
    self, Amostra, Bloqueio, Cadeias, PainelError, PainelResult, Processo, Pulso, Replica, TopConsultas, kill_processo,
    kill_sql,
};
use mygui_db::{ConnInfo, DbResult, ServerInfo, Session, kill_query};

use super::connection::Connection;
use super::window::MainWindow;
use regras::{Alvo, Historico, LinhaArvore};

actions!(server_view, [FecharPainel]);

/// Intervalo entre duas leituras da seção à vista.
const INTERVALO: Duration = Duration::from_secs(2);
/// Quantas consultas o top mostra (pelo tempo total).
const TOP_LIMITE: usize = 50;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", FecharPainel, Some("ServerPanel")),
        KeyBinding::new(secondary!("enter"), crate::tab::RunStatement, Some("ServerPanel")),
    ]);
}

/// As seções do painel. Só a que está à vista é lida.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Secao {
    Processos,
    Bloqueios,
    Pulsacao,
    Top,
    Variaveis,
}

impl Secao {
    pub(crate) const TODAS: [Secao; 5] =
        [Secao::Processos, Secao::Bloqueios, Secao::Pulsacao, Secao::Top, Secao::Variaveis];

    pub(crate) fn rotulo(self) -> &'static str {
        match self {
            Secao::Processos => "Processos",
            Secao::Bloqueios => "Bloqueios",
            Secao::Pulsacao => "Pulsação",
            Secao::Top => "Top consultas",
            Secao::Variaveis => "Variáveis/Status",
        }
    }
}

/// Resultado de uma seção: o dado, ou o motivo para o usuário. Falha numa seção não esconde as outras.
pub(crate) type Res<T> = Result<T, String>;

/// Os bloqueios lidos e as cadeias montadas a partir deles (na thread de leitura, não na tela).
pub(crate) struct Bloqueios {
    pub(crate) lista: Vec<Bloqueio>,
    pub(crate) cadeias: Cadeias,
    pub(crate) linhas: Vec<LinhaArvore>,
}

/// Uma sparkline por métrica da pulsação: as últimas leituras de cada uma (`None` é lacuna).
#[derive(Default)]
pub(crate) struct Tendencias {
    pub(crate) qps: Historico,
    pub(crate) conexoes: Historico,
    pub(crate) ativas: Historico,
    pub(crate) acerto: Historico,
    pub(crate) atraso: Historico,
}

/// O maior atraso dos canais, em segundos. `None` sem réplica ou sem leitura: a sparkline fica sem barra.
fn atraso_maior(replicas: &Option<Res<Vec<Replica>>>) -> Option<f64> {
    let lista = replicas.as_ref()?.as_ref().ok()?;
    lista.iter().filter_map(|r| r.atraso_s).max().map(|s| s as f64)
}

/// A conexão própria do painel: a sessão e a versão do servidor, lidas uma vez.
struct Sessao {
    session: Session,
    servidor: ServerInfo,
}

/// O último deadlock como a tela o mostra: o texto, a leitura em cartões (`None` quando o texto não se
/// entende), quem segura a trava que cada transação espera (na ordem da leitura) e o editor somente leitura
/// do texto original. Tudo isso é calculado quando o texto muda, não a cada desenho.
struct DeadlockVista {
    texto: String,
    leitura: Option<Deadlock>,
    donos: Vec<Option<u32>>,
    editor: Entity<EditorState>,
}

/// O que uma leitura trouxe. `queda` é a conexão perdida: a leitura para até o "Tentar de novo".
#[derive(Default)]
struct Lida {
    processos: Option<Res<Vec<Processo>>>,
    bloqueios: Option<Res<Bloqueios>>,
    deadlock: Option<Res<Option<String>>>,
    amostra: Option<Res<Amostra>>,
    replicas: Option<Res<Vec<Replica>>>,
    top: Option<Res<TopConsultas>>,
    variaveis: Option<Res<BTreeMap<String, String>>>,
    status: Option<Res<BTreeMap<String, String>>>,
    queda: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Estado {
    Pronto,
    /// A conexão caiu (ou não abriu): para de ler até o "Tentar de novo".
    Caiu(String),
}

/// A camada do painel sobre a janela. Dona de uma sessão própria, que fica entre as leituras.
pub(crate) struct ServerView {
    main: WeakEntity<MainWindow>,
    conn: Entity<Connection>,
    info: Arc<ConnInfo>,
    secao: Secao,
    pausado: bool,
    estado: Estado,
    sessao: Option<Sessao>,
    /// Uma leitura está no servidor: nenhuma outra começa.
    em_curso: bool,
    /// A janela desenhou desde a última leitura. Janela oculta não desenha, então não lê.
    desenhou: bool,
    /// O usuário pediu uma leitura (seção nova, Reler, Tentar de novo): a próxima lê mesmo pausado.
    pedido: bool,
    /// Marcado ao fechar: a leitura em curso descarta o que trouxe.
    fechado: Arc<AtomicBool>,
    /// `connection_id` da sessão em uso, para cancelar a consulta em curso ao fechar.
    id_conexao: Arc<AtomicU32>,
    /// Id do processo do próprio painel (não pode ser encerrado).
    proprio: Option<u64>,
    processos: Option<Res<Vec<Processo>>>,
    bloqueios: Option<Res<Bloqueios>>,
    deadlock: Option<Res<Option<String>>>,
    /// O último deadlock como a tela o mostra (refeito só quando o texto muda).
    deadlock_vista: Option<DeadlockVista>,
    /// O texto original do deadlock está aberto (o tique não o fecha).
    deadlock_original_aberto: bool,
    amostra: Option<Amostra>,
    tendencias: Tendencias,
    pulso: Option<Res<Pulso>>,
    replicas: Option<Res<Vec<Replica>>>,
    top: Option<Res<TopConsultas>>,
    variaveis: Option<Res<BTreeMap<String, String>>>,
    status: Option<Res<BTreeMap<String, String>>>,
    filtro_processos: Entity<InputState>,
    filtro_variaveis: Entity<InputState>,
    /// Resultado do último `KILL` ou o motivo de não ter executado.
    aviso: Option<SharedString>,
    focus: FocusHandle,
    _laco: Option<Task<()>>,
    _kill: Vec<Task<()>>,
    _subs: Vec<Subscription>,
}

impl MainWindow {
    /// "Painel do servidor" (paleta e menu da conexão): abre sobre a janela, para a conexão ativa.
    pub fn open_server_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.server_panel.is_some() {
            return;
        }
        let conn = self.active_connection(cx);
        let main = cx.entity().downgrade();
        let panel = cx.new(|cx| ServerView::new(main, conn, window, cx));
        panel.update(cx, |p, cx| p.inicia(cx));
        // o foco vai depois que quem abriu o painel (a paleta, por exemplo) terminar de fechar
        let focus = panel.read(cx).focus.clone();
        window.defer(cx, move |window, cx| window.focus(&focus, cx));
        self.server_panel = Some(panel);
        cx.notify();
    }

    /// Fecha o painel: encerra a leitura, a sessão e a consulta em curso. Não mexe no foco: quem precisa
    /// mostrar o editor usa `revelar_aba`, que fecha o painel e foca o editor.
    pub(crate) fn close_server_panel(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.server_panel.take() else { return };
        panel.update(cx, |p, cx| p.encerra(cx));
        cx.notify();
    }

    /// O trabalho de fechar o app: cancela no servidor a consulta do painel, se houver uma em curso.
    pub(crate) fn server_panel_kill_job(&self, cx: &App) -> Option<Box<dyn FnOnce() + Send>> {
        self.server_panel.as_ref()?.read(cx).kill_job()
    }

    /// A conexão do painel aberto (a janela fecha o painel se a aba ativa mudar de conexão).
    pub(crate) fn server_panel_conn(&self, cx: &App) -> Option<EntityId> {
        Some(self.server_panel.as_ref()?.read(cx).conn.entity_id())
    }
}

impl ServerView {
    fn new(
        main: WeakEntity<MainWindow>,
        conn: Entity<Connection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let info = conn.read(cx).info.clone();
        let filtro_processos = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar processos…"));
        let filtro_variaveis = cx.new(|cx| InputState::new(window, cx).placeholder("buscar nome ou valor…"));
        let mut subs = vec![];
        for filtro in [&filtro_processos, &filtro_variaveis] {
            subs.push(cx.subscribe(filtro, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        subs.push(cx.observe_in(&conn, window, |v, conn, window, cx| v.conexao_mudou(&conn, window, cx)));
        ServerView {
            main,
            conn,
            info,
            secao: Secao::Processos,
            pausado: false,
            estado: Estado::Pronto,
            sessao: None,
            em_curso: false,
            desenhou: true,
            pedido: false,
            fechado: Arc::default(),
            id_conexao: Arc::default(),
            proprio: None,
            processos: None,
            bloqueios: None,
            deadlock: None,
            deadlock_vista: None,
            deadlock_original_aberto: false,
            amostra: None,
            tendencias: Tendencias::default(),
            pulso: None,
            replicas: None,
            top: None,
            variaveis: None,
            status: None,
            filtro_processos,
            filtro_variaveis,
            aviso: None,
            focus: cx.focus_handle(),
            _laco: None,
            _kill: Vec::new(),
            _subs: subs,
        }
    }

    /// Começa o laço: uma leitura por vez, e a próxima só depois que esta acaba e o intervalo passa.
    /// Servidor lento não acumula pedidos.
    fn inicia(&mut self, cx: &mut Context<Self>) {
        self._laco = Some(cx.spawn(async move |this, cx| {
            loop {
                let leitura = match this.update(cx, |v, cx| v.inicia_leitura(cx)) {
                    Ok(leitura) => leitura,
                    // o painel já não existe
                    Err(_) => break,
                };
                if let Some(leitura) = leitura {
                    leitura.await;
                }
                // pede um desenho (janela oculta não desenha, e então a próxima leitura não sai) e vê se
                // o usuário pediu uma leitura durante a anterior: nesse caso não espera o intervalo
                let pedido = match this.update(cx, |v, cx| {
                    cx.notify();
                    v.pedido
                }) {
                    Ok(pedido) => pedido,
                    Err(_) => break,
                };
                if !pedido {
                    cx.background_executor().timer(INTERVALO).await;
                }
            }
        }));
    }

    /// Um pedido do usuário (seção nova, Reler, Tentar de novo, retomar): lê já, sem esperar o próximo
    /// tique. Com uma leitura no servidor, o pedido fica e o laço o pega quando ela acabar.
    fn pede_leitura(&mut self, cx: &mut Context<Self>) {
        self.pedido = true;
        if !self.em_curso {
            self.inicia(cx);
        }
        cx.notify();
    }

    /// Se a conexão do painel caiu (leitura parada até o "Tentar de novo"). Só para os testes.
    #[cfg(test)]
    pub(crate) fn caiu_para_teste(&self) -> bool {
        matches!(self.estado, Estado::Caiu(_))
    }

    /// Para tudo: o laço, a sessão ociosa e a consulta em curso (cancelada no servidor, em segundo plano).
    pub(super) fn encerra(&mut self, cx: &mut Context<Self>) {
        self.fechado.store(true, Ordering::SeqCst);
        self._laco = None;
        self._kill.clear();
        self.sessao = None;
        let id = self.id_conexao.load(Ordering::SeqCst);
        if self.em_curso && id != 0 {
            let info = self.info.clone();
            cx.background_spawn(async move { _ = kill_query(&info, id) }).detach();
        }
    }

    /// O mesmo que `encerra`, para o fechamento do app: devolve o `KILL QUERY` para a janela executar
    /// dentro do prazo de saída.
    pub(crate) fn kill_job(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.fechado.store(true, Ordering::SeqCst);
        let id = self.id_conexao.load(Ordering::SeqCst);
        if !self.em_curso || id == 0 {
            return None;
        }
        let info = self.info.clone();
        Some(Box::new(move || _ = kill_query(&info, id)))
    }

    /// Uma leitura da seção à vista, ou `None` quando não é hora: já há uma no servidor, o painel está
    /// pausado, a janela não desenhou desde a última, a conexão caiu, ou a seção é só de uma vez.
    fn inicia_leitura(&mut self, cx: &mut Context<Self>) -> Option<Task<()>> {
        // com uma leitura no servidor, o pedido fica para depois dela
        if self.em_curso {
            return None;
        }
        // o pedido é consumido aqui, mesmo que nada seja lido agora: senão o laço giraria sem pausa
        let pedido = std::mem::take(&mut self.pedido);
        if self.estado != Estado::Pronto || self.fechado.load(Ordering::SeqCst) {
            return None;
        }
        // um pedido do usuário lê mesmo pausado: senão a seção nova ficaria em "Carregando…" até Retomar
        if !pedido && (self.pausado || !self.desenhou) {
            return None;
        }
        let secao = self.secao;
        // variáveis e status não são relidos a cada tique: só ao entrar na seção ou por "Reler"
        if secao == Secao::Variaveis && self.variaveis.is_some() && self.status.is_some() {
            return None;
        }
        self.em_curso = true;
        self.desenhou = false;
        let info = self.info.clone();
        let sessao = self.sessao.take();
        let fechado = self.fechado.clone();
        let publica = self.id_conexao.clone();
        let trabalho = cx.background_spawn(async move { ler(&info, sessao, secao, &fechado, &publica) });
        Some(cx.spawn(async move |this, cx| {
            let (sessao, lida) = trabalho.await;
            _ = this.update(cx, |v, cx| v.aplica(sessao, lida, cx));
        }))
    }

    fn aplica(&mut self, sessao: Option<Sessao>, lida: Lida, cx: &mut Context<Self>) {
        self.em_curso = false;
        if self.fechado.load(Ordering::SeqCst) {
            return;
        }
        if let Some(s) = &sessao {
            self.proprio = Some(u64::from(s.session.connection_id()));
        }
        if let Some(motivo) = lida.queda {
            self.estado = Estado::Caiu(motivo);
            self.sessao = None;
            self.proprio = None;
            self.amostra = None;
        } else {
            self.sessao = sessao;
        }
        if let Some(r) = lida.processos {
            self.processos = Some(r);
        }
        if let Some(r) = lida.bloqueios {
            self.bloqueios = Some(r);
        }
        if let Some(r) = lida.deadlock {
            self.deadlock = Some(r);
        }
        if let Some(r) = lida.replicas {
            self.replicas = Some(r);
        }
        if let Some(r) = lida.amostra {
            self.pulso = Some(match r {
                Ok(nova) => {
                    // a primeira leitura não tem com o que comparar: mostra os valores, sem taxa
                    let p = match &self.amostra {
                        Some(antes) => server_panel::pulso(antes, &nova),
                        None => server_panel::pulso(&nova, &nova),
                    };
                    let t = &mut self.tendencias;
                    t.qps.empurra(p.qps);
                    t.conexoes.empurra(p.conexoes_por_s);
                    t.ativas.empurra(p.threads_ativas.map(|v| v as f64));
                    t.acerto.empurra(p.acerto_buffer_pool);
                    t.atraso.empurra(atraso_maior(&self.replicas));
                    self.amostra = Some(nova);
                    Ok(p)
                }
                Err(e) => Err(e),
            });
        }
        if let Some(r) = lida.top {
            self.top = Some(r);
        }
        if let Some(r) = lida.variaveis {
            self.variaveis = Some(r);
        }
        if let Some(r) = lida.status {
            self.status = Some(r);
        }
        cx.notify();
    }

    /// O destino mudou de dados (conexão editada) ou caiu: o painel não lê mais por ele, então fecha.
    /// Nunca troca `info` nem a sessão por dentro: uma leitura em voo não pode misturar servidores.
    fn conexao_mudou(&mut self, conn: &Entity<Connection>, window: &mut Window, cx: &mut Context<Self>) {
        let fechar = {
            let c = conn.read(cx);
            *self.info != *c.info || c.is_disconnected()
        };
        if fechar {
            self.fecha(window, cx);
        }
    }

    /// Troca a seção à vista. Sair da pulsação descarta a amostra: voltar não mostra taxa de minutos atrás.
    pub(super) fn muda_secao(&mut self, secao: Secao, cx: &mut Context<Self>) {
        if self.secao == Secao::Pulsacao && secao != Secao::Pulsacao {
            self.amostra = None;
        }
        self.secao = secao;
        self.pede_leitura(cx);
    }

    pub(super) fn alterna_pausa(&mut self, cx: &mut Context<Self>) {
        self.pausado = !self.pausado;
        // a amostra de antes da pausa não serve para a taxa de depois
        self.amostra = None;
        if !self.pausado {
            self.pede_leitura(cx);
        } else {
            cx.notify();
        }
    }

    /// "Tentar de novo" depois de queda: reconecta e lê tudo de novo, inclusive variáveis e status.
    pub(super) fn tenta_de_novo(&mut self, cx: &mut Context<Self>) {
        self.estado = Estado::Pronto;
        self.amostra = None;
        self.sessao = None;
        self.variaveis = None;
        self.status = None;
        self.pede_leitura(cx);
    }

    /// "Reler": variáveis e status saem da tela e são lidos de novo logo.
    pub(super) fn recarrega_variaveis(&mut self, cx: &mut Context<Self>) {
        self.variaveis = None;
        self.status = None;
        self.pede_leitura(cx);
    }

    /// "Abrir no editor": uma aba nova com o texto, sem executar. A aba nova revela o editor, o que fecha
    /// o painel. Tudo é adiado: quem chama está dentro de um clique do painel, e abrir a aba troca a aba
    /// ativa, o que mexe neste mesmo painel (`sync_sidebar_target`).
    pub(crate) fn abre_no_editor(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        let sql = sql.to_string();
        let main = self.main.clone();
        window.defer(cx, move |window, cx| {
            _ = main.update(cx, |w, cx| {
                w.new_tab(&sql, window, cx);
            });
        });
    }

    /// Fechar pelo botão, pelo Escape e quando o destino muda: mostra o editor (`revelar_aba`), que fecha
    /// o painel e devolve o foco. Adiado: quem chama pode estar dentro de uma atualização do próprio painel.
    pub(super) fn fecha(&self, window: &mut Window, cx: &mut Context<Self>) {
        let main = self.main.clone();
        window.defer(cx, move |window, cx| _ = main.update(cx, |w, cx| w.revelar_aba(window, cx)));
    }

    /// Ele é de produção? (a confirmação do `KILL` avisa em destaque)
    pub(super) fn e_producao(&self, cx: &App) -> bool {
        self.conn.read(cx).environment == mygui_db::state_file::Environment::Production
    }

    pub(super) fn somente_leitura(&self, cx: &App) -> bool {
        self.conn.read(cx).read_only
    }

    pub(super) fn rotulo_conexao(&self, cx: &App) -> String {
        self.conn.read(cx).label()
    }

    /// Executa o `KILL` confirmado: relê os processos no servidor e só então encerra, se o alvo confere.
    pub(super) fn executa_kill(&mut self, alvo: Alvo, so_consulta: bool, cx: &mut Context<Self>) {
        // a confirmação ficou aberta depois de o painel fechar: o `KILL` não sai
        if self.fechado.load(Ordering::SeqCst) {
            return;
        }
        if self.somente_leitura(cx) {
            self.aviso = Some("Conexão somente leitura: nada foi encerrado.".into());
            cx.notify();
            return;
        }
        if self.proprio == Some(alvo.id) {
            self.aviso = Some("Esse é o processo do próprio painel: nada foi encerrado.".into());
            cx.notify();
            return;
        }
        let info = self.info.clone();
        let texto = kill_sql(alvo.id, so_consulta);
        self.aviso = Some("Conferindo o processo no servidor…".into());
        cx.notify();
        // cada confirmação tem a sua tarefa: uma nova não apaga o aviso nem o `KILL` de outra ainda em curso
        self._kill.push(cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { encerra_processo(&info, &alvo, so_consulta) }).await;
            _ = this.update(cx, |v, cx| {
                v.aviso = Some(match r {
                    Ok(()) => format!("{texto} enviado.").into(),
                    Err(motivo) => motivo.into(),
                });
                cx.notify();
            });
        }));
    }
}

/// Uma leitura inteira, em segundo plano: conecta se preciso, lê a seção e devolve a sessão para a
/// próxima. Confere `fechado` entre as consultas: fechado, para logo.
fn ler(
    info: &ConnInfo,
    sessao: Option<Sessao>,
    secao: Secao,
    fechado: &AtomicBool,
    publica: &AtomicU32,
) -> (Option<Sessao>, Lida) {
    let mut lida = Lida::default();
    let mut s = match sessao {
        Some(s) => s,
        None => match conecta(info, publica) {
            Ok(s) => s,
            Err(e) => {
                lida.queda = Some(e.to_string());
                return (None, lida);
            }
        },
    };
    let parar = || fechado.load(Ordering::SeqCst);
    if parar() {
        return (Some(s), lida);
    }
    match secao {
        Secao::Processos => {
            lida.processos = Some(registra(s.session.processos(&s.servidor), &mut lida.queda));
        }
        Secao::Bloqueios => {
            lida.bloqueios = Some(registra(le_bloqueios(&mut s), &mut lida.queda));
            if lida.queda.is_none() && !parar() {
                lida.deadlock = Some(registra(s.session.ultimo_deadlock(), &mut lida.queda));
            }
        }
        Secao::Pulsacao => {
            lida.amostra = Some(registra(s.session.amostra_status(), &mut lida.queda));
            if lida.queda.is_none() && !parar() {
                lida.replicas = Some(registra(s.session.replicacao(&s.servidor), &mut lida.queda));
            }
        }
        Secao::Top => {
            lida.top = Some(registra(s.session.top_consultas(TOP_LIMITE), &mut lida.queda));
        }
        Secao::Variaveis => {
            lida.variaveis = Some(registra(s.session.variaveis(), &mut lida.queda));
            if lida.queda.is_none() && !parar() {
                lida.status = Some(registra(s.session.status_global(), &mut lida.queda));
            }
        }
    }
    // erro sem cara de conexão, mas com a sessão morta: vira queda, senão o mesmo erro voltaria a cada tique
    if lida.queda.is_none() && tem_erro(&lida) && !s.session.ping() {
        lida.queda = Some("o servidor deixou de responder".into());
    }
    if lida.queda.is_some() {
        return (None, lida);
    }
    (Some(s), lida)
}

/// Alguma seção lida nesta volta falhou?
fn tem_erro(l: &Lida) -> bool {
    l.processos.as_ref().is_some_and(Result::is_err)
        || l.bloqueios.as_ref().is_some_and(Result::is_err)
        || l.deadlock.as_ref().is_some_and(Result::is_err)
        || l.amostra.as_ref().is_some_and(Result::is_err)
        || l.replicas.as_ref().is_some_and(Result::is_err)
        || l.top.as_ref().is_some_and(Result::is_err)
        || l.variaveis.as_ref().is_some_and(Result::is_err)
        || l.status.as_ref().is_some_and(Result::is_err)
}

/// Abre a sessão do painel e guarda o `connection_id`, para a consulta em curso poder ser cancelada.
fn conecta(info: &ConnInfo, publica: &AtomicU32) -> DbResult<Sessao> {
    // zera antes: um id de sessão velha não pode ficar valendo para o `KILL QUERY` de quem fechar agora
    publica.store(0, Ordering::SeqCst);
    let mut session = Session::connect(info)?;
    publica.store(session.connection_id(), Ordering::SeqCst);
    let servidor = session.server_info()?;
    Ok(Sessao { session, servidor })
}

/// Bloqueios e cadeias. Montar as cadeias é trabalho de leitura, não de desenho.
fn le_bloqueios(s: &mut Sessao) -> PainelResult<Bloqueios> {
    let lista = s.session.bloqueios(&s.servidor)?;
    let cadeias = server_panel::cadeias(&lista);
    let linhas = regras::arvore(&cadeias.cadeias, &cadeias.ciclos, &lista);
    Ok(Bloqueios { lista, cadeias, linhas })
}

/// O resultado de uma seção, como texto para a tela. Conexão caída também vai para `queda`.
fn registra<T, E: Into<PainelError>>(r: Result<T, E>, queda: &mut Option<String>) -> Res<T> {
    r.map_err(|e| {
        let e: PainelError = e.into();
        let conexao = matches!(&e, PainelError::Db(d) if d.is_connectivity_error());
        let motivo = e.to_string();
        if conexao && queda.is_none() {
            *queda = Some(motivo.clone());
        }
        motivo
    })
}

/// O `KILL` confirmado, em segundo plano. Relê os processos com uma sessão própria e curta, e só
/// encerra se o id ainda é do mesmo usuário e host da confirmação. `Err` traz o motivo.
fn encerra_processo(info: &ConnInfo, alvo: &Alvo, so_consulta: bool) -> Result<(), String> {
    let mut s = Session::connect(info).map_err(|e| e.to_string())?;
    let servidor = s.server_info().map_err(|e| e.to_string())?;
    let atual = s.processos(&servidor).map_err(|e| e.to_string())?;
    drop(s);
    regras::confere_alvo(&atual, alvo, so_consulta)?;
    kill_processo(info, alvo.id, so_consulta).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        Bounds, Modifiers, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point, px, size,
    };

    fn replica(atraso_s: Option<u64>) -> Replica {
        Replica { canal: String::new(), atraso_s, io_rodando: "Yes".into(), sql_rodando: "Yes".into() }
    }

    #[test]
    fn atraso_sem_replica_ou_sem_leitura_e_none() {
        assert_eq!(atraso_maior(&None), None);
        assert_eq!(atraso_maior(&Some(Ok(vec![]))), None);
        assert_eq!(atraso_maior(&Some(Err("falhou".to_string()))), None);
    }

    #[test]
    fn atraso_null_nao_vira_zero() {
        // NULL é replicação parada ou sem como medir: a sparkline fica sem barra, não em zero
        assert_eq!(atraso_maior(&Some(Ok(vec![replica(None)]))), None);
        assert_eq!(atraso_maior(&Some(Ok(vec![replica(None), replica(Some(3))]))), Some(3.0));
        assert_eq!(atraso_maior(&Some(Ok(vec![replica(Some(2)), replica(Some(7))]))), Some(7.0));
    }

    /// Um deadlock de duas transações (dados sintéticos): as duas esperam uma pela outra e a (2) é desfeita.
    /// A (2) tem um SQL longo, para o cartão cortar com reticências.
    const DEADLOCK: &str = "2026-12-22 10:00:00 0x1
*** (1) TRANSACTION:
TRANSACTION 421, ACTIVE 5 sec starting index read
MySQL thread id 12, query id 345 localhost app updating
UPDATE conta SET saldo = saldo - 10 WHERE id = 1
*** (1) HOLDS THE LOCK(S):
RECORD LOCKS space id 58 page no 3 n bits 72 index ix_cliente_com_nome_comprido_para_teste of table `demo`.`movimentos_financeiros_do_cliente_novo` trx id 421 lock_mode X
*** (1) WAITING FOR THIS LOCK TO BE GRANTED:
RECORD LOCKS space id 58 page no 4 n bits 80 index PRIMARY of table `demo`.`movimentos_financeiros_do_cliente_novo` trx id 421 lock_mode X locks rec but not gap waiting
*** (2) TRANSACTION:
TRANSACTION 422, ACTIVE 3 sec starting index read
MySQL thread id 13, query id 346 localhost app updating
UPDATE conta SET saldo = saldo + 5 WHERE id = 2 AND nome = 'um-nome-bem-comprido-para-o-cartao-cortar-com-reticencias-e-caber-na-janela-de-mil-pixels'
*** (2) HOLDS THE LOCK(S):
RECORD LOCKS space id 58 page no 4 n bits 80 index PRIMARY of table `demo`.`movimentos_financeiros_do_cliente_novo` trx id 422 lock_mode X locks rec but not gap
*** (2) WAITING FOR THIS LOCK TO BE GRANTED:
RECORD LOCKS space id 58 page no 3 n bits 72 index ix_cliente_com_nome_comprido_para_teste of table `demo`.`movimentos_financeiros_do_cliente_novo` trx id 422 lock_mode X waiting
*** WE ROLL BACK TRANSACTION (2)
";

    /// Desenha o painel com a seção de bloqueios e o último deadlock dado (`None`: nenhum).
    fn desenha(view: &Entity<ServerView>, cx: &mut VisualTestContext, texto: Option<&str>) {
        cx.update(|window, cx| {
            view.update(cx, |v, _| {
                v.secao = Secao::Bloqueios;
                v.deadlock = Some(Ok(texto.map(str::to_string)));
            });
            window.render_frame(cx);
        });
    }

    #[gpui_kit::test]
    fn cartoes_do_deadlock_cabem_em_1000_px_e_o_texto_original_recolhe(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(700.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap();
                let conn = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| ServerView::new(WeakEntity::new_invalid(), conn, window, cx))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(handle, cx);
        desenha(&view, &mut cx, Some(DEADLOCK));
        let primeiro = cx.debug_bounds("deadlock-cartao-1").expect("cartão da transação 1 na tela");
        let segundo = cx.debug_bounds("deadlock-cartao-2").expect("cartão da transação 2 na tela");
        let cartao = [primeiro, segundo];
        let sql = cx.debug_bounds("deadlock-sql-2").expect("SQL do cartão 2 na tela");
        let ligacao = cx.debug_bounds("deadlock-ligacao-1").expect("ligação da transação 1 na tela");
        assert!(ligacao.right() <= px(1000.), "a ligação cabe em 1000 px: {ligacao:?}");
        for b in cartao {
            assert!(b.left() >= px(0.) && b.right() <= px(1000.), "o cartão cabe em 1000 px: {b:?}");
        }
        // o SQL longo fica dentro do cartão: corta, não empurra a largura
        assert!(sql.right() <= cartao[1].right(), "o SQL corta dentro do cartão: {sql:?}");
        // o texto original começa recolhido
        assert!(cx.debug_bounds("deadlock-original-texto").is_none());
        let editor = view.read_with(&cx, |v, _| v.deadlock_vista.as_ref().map(|x| x.editor.entity_id()));
        assert!(editor.is_some(), "a vista do deadlock existe");

        // o clique abre o texto original, que aparece inteiro e continua aberto no desenho seguinte
        let botao = cx.debug_bounds("deadlock-original-botao").expect("botão do texto original na tela");
        cx.simulate_click(botao.center(), Modifiers::default());
        cx.run_until_parked();
        desenha(&view, &mut cx, Some(DEADLOCK));
        let original = cx.debug_bounds("deadlock-original-texto").expect("texto original aberto");
        assert!(original.right() <= px(1000.), "o texto original cabe em 1000 px: {original:?}");
        assert_eq!(view.read_with(&cx, |v, _| v.deadlock_vista.as_ref().map(|x| x.editor.entity_id())), editor);
        assert!(
            view.read_with(&cx, |v, cx| v
                .deadlock_vista
                .as_ref()
                .is_some_and(|x| x.editor.read(cx).value() == DEADLOCK))
        );

        // texto que não se entende: sem cartões, o texto aparece direto, como antes
        desenha(&view, &mut cx, Some("texto cortado sem transação"));
        assert!(cx.debug_bounds("deadlock-cartao-1").is_none());
        assert!(cx.debug_bounds("deadlock-original-botao").is_none());
        assert!(cx.debug_bounds("deadlock-original-texto").is_some());
    }
}
