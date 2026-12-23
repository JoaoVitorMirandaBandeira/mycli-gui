//! A janela principal: cabeçalho, lateral de tabelas, abas e a aba ativa.
//!
//! Cada aba tem o seu destino (conexão salva + banco). Os destinos são compartilhados por
//! (alias, banco): duas abas no mesmo banco usam o mesmo schema e o mesmo status. Trocar a
//! conexão ou o banco na aba ativa troca só o destino dela.
mod commands;
mod connections;
mod consultas;
mod consultas_dialog;
mod datagrip;
mod er_map;
mod goto;
mod header;
mod tabela_editor;
pub use header::MACOS_TRAFFIC_LIGHTS;
mod help;
pub(crate) mod history;
mod objects;
mod passphrase;
mod password;
mod schemas;
mod settings;
mod settings_mcp;
pub(crate) use settings::AiRuntime;
mod shutdown;
mod sidebar;
mod tab_bar;
mod troca_senha;
mod vault;
pub(crate) use vault::read_ai_secret;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, EntityId, Focusable as _, Global, InteractiveElement,
    IntoElement, KeyBinding, KeyDownEvent, MouseButton, MouseMoveEvent, ParentElement, Render, Styled, Subscription,
    Task, WeakEntity, Window, actions, div, px,
};
use mygui_core::history::HistEntry;
use mygui_core::session::{Session, TabState};
use mygui_core::tabs::{Abas, Fechadas, aba_do_atalho};
use mygui_core::target::resolve_alias;
use mygui_db::{ConnInfo, SavedConnection, definition_history, state_file};

use gpui_kit::component::WindowExt as _;

use crate::connection::{Connection, LIMITS};
use crate::server_view::ServerView;
use crate::tab::{Tab, TabEvent};
use crate::theme::Palette;
use crate::update::Updater;

actions!(
    window,
    [
        NewTab,
        CloseTab,
        NextTab,
        PrevTab,
        OpenHistory,
        OpenShortcuts,
        ReopenTab,
        OpenGoTo,
        OpenCommands,
        OpenFuzzyHistory,
        SaveQuery
    ]
);
actions!(window, [GoTab1, GoTab2, GoTab3, GoTab4, GoTab5, GoTab6, GoTab7, GoTab8, GoTab9]);

/// A lateral de tabelas está aberta? (a grade de cada aba precisa saber a própria largura)
#[derive(Clone, Copy)]
pub(crate) struct SidebarOpen(pub bool);

impl Global for SidebarOpen {}

/// Largura da lateral, arrastável na borda direita.
#[derive(Clone, Copy)]
pub(crate) struct SidebarWidth(pub f32);

impl Global for SidebarWidth {}

pub(crate) const SIDEBAR_DEFAULT: f32 = 250.;
const SIDEBAR_MIN: f32 = 160.;
const SIDEBAR_MAX: f32 = 640.;

/// Quanto a lateral ocupa na janela: 0 quando escondida.
pub(crate) fn sidebar_extent(cx: &App) -> f32 {
    if cx.try_global::<SidebarOpen>().is_none_or(|s| s.0) {
        cx.try_global::<SidebarWidth>().map_or(SIDEBAR_DEFAULT, |w| w.0)
    } else {
        0.
    }
}

pub(crate) fn bind_keys(cx: &mut App) {
    schemas::bind_keys(cx);
    // execução (F5, Ctrl+Enter, Ctrl+E, Ctrl+Shift+Enter) não fica na janela: valeria para o filtro
    // da lateral. Quem executa é a aba (`tab::key_bindings`); o mapa só revela o editor.
    cx.bind_keys([
        KeyBinding::new(secondary!("t"), NewTab, None),
        KeyBinding::new("alt-n", NewTab, None),
        KeyBinding::new(secondary!("w"), CloseTab, None),
        KeyBinding::new("alt-w", CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new(secondary!("shift-t"), ReopenTab, None),
        KeyBinding::new(secondary!("1"), GoTab1, None),
        KeyBinding::new(secondary!("2"), GoTab2, None),
        KeyBinding::new(secondary!("3"), GoTab3, None),
        KeyBinding::new(secondary!("4"), GoTab4, None),
        KeyBinding::new(secondary!("5"), GoTab5, None),
        KeyBinding::new(secondary!("6"), GoTab6, None),
        KeyBinding::new(secondary!("7"), GoTab7, None),
        KeyBinding::new(secondary!("8"), GoTab8, None),
        KeyBinding::new(secondary!("9"), GoTab9, None),
        KeyBinding::new("alt-h", OpenHistory, None),
        KeyBinding::new("f1", OpenShortcuts, None),
        KeyBinding::new(secondary!("p"), OpenGoTo, None),
        KeyBinding::new(secondary!("shift-p"), OpenCommands, None),
        KeyBinding::new(secondary!("r"), OpenFuzzyHistory, None),
        KeyBinding::new(secondary!("shift-s"), SaveQuery, None),
    ]);
    goto::bind_keys(cx);
}

#[derive(Debug, PartialEq, Eq)]
enum AliasAction {
    OpenNewTab,
    RetargetCurrentTab,
    BlockTransaction,
}

fn alias_action(
    connection_new_tab: bool,
    current_alias: Option<&str>,
    target_alias: &str,
    has_managed_work: bool,
) -> AliasAction {
    if connection_new_tab && current_alias != Some(target_alias) {
        AliasAction::OpenNewTab
    } else if has_managed_work {
        AliasAction::BlockTransaction
    } else {
        AliasAction::RetargetCurrentTab
    }
}

/// Quanto esperar depois da última mudança antes de gravar a sessão.
const SAVE_DELAY: Duration = Duration::from_millis(300);

/// Recupera o `state.json` pelo `.bak` se ele estiver ilegível ou sumido (#274). Devolve o motivo quando não deu
/// para recuperar. Quando deu, a pendência já está no próprio arquivo, e o alerta dela sai de
/// [`MainWindow::mostra_aviso_pendente`].
fn recupera_state(path: &std::path::Path) -> Option<String> {
    let e = state_file::recupera(path).err()?;
    Some(match e {
        state_file::StateError::Unreadable(_) | state_file::StateError::Ausente(_) => "Não consegui ler o state.json nem o .bak. As gravações ficam paradas até o arquivo ser corrigido, e as marcas de Produção e somente leitura não se sabem agora.".to_string(),
        outro => format!("Não consegui recuperar o state.json pelo .bak ({outro}). As gravações ficam paradas até o problema ser resolvido."),
    })
}

/// O alerta do `state.json` (#274), com os avisos em parágrafos. Um alerta, e não um toast, porque pede que
/// as marcas de Produção sejam conferidas.
fn alerta_de_estado(avisos: &[String], window: &mut Window, cx: &mut App) {
    let texto = avisos.join("\n\n");
    window.open_alert_dialog(cx, move |alert, _, _| alert.title("state.json").description(texto.clone()));
}

/// O alerta da pendência de recuperação (#274). Só o OK tira a pendência, e grava no arquivo as marcas da sessão que
/// ele perdeu. Fechar de outro jeito a deixa no arquivo: a janela a mostra de novo ao fechar, ao salvar uma conexão,
/// numa recuperação nova ou na próxima abertura (gravações comuns não reabrem o alerta dispensado).
fn alerta_da_pendencia(janela: WeakEntity<MainWindow>, texto: String, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (ok, fechado) = (janela.clone(), janela.clone());
        alert
            .title("state.json")
            .description(texto.clone())
            .on_ok(move |_, _, cx| {
                _ = ok.update(cx, |w, cx| w.confirma_aviso(cx));
                true
            })
            .on_close(move |_, _, cx| {
                _ = fechado.update(cx, |w, _| w.aviso_aberto = false);
            })
    });
}

/// De onde a janela abriu: a conexão inicial (alias `None` se veio de `MYGUI_DSN`).
pub struct Home {
    pub alias: Option<String>,
    pub info: ConnInfo,
}

/// Um destino aberto: o estado da conexão e a observação que repinta a janela.
struct Target {
    conn: Entity<Connection>,
    _sub: Subscription,
}

pub struct MainWindow {
    home: Home,
    saved: Vec<SavedConnection>,
    connection_new_tab: bool,
    /// Último banco escolhido em cada conexão salva (ao trocar de conexão, volta a ele).
    last_db: BTreeMap<String, String>,
    /// Histórico de consultas (chave `hist` do `state.json`), da mais nova para a mais antiga.
    hist: Vec<HistEntry>,
    /// Destinos abertos, por (alias, banco); "" quando não há alias ou banco.
    targets: HashMap<(String, String), Target>,
    /// Senhas em uso, só em memória (digitadas no pedido, lidas do cofre ou recém-salvas):
    /// alias → (usuário@host:porta, senha).
    session_passwords: HashMap<String, (String, String)>,
    /// "Mover senhas para o cofre" em andamento (um segundo clique espera este).
    moving_to_vault: bool,
    /// Conexões com o pedido de senha aberto (não abrir dois para a mesma).
    prompting: HashSet<String>,
    /// Destinos SSH com o pedido de frase aberto ou cancelado (#29), por `ssh_host`. Cancelar (Esc) mantém
    /// o destino aqui: as notificações da conexão não reabrem o pedido; o botão do estado pede de novo.
    prompting_frase: HashSet<String>,
    /// Conexões (por alias) com o diálogo de troca de senha expirada aberto (#288): não abrir dois.
    prompting_troca: HashSet<String>,
    /// Trocas de senha enviadas e sem resposta (#288), por destino (conta e túnel). Não some quando o diálogo
    /// fecha: só a resposta do servidor tira a chave, e enquanto ela está aqui nenhuma outra troca sai.
    troca_em_voo: HashSet<String>,
    /// Frases (#29) que o usuário marcou para guardar no cofre, por `ssh_host`, com as conexões que as
    /// esperavam: a frase só vai ao cofre quando uma dessas conexões abrir com ela.
    frases_a_guardar: HashMap<String, (String, Vec<EntityId>)>,
    /// Senhas digitadas com "Guardar no cofre do sistema" (#22), por alias: (usuário@host:porta, senha). Só
    /// vão ao cofre quando a conexão abre com elas; um `1045` ou a troca de conexão tira a pendência.
    senhas_a_guardar: HashMap<String, (String, String)>,
    /// Senhas que o usuário guardou ou apagou durante uma importação que espera o cofre (#22). A tarefa da
    /// importação lê este mapa antes de cada escrita, e ele sobrevive à janela (por isso é `Rc`).
    senhas_tocadas: connections::SenhasTocadas,
    /// Conexões salvas marcadas como somente leitura (`connections` do `state.json`, #30).
    read_only: HashSet<String>,
    environments: HashMap<String, state_file::Environment>,
    handle: gpui_kit::AnyWindowHandle,
    /// Filtro do seletor de bancos do cabeçalho.
    db_filter: Entity<InputState>,
    tabs: Abas<Entity<Tab>>,
    /// Abas fechadas com texto, para o Ctrl+Shift+T.
    closed: Fechadas<TabState>,
    filter: Entity<InputState>,
    sidebar: bool,
    sidebar_width: f32,
    /// Arrastando a borda da lateral.
    resizing_sidebar: bool,
    open_tables: HashSet<String>,
    /// Destino da aba ativa quando a lateral foi montada: mudou, as tabelas abertas não valem.
    sidebar_target: Option<EntityId>,
    /// Assinaturas de cada aba, soltas quando ela fecha.
    tab_subs: HashMap<EntityId, Vec<Subscription>>,
    updater: Entity<Updater>,
    /// Contribuintes do "Sobre", buscados no GitHub na primeira abertura.
    contributors: Option<Entity<help::Contributors>>,
    /// `state.json` da sessão; `None` sem `HOME`.
    state_path: Option<PathBuf>,
    /// Última definição vista de cada objeto (`ddl_seen.json`), na mesma pasta do `state.json`.
    definition_history: Option<PathBuf>,
    /// Definição devolvida no lugar do `SHOW CREATE` nos testes que passam por `open_definition`.
    #[cfg(test)]
    definition_for_test: Option<String>,
    /// O aviso de fechar a janela com edições pendentes já está na tela.
    close_prompt: bool,
    /// O alerta da pendência de recuperação do `state.json` (#274) está na tela: não se abre outro por cima.
    aviso_aberto: bool,
    /// A pendência já apareceu num fechar desta janela: o fechar seguinte fecha, sem prender a pessoa (#274).
    aviso_ao_fechar: bool,
    /// As Configurações abertas: o teste de conexão delas pode estar usando a IA. Fraco, para o diálogo não
    /// ficar vivo por causa desta referência.
    ajustes: Option<WeakEntity<settings::SettingsDialog>>,
    /// Carimbo da pendência que o alerta já mostrou nesta janela ([`state_file::recuperacao_quando`]). A gravação só
    /// reabre o alerta de uma pendência ainda não mostrada: o dispensado (Esc, X) não volta a cada tecla (#274).
    aviso_visto: Option<u64>,
    /// Gravação pendente: cada mudança substitui a anterior (debounce).
    _save: Task<()>,
    /// Leitura do mapa do banco (◫ na lateral); um novo clique substitui o anterior.
    _er_map: Task<()>,
    map: Option<er_map::OpenMap>,
    /// Editor de tabela (#35) aberto no lugar da aba ativa.
    editor_tabela: Option<tabela_editor::OpenTableEditor>,
    /// Tela "Comparar schemas" (#37): no lugar do editor enquanto estiver aberta.
    schemas: Option<schemas::Comparar>,
    /// Leituras de telas de comparação já fechadas que ainda rodam (ver `schemas::LeiturasSoltas`).
    leituras_soltas: schemas::LeiturasSoltas,
    /// Leituras de definição de objetos em andamento (#35), uma por pedido; cada uma sai ao
    /// terminar, e fechar a janela cancela todas.
    definitions: HashMap<objects::DefinitionKey, Task<()>>,
    /// Grupos de objetos recolhidos na lateral (procedures, functions...).
    collapsed_groups: HashSet<sidebar::Group>,
    /// A lateral de consultas salvas (#34): modo, pasta, leitura e filtro.
    consultas: consultas::Painel,
    _subs: Vec<Subscription>,
    /// Painel do servidor (#36) sobre a janela, da conexão ativa; `None` quando fechado.
    pub(crate) server_panel: Option<Entity<ServerView>>,
}

impl MainWindow {
    /// `relaunch` diz como reabrir o app depois de uma atualização (argumentos e DSN). `alias_pedido` diz que o
    /// alias de `home` veio da linha de comando (`my-gui <conexão>`): só ele muda a aba em que a janela abre (#293).
    pub fn new(
        home: Home,
        saved: Vec<SavedConnection>,
        relaunch: mygui_update::Relaunch,
        alias_pedido: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar tabelas e objetos…"));
        let db_filter = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar bancos…"));
        let state_path = state_file::path();
        // com o `state.json`, a sessão é gravada: o relançamento não repete o alias pedido, e a janela reaberta volta
        // à aba em que estava (#293)
        let relaunch = relancamento_sem_alias(relaunch, home.alias.as_deref(), alias_pedido, state_path.is_some());
        let updater = cx.new(|cx| Updater::new(relaunch, cx));
        let subs = vec![
            cx.observe(&updater, |_, _, cx| cx.notify()),
            cx.subscribe(&db_filter, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&filter, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        // antes de qualquer leitura, o `state.json` ilegível ou sumido volta pelo `.bak` (#274)
        let erro_de_recuperacao = state_path.as_deref().and_then(recupera_state);
        let session = state_path.as_deref().map(state_file::load_session).unwrap_or_default();
        let doc = state_path.as_deref().map(state_file::load).unwrap_or_default();
        let pasta_consultas = state_file::pref(&doc, consultas::PREF_PASTA).and_then(|v| v.as_str()).map(PathBuf::from);
        let consultas = consultas::Painel::novo(pasta_consultas, window, cx);
        let editor_prefs = crate::editor::Preferences::from_doc(&doc);
        cx.set_global(editor_prefs);
        crate::theme::set_editor_contrast(editor_prefs.high_contrast, cx);
        crate::theme::follow_system(window, cx);
        let read_only = state_file::read_only_aliases(&doc);
        crate::plan_view::set_ribbon_open(state_file::pref_flag(&doc, crate::plan_view::RIBBON_PREF_KEY));
        cx.set_global(AiRuntime::from_doc(&doc));
        cx.set_global(SidebarOpen(!session.sidebar_hidden));
        let sidebar_width =
            session.sidebar_width.map_or(SIDEBAR_DEFAULT, |w| (w as f32).clamp(SIDEBAR_MIN, SIDEBAR_MAX));
        cx.set_global(SidebarWidth(sidebar_width));
        let mut this = MainWindow {
            home,
            saved,
            connection_new_tab: state_file::pref_flag(&doc, settings::CONNECTION_NEW_TAB),
            last_db: session.dbs.clone(),
            hist: session.hist.clone(),
            targets: HashMap::new(),
            session_passwords: HashMap::new(),
            moving_to_vault: false,
            prompting: HashSet::new(),
            prompting_frase: HashSet::new(),
            prompting_troca: HashSet::new(),
            troca_em_voo: HashSet::new(),
            frases_a_guardar: HashMap::new(),
            senhas_a_guardar: HashMap::new(),
            senhas_tocadas: Default::default(),
            read_only,
            environments: state_file::environments(&doc),
            handle: window.window_handle(),
            db_filter,
            tabs: Abas::new(),
            closed: Fechadas::default(),
            filter,
            sidebar: !session.sidebar_hidden,
            sidebar_width,
            resizing_sidebar: false,
            open_tables: HashSet::new(),
            sidebar_target: None,
            tab_subs: HashMap::new(),
            updater,
            contributors: None,
            state_path,
            definition_history: definition_history::path(),
            #[cfg(test)]
            definition_for_test: None,
            close_prompt: false,
            aviso_aberto: false,
            aviso_ao_fechar: false,
            ajustes: None,
            aviso_visto: None,
            _save: Task::ready(()),
            _er_map: Task::ready(()),
            map: None,
            editor_tabela: None,
            schemas: None,
            leituras_soltas: Default::default(),
            definitions: HashMap::new(),
            collapsed_groups: HashSet::new(),
            consultas,
            _subs: subs,
            server_panel: None,
        };
        // voltar o foco para a janela relê a pasta das consultas (só com a lista aberta): sem vigiar arquivos
        let ativacao = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.consultas.modo == consultas::Modo::Consultas {
                this.recarregar_consultas(cx);
            }
        });
        this._subs.push(ativacao);
        // a sessão anterior volta: cada aba com o próprio alias e banco, e a aba ativa
        if session.tabs.is_empty() {
            this.new_tab("", window, cx);
        } else {
            for t in &session.tabs {
                this.open_saved_tab(t, window, cx);
            }
            // `my-gui <conexão>` abre na conexão pedida (#293); sem pedido, ou sem conexão salva com esse alias,
            // a aba ativa é a que a sessão diz
            let pedida = this.home.alias.clone().filter(|_| alias_pedido);
            let aberta = pedida.is_some_and(|alias| this.ativa_conexao_pedida(&alias, window, cx));
            if !aberta {
                this.activate(session.act, window, cx);
            }
        }
        // o erro de recuperação e a pendência (#274) vão para alertas quando a janela já estiver pronta
        if let Some(erro) = erro_de_recuperacao {
            window.defer(cx, move |window, cx| alerta_de_estado(&[erro], window, cx));
        }
        let pendencia = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            _ = pendencia.update(cx, |w, cx| w.mostra_aviso_pendente(window, cx));
        });
        // fechar a janela grava na hora, sem esperar o debounce, e cancela no servidor as
        // consultas em andamento (senão o MySQL seguiria executando depois que o app saiu)
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |w, cx| w.should_close(window, cx)).unwrap_or(true)
        });
        this
    }

    /// Abre uma aba guardada (sessão anterior ou aba fechada): cada uma com o próprio alias,
    /// banco e limite.
    fn open_saved_tab(&mut self, t: &TabState, window: &mut Window, cx: &mut Context<Self>) -> Entity<Tab> {
        let aliases: Vec<String> = self.saved.iter().map(|s| s.alias.clone()).collect();
        let alias = resolve_alias(&t.alias, &aliases, self.home.alias.as_deref());
        // sem alias (MYGUI_DSN) o banco salvo não vale: é o da URL
        let db = match &alias {
            None => None,
            Some(a) if t.db.is_empty() => self.last_db.get(a).cloned(),
            Some(_) => Some(t.db.clone()),
        };
        let conn = self.target(alias, db, cx);
        let tab = self.open_tab(&t.sql, conn, window, cx);
        tab.update(cx, |tab, _| {
            if LIMITS.contains(&t.limit) {
                tab.limit = t.limit;
            }
            tab.pinned = t.pinned;
            tab.set_saved_chart_state(t.chart.as_ref());
        });
        tab
    }

    /// Ctrl+Shift+T: reabre a última aba fechada (texto, destino e limite).
    pub fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.closed.pop() {
            let tab = self.open_saved_tab(&t, window, cx);
            window.focus(&tab.read(cx).editor.focus_handle(cx), cx);
        }
    }

    /// Ctrl+1…9: vai direto para a aba (9 = a última).
    fn go_to_tab(&mut self, digit: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = aba_do_atalho(digit, self.tabs.len())
            && i != self.tabs.ativa()
        {
            self.activate(i, window, cx);
        }
    }

    /// Encerra a IA antes de o app sair: cancela o pedido em curso de cada aba (e o assistente) e o teste de
    /// conexão das Configurações abertas, e só então mata os processos e apaga as pastas do Grok (`close_all`).
    /// Cancelar antes é o que impede um pedido ainda em preparação de criar a pasta do prompt depois do `close_all`.
    fn encerrar_ia(&self, cx: &mut Context<Self>) {
        for t in self.tabs.itens().to_vec() {
            t.update(cx, |t, cx| {
                t.cancel_ai(cx);
                t.fechar_assist(cx);
            });
        }
        if let Some(ajustes) = self.ajustes.as_ref().and_then(WeakEntity::upgrade) {
            ajustes.update(cx, |f, _| f.cancel_probe());
        }
        mygui_ai::close_all();
    }

    /// Instala a atualização. Se der certo, o app sai (`cx.quit()`) sem passar pelo fechamento da janela:
    /// por isso a IA é encerrada logo antes, já no momento da saída.
    fn instalar_atualizacao(&self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        self.updater.update(cx, |u, cx| {
            u.install(cx, move |app| {
                _ = this.update(app, |w, cx| w.encerrar_ia(cx));
            });
        });
    }

    /// `KILL QUERY` de toda aba que está executando, esperando no máximo `KILL_DEADLINE`.
    fn kill_running_queries(&self, cx: &App) {
        let mut jobs: Vec<Box<dyn FnOnce() + Send>> = self
            .tabs
            .itens()
            .iter()
            .filter_map(|t| t.read(cx).kill_on_close())
            .map(|(runner, id)| Box::new(move || runner.kill(id)) as Box<dyn FnOnce() + Send>)
            .collect();
        // a leitura de "Comparar schemas" tem `KILL QUERY` próprio, no mesmo prazo (também a de uma
        // tela já fechada que ainda roda)
        if let Some(cmp) = &self.schemas {
            jobs.extend(cmp.jobs_de_cancelamento());
        }
        jobs.extend(schemas::jobs_de_cancelamento_soltas(&self.leituras_soltas));
        // o `KILL QUERY` da consulta do painel do servidor, se ele estiver lendo
        jobs.extend(self.server_panel_kill_job(cx));
        for tab in self.tabs.itens() {
            tab.read(cx).close_runner();
        }
        if !jobs.is_empty() {
            shutdown::run_bounded(jobs, shutdown::KILL_DEADLINE);
        }
    }

    pub fn saved(&self) -> &[SavedConnection] {
        &self.saved
    }

    /// A conexão salva `alias` está marcada como somente leitura?
    pub fn is_read_only(&self, alias: &str) -> bool {
        self.read_only.contains(alias)
    }

    fn environment(&self, alias: &str) -> state_file::Environment {
        self.environments.get(alias).copied().unwrap_or_default()
    }

    pub fn updater(&self) -> &Entity<Updater> {
        &self.updater
    }

    pub fn tabs(&self) -> &[Entity<Tab>] {
        self.tabs.itens()
    }

    pub fn active_tab(&self) -> &Entity<Tab> {
        self.tabs.ativo()
    }

    /// Destino da aba ativa: o que o cabeçalho e a lateral mostram.
    pub fn active_connection(&self, cx: &App) -> Entity<Connection> {
        self.tabs.ativo().read(cx).connection().clone()
    }

    /// Destino aberto para (alias, banco), criado (e conectado em segundo plano) na primeira vez.
    fn target(&mut self, alias: Option<String>, db: Option<String>, cx: &mut Context<Self>) -> Entity<Connection> {
        let key = (alias.clone().unwrap_or_default(), db.clone().unwrap_or_default());
        if let Some(t) = self.targets.get(&key) {
            return t.conn.clone();
        }
        let base = match alias.as_deref().and_then(|a| self.saved.iter().find(|s| s.alias == a)) {
            Some(s) => s.info.clone(),
            None => self.home.info.clone(),
        };
        let info = com_banco(base, db);
        let info = self.with_session_password(alias.as_deref(), info);
        let read_only = alias.as_ref().is_some_and(|a| self.read_only.contains(a));
        let environment = alias.as_deref().map(|a| self.environment(a)).unwrap_or_default();
        let conn = cx.new(|cx| Connection::new(info, alias, cx));
        conn.update(cx, |c, _| {
            c.read_only = read_only;
            c.environment = environment;
        });
        let sub = cx.observe(&conn, |this, conn, cx| {
            this.on_connection_changed(&conn, cx);
            cx.notify();
        });
        self.targets.insert(key, Target { conn: conn.clone(), _sub: sub });
        conn
    }

    /// Destino para uma aba nova: o da aba ativa (como a v1), ou o da janela sem abas.
    fn current_target(&mut self, cx: &mut Context<Self>) -> Entity<Connection> {
        match self.tabs.get(self.tabs.ativa()) {
            Some(t) => t.read(cx).connection().clone(),
            None => {
                let alias = self.home.alias.clone();
                self.target(alias, None, cx)
            }
        }
    }

    fn open_query_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.revelar_aba(window, cx);
        let origin = self.active_tab().clone();
        let conn = origin.read(cx).connection().clone();
        let paths = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Abrir consulta SQL".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let file = match paths.await {
                Ok(Ok(Some(paths))) => {
                    let Some(path) = paths.into_iter().next() else { return };
                    cx.background_spawn(async move { std::fs::read_to_string(path) }).await.map_err(|e| e.to_string())
                }
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(e)) => Err(e.to_string()),
            };
            _ = this.update_in(cx, |this, window, cx| match file {
                Ok(file) => {
                    let tab = this.open_tab("", conn, window, cx);
                    // a linha de escopo (`-- my-gui:`) de uma consulta salva na lista não vai para o editor
                    tab.update(cx, |t, cx| {
                        t.read_query_file(mygui_db::saved_queries::corpo_do_arquivo(&file), window, cx)
                    });
                    this.schedule_save(cx);
                }
                Err(error) => origin.update(cx, |tab, cx| {
                    tab.toast(format!("Não foi possível abrir a consulta: {error}"), window, cx);
                }),
            });
        })
        .detach();
    }

    pub fn new_tab(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) -> Entity<Tab> {
        let conn = self.current_target(cx);
        self.open_tab(sql, conn, window, cx)
    }

    fn open_tab(
        &mut self,
        sql: &str,
        conn: Entity<Connection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Tab> {
        let tab = cx.new(|cx| Tab::new(sql, &conn, window, cx));
        // o título da aba muda ao digitar: a janela redesenha a barra de abas
        let observe = cx.observe(&tab, |_, _, cx| cx.notify());
        let subscription = cx.subscribe_in(&tab, window, |this, emitter, e: &TabEvent, window, cx| match e {
            // Ctrl+clique no ↗ de uma FK: o registro abre numa aba nova, no mesmo destino
            TabEvent::Open { sql } => {
                let conn = emitter.read(cx).connection().clone();
                let tab = this.open_tab(sql, conn, window, cx);
                tab.update(cx, |t, cx| t.run(false, window, cx));
            }
            // "Abrir em nova aba" no plano: a aba nova leva o SQL e, se já se tem o plano, mostra-o
            TabEvent::OpenPlan { sql, report } => {
                let conn = emitter.read(cx).connection().clone();
                let tab = this.open_tab(sql, conn, window, cx);
                if let Some(report) = report {
                    tab.update(cx, |t, cx| t.show_plan(report.clone(), sql.trim().to_string(), window, cx));
                }
            }
            TabEvent::Changed => this.schedule_save(cx),
            // "Comparar resultado com outra aba…" (#37): a comparação junta as outras abas com grade
            TabEvent::Compare => this.compare_tabs(emitter, window, cx),
            TabEvent::Ran { sql } => {
                let c = emitter.read(cx).connection().read(cx);
                let (alias, db) = (c.alias.clone().unwrap_or_default(), c.info.db.clone().unwrap_or_default());
                this.record_history(sql.clone(), alias, db, cx);
            }
            TabEvent::Finished { sql, outcome } => this.finish_history(sql, outcome.clone(), cx),
            // `USE banco` deu certo: só esta aba passa a usar esse banco
            TabEvent::UseDb { db } => {
                let alias = emitter.read(cx).connection().read(cx).alias.clone();
                this.retarget(emitter, alias, Some(db.clone()), window, cx);
            }
        });
        self.tab_subs.insert(tab.entity_id(), vec![observe, subscription]);
        let i = self.tabs.push(tab.clone());
        self.activate(i, window, cx);
        tab
    }

    /// Põe a aba num destino (alias + banco). As outras abas ficam como estavam.
    fn retarget(
        &mut self,
        tab: &Entity<Tab>,
        alias: Option<String>,
        db: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let (Some(a), Some(d)) = (&alias, db.as_ref().filter(|d| !d.is_empty())) {
            self.last_db.insert(a.clone(), d.clone());
        }
        let conn = self.target(alias, db, cx);
        tab.update(cx, |t, cx| t.set_connection(conn, cx));
        self.sync_sidebar_target(window, cx);
        self.prompt_if_needed(cx);
        self.schedule_save(cx);
        cx.notify();
    }

    /// Relê o `~/.myclirc` e as marcas do `state.json` sem mexer nos destinos já abertos. Com a pendência de
    /// recuperação no arquivo (#274), as marcas da memória não somem: o arquivo recuperado pode ser mais antigo.
    /// Devolve se a pendência existe; quem chama decide se abre o alerta.
    fn reload_saved(&mut self) -> bool {
        if let Some(path) = mygui_db::saved::myclirc_path() {
            self.saved = mygui_db::saved::load(&path);
        }
        let mut pendente = false;
        if let Some(path) = &self.state_path {
            // sem ler o `state.json` de verdade, as marcas da memória valem até ele voltar (sem o `.bak`, #274)
            if let Ok(doc) = state_file::load_estrito(path) {
                let mut read_only = state_file::read_only_aliases(&doc);
                let mut environments = state_file::environments(&doc);
                pendente = state_file::recuperacao_pendente(&doc).is_some();
                if pendente {
                    read_only.extend(self.read_only.iter().cloned());
                    for (alias, env) in &self.environments {
                        // a Produção da memória vale sempre; o resto segue o arquivo, e a memória preenche o que falta
                        if *env == state_file::Environment::Production || !environments.contains_key(alias) {
                            environments.insert(alias.clone(), *env);
                        }
                    }
                }
                self.read_only = read_only;
                self.environments = environments;
            }
        }
        pendente
    }

    /// Uma conexão foi gravada ou apagada no formulário (#274): a marca que ela tem agora (`alias`, `ro`, `env`) vale
    /// na memória e no arquivo, mesmo com a pendência de recuperação, que não a traz de volta. `antigo` é o nome de
    /// antes, se mudou; apagar é `None` com `ro` falso e `Unspecified`. Apagar não libera o alerta dispensado.
    pub fn protecao_editada(&mut self, antigo: Option<&str>, alias: &str, ro: bool, env: state_file::Environment) {
        for nome in antigo.into_iter().chain([alias]) {
            self.read_only.remove(nome);
            self.environments.remove(nome);
        }
        if ro {
            self.read_only.insert(alias.into());
        }
        if env != state_file::Environment::Unspecified {
            self.environments.insert(alias.into(), env);
        }
    }

    /// A conexão foi salva no formulário (#274): o alerta da pendência, se foi dispensado, volta no próximo `saved_changed`.
    pub fn conexao_gravada(&mut self) {
        self.aviso_visto = None;
    }

    /// O `~/.myclirc` mudou (criar, editar, apagar): relê as conexões e atualiza o seletor sem
    /// reiniciar. Destinos abertos de uma conexão editada reconectam com os dados novos; os de
    /// uma conexão apagada saem da lista (as abas que já os usam seguem até fechar).
    pub fn saved_changed(&mut self, cx: &mut Context<Self>) {
        if self.reload_saved() {
            // depois do formulário que chamou (ele pode fechar o próprio diálogo logo em seguida)
            let janela = cx.entity().downgrade();
            cx.defer(move |cx| {
                _ = janela.update(cx, |w, cx| w.mostra_pendencia_nao_vista(cx));
            });
        }
        let keys: Vec<(String, String)> = self.targets.keys().cloned().collect();
        for key in keys {
            if key.0.is_empty() {
                continue;
            }
            match self.saved.iter().find(|s| s.alias == key.0) {
                Some(s) => {
                    let db = (!key.1.is_empty()).then(|| key.1.clone());
                    let info = ConnInfo { db: db.or_else(|| s.info.db.clone()), ..s.info.clone() };
                    let info = self.with_session_password(Some(&key.0), info);
                    let read_only = self.read_only.contains(&key.0);
                    let environment = self.environment(&key.0);
                    self.targets[&key].conn.update(cx, |c, cx| {
                        c.read_only = read_only;
                        c.environment = environment;
                        cx.notify();
                        c.set_info(info, cx)
                    });
                }
                None => {
                    self.targets.remove(&key);
                }
            }
        }
        cx.notify();
    }

    /// Falha de conexões (`~/.myclirc`, cofre do sistema, troca de conexão): o recado aparece num alerta na própria
    /// janela, com ou sem foco, sem trazê-la para a frente. Abre depois do ciclo atual, porque quem chama pode estar
    /// com a janela emprestada (um formulário, um botão): o `update` nela falharia e o aviso sumiria.
    pub(crate) fn show_connection_error(&mut self, message: &str, cx: &mut Context<Self>) {
        let message = message.to_string();
        let handle = self.handle;
        cx.defer(move |cx| {
            // o único erro possível é a janela ter fechado: sem janela, não há onde mostrar o aviso
            _ = handle.update(cx, move |_, window, cx| {
                window.open_alert_dialog(cx, move |alert, _, _| alert.title("Conexões").description(message.clone()));
            });
        });
    }

    /// Seletor de conexão: usa o último banco e respeita a preferência de abrir em nova aba.
    pub fn choose_alias(&mut self, alias: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.saved.iter().any(|s| s.alias == alias) {
            return;
        }
        let db = self.last_db.get(alias).cloned();
        let tab = self.active_tab().clone();
        let (current_alias, has_managed_work) = {
            let t = tab.read(cx);
            (t.connection().read(cx).alias.clone(), t.has_managed_work())
        };
        match alias_action(self.connection_new_tab, current_alias.as_deref(), alias, has_managed_work) {
            AliasAction::OpenNewTab => {
                let conn = self.target(Some(alias.to_string()), db, cx);
                self.open_tab("", conn, window, cx);
            }
            AliasAction::BlockTransaction => {
                self.show_connection_error("Encerre a transação antes de trocar a conexão ou o banco.", cx);
                return;
            }
            AliasAction::RetargetCurrentTab => {
                self.retarget(&tab, Some(alias.to_string()), db, window, cx);
            }
        }
        // Escolher de novo uma conexão desconectada no seletor reconecta.
        let conn = self.active_connection(cx);
        if conn.read(cx).is_disconnected() {
            conn.update(cx, |c, cx| c.reload(cx));
        }
    }

    /// Abre uma aba nova diretamente numa conexão salva (usado por pedidos de instância única). Devolve
    /// se abriu: uma conexão salva depois de a janela abrir só vale depois de reler o `~/.myclirc` (#46).
    pub fn open_alias_tab(&mut self, alias: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.saved.iter().any(|s| s.alias == alias) {
            self.reload_saved();
        }
        if !self.saved.iter().any(|s| s.alias == alias) {
            return false;
        }
        let db = self.last_db.get(alias).cloned();
        let conn = self.target(Some(alias.to_string()), db, cx);
        self.open_tab("", conn.clone(), window, cx);
        if conn.read(cx).is_disconnected() {
            conn.update(cx, |c, cx| c.reload(cx));
        }
        true
    }

    /// `my-gui <conexão>` com sessão restaurada (#293): ativa a primeira aba restaurada vazia nessa conexão. Sem
    /// ela, abre uma aba nova nela, como `open_alias_tab`. Aba com SQL não é usada. Devolve se a conexão ficou ativa.
    fn ativa_conexao_pedida(&mut self, alias: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let vazia = self.tabs.itens().iter().position(|t| {
            let t = t.read(cx);
            t.connection().read(cx).alias.as_deref() == Some(alias) && t.editor.read(cx).value().trim().is_empty()
        });
        match vazia {
            Some(i) => {
                self.activate(i, window, cx);
                true
            }
            None => self.open_alias_tab(alias, window, cx),
        }
    }

    /// Abre uma aba NOVA numa conexão salva, com `sql` no editor, e não executa nada: quem roda é o
    /// usuário (#41). `database` vazio ou ausente usa o banco padrão da conexão. Não mexe nas abas que
    /// já existem. Recusa conexão não salva e de Produção.
    pub fn open_sql_tab(
        &mut self,
        alias: &str,
        database: Option<&str>,
        sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.saved.iter().any(|s| s.alias == alias) {
            // o alias pode ter sido salvo depois de a janela abrir: relê antes de recusar
            self.reload_saved();
        }
        let saved = self.saved.iter().any(|s| s.alias == alias);
        // o ambiente também é o relido acima: Produção continua recusada mesmo com o alias novo
        let production = self.environment(alias) == state_file::Environment::Production;
        if let Some(motivo) = sql_tab_refusal(saved, production) {
            return Err(format!("'{alias}': {motivo}"));
        }
        let db = database.filter(|d| !d.is_empty()).map(str::to_string);
        let conn = self.target(Some(alias.to_string()), db, cx);
        self.open_tab(sql, conn.clone(), window, cx);
        if conn.read(cx).is_disconnected() {
            conn.update(cx, |c, cx| c.reload(cx));
        }
        Ok(())
    }

    /// Seletor de banco do cabeçalho: a aba ativa passa para o banco, na mesma conexão.
    pub fn choose_db(&mut self, db: &str, window: &mut Window, cx: &mut Context<Self>) {
        let alias = self.active_connection(cx).read(cx).alias.clone();
        let tab = self.active_tab().clone();
        if tab.read(cx).has_managed_work() {
            self.show_connection_error("Encerre a transação antes de trocar a conexão ou o banco.", cx);
            return;
        }
        self.retarget(&tab, alias, Some(db.to_string()), window, cx);
    }

    /// "linhas máx." do cabeçalho: vale para a aba ativa.
    pub fn choose_limit(&mut self, limit: usize, cx: &mut Context<Self>) {
        self.active_tab().update(cx, |t, cx| {
            t.limit = limit;
            cx.notify();
        });
        self.schedule_save(cx);
    }

    pub fn activate(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.revelar_aba(window, cx);
        self.tabs.ativar(i);
        self.sync_sidebar_target(window, cx);
        self.prompt_if_needed(cx);
        self.focar_aba_ativa(window, cx);
        self.schedule_save(cx);
        cx.notify();
    }

    /// Trocou o destino da aba ativa (outra aba, conexão ou banco): fecha as colunas abertas e o
    /// painel do servidor, que é de uma conexão só. O painel fecha mostrando o editor, com o foco nele.
    fn sync_sidebar_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.tabs.get(self.tabs.ativa()).map(|t| t.read(cx).connection().entity_id());
        if id != self.sidebar_target {
            self.sidebar_target = id;
            self.open_tables.clear();
        }
        if self.server_panel_conn(cx).is_some_and(|conn| Some(conn) != id) {
            self.revelar_aba(window, cx);
        }
    }

    /// Agenda a gravação da sessão em `SAVE_DELAY`; uma nova chamada antes disso cancela a anterior.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self._save = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            // a gravação pode recuperar o `state.json`: o alerta abre só se a pendência ainda não foi mostrada (#274)
            _ = this.update(cx, |w, cx| {
                if w.save_now(cx) {
                    w.mostra_pendencia_nao_vista(cx);
                }
            });
        });
    }

    /// O alerta da pendência de recuperação do `state.json` (#274), quando ela existe e o alerta não está na tela.
    /// Para a abertura e o fechar, que já têm a janela em mãos. Quem só tem a entidade usa
    /// [`MainWindow::mostra_aviso_pendente_na_janela`].
    /// Devolve se o alerta abriu agora.
    fn mostra_aviso_pendente(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // a flag só segura com o diálogo mesmo na tela; um alerta dispensado (Esc, X) não segura nada
        if self.aviso_aberto && window.has_active_dialog(cx) {
            return false;
        }
        let Some((texto, quando)) = self.texto_da_pendencia() else { return false };
        self.aviso_aberto = true;
        self.aviso_visto = Some(quando);
        alerta_da_pendencia(cx.entity().downgrade(), texto, window, cx);
        true
    }

    /// Como [`MainWindow::mostra_aviso_pendente`], pelo handle da própria janela (que não depende de ela estar com o
    /// foco). Só abre fora do ciclo atual, para o formulário que chamou poder terminar antes.
    fn mostra_aviso_pendente_na_janela(&mut self, cx: &mut Context<Self>) {
        let Some((texto, quando)) = self.texto_da_pendencia() else { return };
        let janela = cx.entity().downgrade();
        let segurar = self.aviso_aberto;
        // a flag só segura se o diálogo também está na tela; e só fica marcada se o alerta abriu de fato
        let resultado = self.handle.update(cx, move |_, window, cx| {
            if segurar && window.has_active_dialog(cx) {
                return false;
            }
            alerta_da_pendencia(janela, texto, window, cx);
            true
        });
        match resultado {
            Ok(true) => {
                self.aviso_aberto = true;
                self.aviso_visto = Some(quando);
            }
            Ok(false) => {}
            Err(_) => self.aviso_aberto = false,
        }
    }

    /// Abre o alerta da pendência só se ela ainda não foi mostrada nesta janela (#274). É o caminho das gravações e do
    /// `saved_changed`: o alerta dispensado (Esc, X) não volta a cada gravação; volta com uma recuperação nova, ao
    /// salvar uma conexão ([`MainWindow::conexao_gravada`]) ou ao fechar a janela.
    fn mostra_pendencia_nao_vista(&mut self, cx: &mut Context<Self>) {
        if self.pendencia_nao_vista() {
            self.mostra_aviso_pendente_na_janela(cx);
        }
    }

    /// Há pendência de recuperação no arquivo que o alerta desta janela ainda não mostrou (ver `aviso_visto`).
    fn pendencia_nao_vista(&self) -> bool {
        self.texto_da_pendencia().is_some_and(|(_, quando)| self.aviso_visto != Some(quando))
    }

    /// O texto do alerta da pendência (#274), se ela existe, com o carimbo dela. Lista as marcas desta sessão que o
    /// arquivo recuperado não tem: o OK as grava nele, então a pessoa vê quais são, e tira uma marca editando a conexão.
    fn texto_da_pendencia(&self) -> Option<(String, u64)> {
        let path = self.state_path.as_deref()?;
        let doc = state_file::load_estrito(path).ok()?;
        let mut texto = state_file::recuperacao_pendente(&doc)?;
        let quando = state_file::recuperacao_quando(&doc);
        let env_do_arquivo = state_file::environments(&doc);
        let ro_do_arquivo = state_file::read_only_aliases(&doc);
        // por conexão, as marcas que o OK vai gravar
        let mut mantidas: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (alias, env) in &self.environments {
            if *env == state_file::Environment::Production
                && env_do_arquivo.get(alias) != Some(&state_file::Environment::Production)
            {
                mantidas.entry(alias.as_str()).or_default().push("Produção");
            }
        }
        for alias in &self.read_only {
            if !ro_do_arquivo.contains(alias) {
                mantidas.entry(alias.as_str()).or_default().push("somente leitura");
            }
        }
        if !mantidas.is_empty() {
            let lista: Vec<String> =
                mantidas.iter().map(|(alias, marcas)| format!("{alias} ({})", marcas.join(" e "))).collect();
            texto.push_str(&format!(
                "\n\nMarcas mantidas desta sessão: {}. Para tirar uma delas, edite a conexão.",
                lista.join(", ")
            ));
        }
        Some((texto, quando))
    }

    /// O OK do alerta da pendência (#274): grava no arquivo as marcas desta sessão que ele perdeu (Produção e somente
    /// leitura) e tira a pendência, na mesma escrita. Depois recarrega as marcas, que chegam aos destinos abertos pelo
    /// `saved_changed`. Se a gravação falha, a pendência segue no arquivo e um alerta diz o erro.
    fn confirma_aviso(&mut self, cx: &mut Context<Self>) {
        self.aviso_aberto = false;
        let Some(path) = self.state_path.clone() else { return };
        let producao: HashSet<String> = self
            .environments
            .iter()
            .filter(|(_, env)| **env == state_file::Environment::Production)
            .map(|(alias, _)| alias.clone())
            .collect();
        match state_file::confirma_recuperacao(&path, &producao, &self.read_only) {
            Ok(()) => {
                // uma recuperação nova, depois deste OK, volta a avisar no próximo fechar
                self.aviso_ao_fechar = false;
                self.aviso_visto = None;
                self.saved_changed(cx);
            }
            Err(e) => {
                // o OK não passou: a pendência segue, e o alerta não some para sempre (volta na próxima abertura)
                let erro = format!(
                    "Não consegui confirmar o aviso do state.json ({e}). Ele continua pendente e volta, no mais tardar, na próxima abertura."
                );
                let handle = self.handle;
                cx.defer(move |cx| {
                    _ = handle.update(cx, |_, window, cx| alerta_de_estado(&[erro], window, cx));
                });
            }
        }
    }

    /// O que se guarda de uma aba: título, SQL, destino e limite.
    fn tab_state(&self, tab: &Entity<Tab>, cx: &App) -> TabState {
        let t = tab.read(cx);
        let c = t.connection().read(cx);
        TabState {
            title: t.title.to_string(),
            sql: t.editor.read(cx).value().to_string(),
            pinned: t.pinned,
            alias: c.alias.clone().unwrap_or_default(),
            db: c.info.db.clone().unwrap_or_default(),
            limit: t.limit,
            chart: t.saved_chart_state(),
        }
    }

    /// Grava abas, SQL, aba ativa e o alias e banco de cada uma. Sem alias (conexão vinda de
    /// `MYGUI_DSN`), não grava: uma URL de teste não deve trocar a sessão salva do dia a dia.
    /// Devolve se a pendência de recuperação do `state.json` existe depois da gravação (#274).
    fn save_now(&self, cx: &App) -> bool {
        let Some(path) = &self.state_path else { return false };
        // sem alias a sessão não é gravada, mas a pendência de recuperação das outras gravações ainda aparece
        if self.home.alias.is_none() {
            return state_file::aviso_pendente(path).is_some();
        }
        let tabs: Vec<TabState> = self.tabs.itens().iter().map(|t| self.tab_state(t, cx)).collect();
        let alias = self.active_connection(cx).read(cx).alias.clone().unwrap_or_default();
        let session = Session {
            alias,
            dbs: self.last_db.clone(),
            act: self.tabs.ativa(),
            tabs,
            sidebar_hidden: !self.sidebar,
            hist: self.hist.clone(),
            sidebar_width: Some(self.sidebar_width.round() as u32),
        };
        if let Err(e) = state_file::save_session(path, &session) {
            eprintln!("não foi possível gravar a sessão: {e}");
        }
        state_file::aviso_pendente(path).is_some()
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar = !self.sidebar;
        cx.set_global(SidebarOpen(self.sidebar));
        self.schedule_save(cx);
        cx.notify();
    }

    /// Arrasto da borda da lateral: `x` é a posição do mouse na janela.
    fn drag_sidebar(&mut self, x: f32, cx: &mut Context<Self>) {
        let w = x.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        if (w - self.sidebar_width).abs() >= 0.5 {
            self.sidebar_width = w;
            cx.set_global(SidebarWidth(w));
            cx.notify();
        }
    }

    fn end_sidebar_drag(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.resizing_sidebar) {
            self.schedule_save(cx);
        }
    }

    /// ▥ na lateral: mostra ou esconde as colunas da tabela.
    pub fn toggle_columns(&mut self, table: &str, cx: &mut Context<Self>) {
        if !self.open_tables.remove(table) {
            self.open_tables.insert(table.to_string());
            let conn = self.active_connection(cx);
            conn.update(cx, |c, cx| c.ensure_columns([table], cx));
        }
        cx.notify();
    }

    /// "Desconectar" do menu de conexões: fecha as sessões de todas as abas na conexão da aba
    /// ativa (em qualquer banco) e deixa cada destino dela desconectado.
    pub fn disconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_connection(cx);
        let conns: Vec<Entity<Connection>> = match active.read(cx).alias.clone() {
            Some(alias) => self.targets.iter().filter(|(k, _)| k.0 == alias).map(|(_, t)| t.conn.clone()).collect(),
            None => vec![active],
        };
        if self.tabs.itens().iter().any(|tab| {
            let tab = tab.read(cx);
            conns.contains(tab.connection()) && tab.has_managed_work()
        }) {
            self.show_connection_error("Encerre as transações antes de desconectar.", cx);
            return;
        }
        for tab in self.tabs.itens().to_vec() {
            if conns.iter().any(|c| c == tab.read(cx).connection()) {
                tab.update(cx, |t, cx| t.drop_session(window, cx));
            }
        }
        for conn in conns {
            conn.update(cx, |c, cx| c.disconnect(cx));
        }
        // o painel do servidor lê pela conexão que acabou de cair: sai mostrando o editor
        if self.server_panel.is_some() {
            self.revelar_aba(window, cx);
        }
        cx.notify();
    }

    /// ⟳ na lateral: relê tabelas e colunas do destino da aba ativa.
    pub fn reload_schema(&mut self, cx: &mut Context<Self>) {
        let conn = self.active_connection(cx);
        conn.update(cx, |c, cx| c.reload(cx));
    }

    /// Clique na versão do cabeçalho: checagem manual.
    pub fn check_updates(&mut self, cx: &mut Context<Self>) {
        self.updater.update(cx, |u, cx| u.check(true, cx));
    }

    /// Abre `SELECT` da tabela numa aba nova e executa (clique na lateral). O nome vai entre
    /// crases (palavra reservada, hífen) e o `LIMIT` mantém a edição pela grade disponível.
    pub fn open_table(&mut self, table: &str, window: &mut Window, cx: &mut Context<Self>) {
        let sql = format!("SELECT * FROM `{}` LIMIT 200;", table.replace('`', "``"));
        let tab = self.new_tab(&sql, window, cx);
        tab.update(cx, |t, cx| t.run(false, window, cx));
    }

    /// ⓘ na lateral: `DESCRIBE` da tabela numa aba nova.
    pub fn open_structure(&mut self, table: &str, window: &mut Window, cx: &mut Context<Self>) {
        let sql = format!("DESCRIBE `{}`;", table.replace('`', "``"));
        let tab = self.new_tab(&sql, window, cx);
        tab.update(cx, |t, cx| t.run(false, window, cx));
    }

    /// Índices na lateral: `SHOW INDEX` da tabela numa aba nova, com criar e excluir índice.
    pub fn open_indexes(&mut self, table: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(db) = self.active_connection(cx).read(cx).info.db.clone() else { return };
        let tab = self.new_tab(&crate::tab::show_index_sql(&db, table), window, cx);
        tab.update(cx, |t, cx| {
            t.set_index_target(db, table.to_string());
            t.run(false, window, cx);
        });
    }

    /// ◫ na lateral (#38): o mapa do banco atual (tabelas, FKs declaradas e as deduzidas pelo
    /// nome, com a confiança) em Mermaid `erDiagram`, copiado para colar num README, numa issue
    /// ou no mermaid.live. A leitura é em segundo plano, numa conexão só para ela.
    pub fn copy_er_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let conn = self.active_connection(cx).read(cx);
        let (info, db) = (conn.info.clone(), conn.schema.db.clone());
        let tab = self.active_tab().clone();
        if db.is_empty() {
            tab.update(cx, |t, cx| t.toast("Escolha um banco para copiar o mapa", window, cx));
            return;
        }
        tab.update(cx, |t, cx| t.toast("Lendo o mapa do banco…", window, cx));
        let work = cx.background_spawn(async move {
            let (tables, relations) = mygui_db::Session::connect(&info)?.er_map(&db)?;
            Ok::<_, mygui_db::DbError>((tables.len(), relations.len(), mygui_core::er::mermaid(&tables, &relations)))
        });
        self._er_map = cx.spawn_in(window, async move |_, cx| {
            let r = work.await;
            _ = tab.update_in(cx, |t, window, cx| match r {
                Ok((tables, links, text)) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    t.toast(format!("Mapa copiado em Mermaid: {tables} tabelas, {links} ligações"), window, cx);
                }
                Err(e) => t.toast(format!("Não leu o mapa: {e}"), window, cx),
            });
        });
    }

    /// ▶ Executar do cabeçalho: roda na aba ativa, onde quer que esteja o foco.
    pub fn run_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.executar_aba(window, cx, |t, window, cx| t.run(false, window, cx));
    }

    /// ■ Cancelar do cabeçalho: cancela a consulta da aba ativa.
    pub fn cancel_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_tab().clone().update(cx, |t, cx| t.cancel(window, cx));
    }

    /// Ctrl+W: com o mapa aberto, fecha só o mapa; sem ele, fecha a aba ativa.
    fn close_ativa(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // com o editor de tabela na frente, Ctrl+W fecha a tela (pedindo antes, se houver rascunho); mas
        // o painel do servidor, se estiver na frente, é que sai (`revelar_aba` abaixo)
        if self.server_panel.is_none() && self.editor_na_aba_ativa() {
            self.pedir_fechar_editor(window, cx);
            return;
        }
        if !self.revelar_aba(window, cx) {
            self.close(self.tabs.ativa(), window, cx);
        }
    }

    /// Fecha a aba `i`; com alterações pendentes na grade, pergunta antes. O mapa não sai aqui:
    /// só sai quando a aba dele fecha de verdade (`close_now`).
    pub fn close(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(i) else { return };
        if self.editor_tabela.as_ref().is_some_and(|e| e.tab == tab.entity_id()) {
            self.pedir_fechar_editor(window, cx);
            return;
        }
        let transaction = tab.read(cx).has_managed_work();
        if !transaction && !tab.read(cx).has_pending_edits(cx) {
            self.close_now(i, window, cx);
            return;
        }
        let (this, tab) = (cx.entity().downgrade(), tab.downgrade());
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, tab) = (this.clone(), tab.clone());
            alert
                .title("Fechar a aba e descartar as alterações pendentes?")
                .description(if transaction {
                    "As alterações da transação ainda pendentes serão revertidas quando a conexão fechar."
                } else {
                    "As células alteradas, as linhas marcadas para excluir e a linha nova ainda não foram gravadas."
                })
                .ok_text(if transaction { "Rollback e fechar" } else { "Descartar e fechar" })
                .cancel_text("Voltar")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    _ = this.update(cx, |w, cx| {
                        // a posição pode ter mudado com o diálogo aberto: procura a aba de novo
                        let found = tab.upgrade().and_then(|t| w.tabs.itens().iter().position(|x| *x == t));
                        if let Some(i) = found {
                            w.close_now(i, window, cx);
                        }
                    });
                    true
                })
        });
    }

    /// Fechar a última aba abre uma vazia: a janela nunca fica sem editor. Uma consulta em
    /// andamento é cancelada no servidor (`KILL QUERY`) e as assinaturas da aba são soltas.
    fn close_now(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.tabs.get(i).map(|t| t.entity_id()) else { return };
        // o mapa é da aba ativa: só sai se for a aba dele que fecha, e antes de a lista mudar
        if self.map.as_ref().is_some_and(|m| m.tab == id) {
            self.revelar_aba(window, cx);
        }
        // o editor de tabela é desta aba: a aba não fecha com ele aberto (a tela pede antes de sair)
        if self.editor_tabela.as_ref().is_some_and(|e| e.tab == id) {
            self.pedir_fechar_editor(window, cx);
            return;
        }
        let Some(tab) = self.tabs.remover(i) else { return };
        self.tab_subs.remove(&tab.entity_id());
        // aba sem texto não vale reabrir (como na v1)
        if !tab.read(cx).editor.read(cx).value().trim().is_empty() {
            let closed = self.tab_state(&tab, cx);
            self.closed.push(closed);
        }
        tab.update(cx, |t, cx| {
            t.cancel_ai(cx);
            t.fechar_assist(cx);
        });
        if tab.read(cx).is_running() {
            tab.update(cx, |t, cx| t.cancel(window, cx));
        }
        tab.read(cx).close_runner();
        if self.tabs.is_empty() {
            self.new_tab("", window, cx);
        } else if self.map.is_none() {
            self.activate(self.tabs.ativa(), window, cx);
        } else {
            // com o mapa aberto, a aba ativa é a dele (que não fechou): `activate` o fecharia
            cx.notify();
        }
        self.schedule_save(cx);
    }

    /// Fechar a janela (X, Alt+F4): grava a sessão na hora. Com edições pendentes na grade de
    /// alguma aba, não fecha: pergunta antes. Devolve se a janela pode fechar já.
    fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // a pendência de recuperação do `state.json` (#274) é mostrada antes de fechar, uma vez por janela (e de novo
        // se ela for uma recuperação nova): a janela fica aberta para o alerta. O fechar seguinte segue; a pendência
        // fica no arquivo para a próxima abertura
        if self.save_now(cx) && (!self.aviso_ao_fechar || self.pendencia_nao_vista()) {
            self.aviso_ao_fechar = true;
            if self.mostra_aviso_pendente(window, cx) {
                return false;
            }
        }
        let pending = self
            .tabs
            .itens()
            .iter()
            .filter(|t| {
                let tab = t.read(cx);
                tab.has_pending_edits(cx) || tab.has_managed_work()
            })
            .count();
        // rascunho não aplicado do editor de tabela também pede confirmação
        // uma aplicação de tabela em andamento também pede confirmação
        let (rascunho, aplicando) = self
            .editor_tabela
            .as_ref()
            .map(|e| (e.view.read(cx).sujo(), e.view.read(cx).aplicando()))
            .unwrap_or((false, false));
        if pending == 0 && !rascunho && !aplicando {
            self.encerrar_ia(cx);
            self.kill_running_queries(cx);
            return true;
        }
        if self.close_prompt {
            return false;
        }
        let mut frases = Vec::new();
        if pending > 0 {
            frases.push(format!("{pending} aba(s) têm edições na grade ou transações em andamento."));
        }
        if rascunho {
            frases.push("Há um rascunho não aplicado no editor de tabela.".to_string());
        }
        if aplicando {
            // o ALTER já foi enviado: fechar o app não o cancela, o servidor pode concluí-lo
            frases.push(
                "Uma alteração de tabela está em andamento; o servidor pode concluí-la mesmo com o app fechado."
                    .to_string(),
            );
        }
        if pending > 0 || rascunho {
            frases.push("As alterações pendentes serão descartadas ao fechar.".to_string());
        }
        let descricao = frases.join(" ");
        self.close_prompt = true;
        let this = cx.entity().downgrade();
        let on_close = this.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, on_close) = (this.clone(), on_close.clone());
            alert
                .title("Fechar o my-gui e descartar as alterações pendentes?")
                .description(descricao.clone())
                .ok_text("Descartar e fechar")
                .cancel_text("Voltar")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    // a sessão (abas e SQL) já foi gravada acima; só as edições da grade se perdem
                    _ = this.update(cx, |w, cx| {
                        w.close_prompt = false;
                        w.encerrar_ia(cx);
                        w.kill_running_queries(cx);
                    });
                    window.remove_window();
                    true
                })
                .on_close(move |_, _, cx| {
                    _ = on_close.update(cx, |w, _| w.close_prompt = false);
                })
        });
        false
    }

    /// Botão "⬆ Atualizar": se há edições pendentes em alguma aba, pergunta antes. Não descarta
    /// antecipadamente: em sucesso o app encerra (`cx.quit()`); em falha/rollback as edições seguem
    /// preservadas na janela aberta.
    pub fn request_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let crate::update::Phase::Available(pkg) = &self.updater.read(cx).phase else { return };
        if crate::update::uses_installer(pkg) {
            if crate::update::apt_managed() {
                let version = pkg.version.to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(mygui_update::APT_UPGRADE.into()));
                window.open_alert_dialog(cx, move |alert, _, _| {
                    alert.title(format!("Atualize para v{version} pelo apt")).description(format!(
                        "Esta cópia veio do repositório apt do my-gui. Rode no terminal (o comando já está copiado): {}. Depois, abra o my-gui de novo.",
                        mygui_update::APT_UPGRADE
                    ))
                });
                return;
            }
            cx.open_url(&pkg.release_page());
            return;
        }
        if self.tabs.itens().iter().any(|t| t.read(cx).has_managed_work()) {
            self.show_connection_error("Encerre as transações antes de atualizar.", cx);
            return;
        }
        let pending = self.tabs.itens().iter().filter(|t| t.read(cx).has_pending_edits(cx)).count();
        if pending == 0 {
            self.instalar_atualizacao(cx);
            return;
        }
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Atualizar e descartar as alterações pendentes?")
                .description(format!(
                    "{pending} aba(s) têm células alteradas, linhas marcadas para excluir ou linha nova que ainda não foram gravadas. Elas se perdem ao reiniciar."
                ))
                .ok_text("Descartar e atualizar")
                .cancel_text("Voltar")
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    _ = this.update(cx, |w, cx| w.instalar_atualizacao(cx));
                    true
                })
        });
    }

    fn cycle(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.ciclar(step);
        self.activate(self.tabs.ativa(), window, cx);
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.check_map(cx);
        self.check_comparacao(cx);
        let p = Palette::of(cx);
        let width = f32::from(window.viewport_size().width);
        let header = header::render(self, &p, width, window.is_fullscreen(), cx);
        let active = self.active_connection(cx);
        // os objetos do banco (#35) só são lidos com a lateral de tabelas aberta: a leitura é preguiçosa
        let modo = self.consultas.modo;
        if self.sidebar && modo == consultas::Modo::Tabelas {
            active.update(cx, |c, cx| c.ensure_objects(cx));
        }
        let schema = active.read(cx).schema.clone();
        let environment = crate::tab::protection::environment_color(active.read(cx).environment, &p);
        let objects = sidebar::ObjectsView {
            read: active.read(cx).objects(),
            collapsed: self.collapsed_groups.clone(),
            conn: active.clone(),
        };
        let escopo = consultas::escopo_da_lista(active.read(cx), self.consultas.todas);
        let sidebar = self.sidebar.then(|| match modo {
            consultas::Modo::Tabelas => sidebar::render(
                &self.filter.clone(),
                &schema,
                &self.open_tables.clone(),
                &objects,
                self.sidebar_width,
                &p,
                cx,
            ),
            consultas::Modo::Consultas => self.render_consultas(self.sidebar_width, &escopo, &p, cx),
        });
        let inset = window.client_inset().map_or(0.0, f32::from);
        let tab_bar = tab_bar::render(self.tabs.itens(), self.tabs.ativa(), &p, cx);
        div()
            .key_context("MainWindow")
            // a captura vem antes da aba: com o painel por cima, a aba coberta não executa mesmo com o foco.
            // `revelar_aba` fecha o painel e devolve `true`; sem painel, a ação segue para a aba
            .when(self.server_panel.is_some(), |d| {
                d.capture_action(cx.listener(|this, _: &crate::tab::RunStatement, window, cx| {
                    if this.revelar_aba(window, cx) {
                        cx.stop_propagation();
                    }
                }))
                .capture_action(cx.listener(|this, _: &crate::tab::ExplainStatement, window, cx| {
                    if this.revelar_aba(window, cx) {
                        cx.stop_propagation();
                    }
                }))
                .capture_action(cx.listener(|this, _: &crate::tab::RunScript, window, cx| {
                    if this.revelar_aba(window, cx) {
                        cx.stop_propagation();
                    }
                }))
                // o foco pode estar na tela do editor, coberta pelo painel (um Tab a partir dele): o Esc é do
                // painel, e a tela não o recebe. Só nesse caso: o Esc dentro do painel segue o caminho dele.
                .capture_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    if e.keystroke.key == "escape"
                        && this.foco_na_tela_do_editor(window, cx)
                        && this.revelar_aba(window, cx)
                    {
                        cx.stop_propagation();
                    }
                }))
            })
            .on_action(cx.listener(|this, _: &NewTab, window, cx| _ = this.new_tab("", window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| this.close_ativa(window, cx)))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| this.cycle(-1, window, cx)))
            .on_action(cx.listener(|this, _: &OpenHistory, window, cx| this.open_history(window, cx)))
            .on_action(cx.listener(|this, _: &ReopenTab, window, cx| this.reopen_tab(window, cx)))
            .on_action(cx.listener(|this, _: &GoTab1, window, cx| this.go_to_tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &GoTab2, window, cx| this.go_to_tab(2, window, cx)))
            .on_action(cx.listener(|this, _: &GoTab3, window, cx| this.go_to_tab(3, window, cx)))
            .on_action(cx.listener(|this, _: &GoTab4, window, cx| this.go_to_tab(4, window, cx)))
            .on_action(cx.listener(|this, _: &GoTab5, window, cx| this.go_to_tab(5, window, cx)))
            .on_action(cx.listener(|this, _: &GoTab6, window, cx| this.go_to_tab(6, window, cx)))
            .on_action(cx.listener(|this, _: &GoTab7, window, cx| this.go_to_tab(7, window, cx)))
            .on_action(cx.listener(|this, _: &GoTab8, window, cx| this.go_to_tab(8, window, cx)))
            .on_action(cx.listener(|this, _: &GoTab9, window, cx| this.go_to_tab(9, window, cx)))
            .on_action(cx.listener(|this, _: &OpenShortcuts, window, cx| this.open_shortcuts(window, cx)))
            .on_action(cx.listener(|this, _: &OpenGoTo, window, cx| this.open_goto(window, cx)))
            .on_action(cx.listener(|this, _: &OpenCommands, window, cx| this.open_command_palette(window, cx)))
            .on_action(cx.listener(|this, _: &OpenFuzzyHistory, window, cx| this.open_fuzzy_history(window, cx)))
            .on_action(cx.listener(|this, _: &SaveQuery, window, cx| this.salvar_aba(window, cx)))
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                if this.resizing_sidebar {
                    if e.pressed_button == Some(MouseButton::Left) {
                        this.drag_sidebar(f32::from(e.position.x) - inset, cx);
                    } else {
                        this.end_sidebar_drag(cx);
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_sidebar_drag(cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg)
            .when_some(environment, |d, color| d.border_1().border_color(color))
            .text_color(p.fg)
            .font_family(Palette::ui(cx))
            .text_size(px(14.))
            .child(header)
            .child(
                // o painel do servidor cobre a lateral e as abas (o overlay é absoluto sobre esta área);
                // só o cabeçalho segue à vista. Assim nada no fundo recebe clique enquanto ele está aberto.
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .children(sidebar)
                    .child(div().flex().flex_col().flex_1().min_w_0().child(tab_bar).child(
                        div().flex_1().min_h_0().child(if self.comparacao_aberta() {
                            self.render_comparacao(&p, cx)
                        } else {
                            match (&self.map, &self.editor_tabela) {
                                (Some(map), _) => map.view.clone().into_any_element(),
                                (None, Some(editor)) if self.editor_na_aba_ativa() => {
                                    editor.view.clone().into_any_element()
                                }
                                _ => self.active_tab().clone().into_any_element(),
                            }
                        }),
                    ))
                    .when_some(self.server_panel.clone(), |d, panel| d.child(panel)),
            )
    }
}

#[cfg(test)]
impl MainWindow {
    fn for_test(
        home: Home,
        saved: Vec<SavedConnection>,
        connection_new_tab: bool,
        initial_sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx));
        let db_filter = cx.new(|cx| InputState::new(window, cx));
        let updater = cx.new(|_| Updater::idle());
        cx.set_global(crate::editor::Preferences::default());
        cx.set_global(AiRuntime::default());
        cx.set_global(SidebarOpen(false));
        cx.set_global(SidebarWidth(SIDEBAR_DEFAULT));
        let mut this = MainWindow {
            home,
            saved,
            connection_new_tab,
            last_db: BTreeMap::new(),
            hist: Vec::new(),
            targets: HashMap::new(),
            session_passwords: HashMap::new(),
            moving_to_vault: false,
            prompting: HashSet::new(),
            prompting_frase: HashSet::new(),
            prompting_troca: HashSet::new(),
            troca_em_voo: HashSet::new(),
            frases_a_guardar: HashMap::new(),
            senhas_a_guardar: HashMap::new(),
            senhas_tocadas: Default::default(),
            read_only: HashSet::new(),
            environments: HashMap::new(),
            handle: window.window_handle(),
            db_filter,
            tabs: Abas::new(),
            closed: Fechadas::default(),
            filter,
            sidebar: false,
            sidebar_width: SIDEBAR_DEFAULT,
            resizing_sidebar: false,
            open_tables: HashSet::new(),
            sidebar_target: None,
            tab_subs: HashMap::new(),
            updater,
            contributors: None,
            state_path: None,
            definition_history: None,
            #[cfg(test)]
            definition_for_test: None,
            close_prompt: false,
            aviso_aberto: false,
            aviso_ao_fechar: false,
            ajustes: None,
            aviso_visto: None,
            _save: Task::ready(()),
            _er_map: Task::ready(()),
            map: None,
            editor_tabela: None,
            schemas: None,
            leituras_soltas: Default::default(),
            definitions: HashMap::new(),
            collapsed_groups: HashSet::new(),
            consultas: consultas::Painel::novo(None, window, cx),
            _subs: Vec::new(),
            server_panel: None,
        };
        this.new_tab(initial_sql, window, cx);
        this
    }
}

/// A conexão de uma aba com o banco escolhido (`USE`, ou o destino da aba). Vazio mantém o da base.
pub(crate) fn com_banco(base: ConnInfo, db: Option<String>) -> ConnInfo {
    match db.filter(|d| !d.is_empty()) {
        Some(d) => ConnInfo { db: Some(d), ..base },
        None => base,
    }
}

/// O relançamento sem o alias pedido (#293). O alias sai só quando a sessão vai ser gravada (há `state.json`): a
/// janela reaberta volta à aba em que estava. Sem o arquivo não há sessão, e o alias fica para abrir a conexão pedida.
fn relancamento_sem_alias(
    mut relaunch: mygui_update::Relaunch,
    alias: Option<&str>,
    pedido: bool,
    com_state: bool,
) -> mygui_update::Relaunch {
    if let Some(alias) = alias.filter(|_| pedido && com_state) {
        relaunch.args.retain(|a| a.as_os_str() != alias);
    }
    relaunch
}

/// Por que uma aba com SQL não abre numa conexão: não salva, ou de Produção (#41). `None` = pode abrir.
fn sql_tab_refusal(saved: bool, production: bool) -> Option<&'static str> {
    if !saved {
        Some("a conexão não está salva no ~/.myclirc")
    } else if production {
        Some("a conexão é de Produção: o SQL não abre nela pelo MCP")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{Bounds, TestAppContext, WindowBounds, WindowOptions, point, size};

    use crate::connection::Status;

    #[test]
    fn sql_tab_recusa_conexao_nao_salva_e_de_producao() {
        assert!(sql_tab_refusal(false, false).is_some());
        assert!(sql_tab_refusal(false, true).is_some());
        assert!(sql_tab_refusal(true, true).is_some());
        assert_eq!(sql_tab_refusal(true, false), None);
    }

    #[gpui_kit::test]
    fn open_sql_tab_abre_aba_nova_com_o_sql_sem_executar_e_preserva_as_existentes(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let info_b = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_b").unwrap();
                let saved = vec![
                    SavedConnection { alias: "a".into(), info: info_a.clone() },
                    SavedConnection { alias: "b".into(), info: info_b },
                ];
                let home = Home { alias: Some("a".into()), info: info_a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                assert_eq!(win.tabs.itens().len(), 1);
                let sql = "DELETE FROM pedidos WHERE id = 1;\n-- 'ação' \"aspas\"";
                win.open_sql_tab("b", Some("db_b"), sql, window, cx).unwrap();
                assert_eq!(win.tabs.itens().len(), 2);
                assert_eq!(win.tabs.ativa(), 1);
                // a aba que já existia fica como estava
                let antiga = win.tabs.itens()[0].read(cx);
                assert_eq!(antiga.editor.read(cx).value(), "SELECT 1");
                assert_eq!(antiga.connection().read(cx).alias.as_deref(), Some("a"));
                assert!(!antiga.is_running());
                // a nova leva o SQL no editor, no destino pedido, e não dispara execução
                let nova = win.tabs.itens()[1].read(cx);
                assert_eq!(nova.editor.read(cx).value(), sql);
                assert_eq!(nova.connection().read(cx).alias.as_deref(), Some("b"));
                assert_eq!(nova.connection().read(cx).info.db.as_deref(), Some("db_b"));
                assert!(!nova.is_running(), "open_sql_tab não pode executar o SQL");
                // Produção com o dado de ambiente da janela continua recusada
                win.environments.insert("b".into(), state_file::Environment::Production);
                let r = win.open_sql_tab("b", None, "SELECT 2", window, cx);
                assert!(r.unwrap_err().contains("Produção"));
                assert_eq!(win.tabs.itens().len(), 2);
            });
        })
        .unwrap();
    }

    /// Um `state.json` com a marca de Produção e o principal corrompido: o `.bak` (a gravação anterior) tem a marca.
    fn state_com_producao_e_principal_corrompido(state: &std::path::Path) {
        state_file::set_protection(state, None, "local", false, state_file::Environment::Production).unwrap();
        state_file::set_pref_flag(state, settings::CONNECTION_NEW_TAB, true).unwrap();
        std::fs::write(state, "{ truncado").unwrap();
    }

    /// Abre a janela de teste com a conexão `local` (sem servidor), como as telas de estado usam.
    pub(super) fn janela_de_estado(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let janela = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                // com senha sintética: sem ela, a conexão pede senha e abre um diálogo que não é deste teste
                let info = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:1/demo").unwrap();
                let saved = vec![SavedConnection { alias: "local".into(), info: info.clone() }];
                let home = Home { alias: Some("local".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });
        // a abertura já agendou gravações (a aba criada marca a sessão): o teste as drena antes de montar o seu
        // cenário, senão a gravação pendente reabre o alerta no primeiro `advance_clock` do teste
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        janela
    }

    /// Há um diálogo aberto na janela de teste? (Pinta antes: o diálogo que foi fechado só sai no frame seguinte.)
    pub(super) fn alerta_aberto(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle) -> bool {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.has_active_dialog(cx)
        })
        .unwrap()
    }

    /// Fecha o diálogo da janela de teste, como o botão de fechar faria: a saída do diálogo tem animação, então o
    /// relógio do teste anda antes de conferir.
    pub(super) fn fecha_alerta(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle) {
        cx.update_window(handle, |_, window, cx| window.close_dialog(cx)).unwrap();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }

    /// Põe a conexão ativa da janela de teste em "pede frase" (#29), como o `ssh` sem a frase deixaria. Com
    /// `recusada`, o pedido vai direto ao diálogo: não lê o cofre do sistema, que o teste não toca.
    fn pede_frase(cx: &mut TestAppContext, view: &Entity<MainWindow>, recusada: bool) -> Entity<Connection> {
        let conn = cx.update(|cx| view.read(cx).active_connection(cx));
        cx.update(|cx| {
            conn.update(cx, |c, cx| {
                c.status = Status::NeedsPassphrase {
                    destino: "bastion-teste".into(),
                    recusada,
                    detalhe: "Permission denied (publickey).".into(),
                };
                cx.notify();
            })
        });
        conn
    }

    /// A frase do túnel recusada abre o pedido de frase e não mexe nas senhas do banco (#29).
    #[gpui_kit::test]
    fn frase_recusada_abre_o_pedido_sem_mexer_na_senha_do_banco(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let senhas_antes = cx.update(|cx| view.read(cx).session_passwords.len());
        pede_frase(cx, &view, true);
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "a frase recusada devia abrir o pedido");
        let senhas_depois = cx.update(|cx| view.read(cx).session_passwords.len());
        assert_eq!(senhas_depois, senhas_antes, "a frase do túnel mexeu na senha do banco");
        fecha_alerta(cx, handle);
    }

    /// Cancelar o pedido não o reabre a cada notificação da conexão; o botão do estado pede de novo (#29).
    #[gpui_kit::test]
    fn cancelar_o_pedido_da_frase_nao_o_reabre_a_cada_notificacao(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let conn = pede_frase(cx, &view, true);
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle));
        fecha_alerta(cx, handle);
        // a janela notifica a conexão a cada atualização: o pedido cancelado não volta por isso
        cx.update(|cx| conn.update(cx, |_, cx| cx.notify()));
        cx.run_until_parked();
        assert!(!alerta_aberto(cx, handle), "o pedido cancelado voltou sozinho");
        // o botão do estado (ask_passphrase com force) pede de novo
        cx.update(|cx| view.update(cx, |w, cx| w.ask_passphrase(conn.clone(), true, cx)));
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o botão do estado devia pedir a frase de novo");
        fecha_alerta(cx, handle);
    }

    /// Senha expirada (#288) abre o diálogo de troca, não o pedido de senha: a chave da troca fica registrada
    /// para não abrir dois, e o pedido de senha segue fechado.
    #[gpui_kit::test]
    fn senha_expirada_abre_a_troca_e_nao_o_pedido_de_senha(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let conn = cx.update(|cx| view.read(cx).active_connection(cx));
        cx.update(|cx| {
            conn.update(cx, |c, cx| {
                c.status = Status::SenhaExpirada("A senha do usuário expirou.".into());
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "a senha expirada devia abrir a troca");
        assert!(cx.update(|cx| view.read(cx).prompting_troca.contains("local")), "a troca devia ficar registrada");
        assert!(!cx.update(|cx| view.read(cx).prompting.contains("local")), "a senha expirada não é o pedido de senha");
        fecha_alerta(cx, handle);
        // fechada, a troca não volta sozinha a cada notificação da conexão
        cx.update(|cx| conn.update(cx, |_, cx| cx.notify()));
        cx.run_until_parked();
        assert!(!alerta_aberto(cx, handle), "a troca fechada voltou sozinha");
    }

    /// Recusa de senha (1045) não é a troca: o pedido de senha abre e a troca fica fechada (#288).
    #[gpui_kit::test]
    fn recusa_de_senha_pede_a_senha_e_nao_abre_a_troca(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let conn = cx.update(|cx| view.read(cx).active_connection(cx));
        cx.update(|cx| {
            conn.update(cx, |c, cx| {
                c.status = Status::Denied("Access denied".into());
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "a recusa devia pedir a senha");
        assert!(cx.update(|cx| view.read(cx).prompting.contains("local")), "a recusa devia abrir o pedido de senha");
        assert!(!cx.update(|cx| view.read(cx).prompting_troca.contains("local")), "a recusa não é a troca de senha");
        fecha_alerta(cx, handle);
    }

    /// A gravação pendente da frase sai pela recusa só da conexão que a esperava (#29): outra conexão do
    /// mesmo destino, fora da espera, não a tira. (A gravação no cofre, pela conexão que abre, não roda aqui.)
    #[gpui_kit::test]
    fn recusa_tira_a_gravacao_pendente_so_da_conexao_que_esperava(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        pede_frase(cx, &view, true);
        cx.run_until_parked();
        fecha_alerta(cx, handle);
        // duas conexões do mesmo destino SSH: uma esperava a frase; a outra não
        let url = "mysql://test:segredo-de-teste@127.0.0.1:1/demo?ssh_host=bastion-teste";
        let info = || ConnInfo::from_url(url).unwrap();
        let espera = cx.update(|cx| cx.new(|cx| Connection::new(info(), None, cx)));
        let fora = cx.update(|cx| cx.new(|cx| Connection::new(info(), None, cx)));
        cx.update(|cx| {
            view.update(cx, |w, _| {
                w.frases_a_guardar.insert("bastion-teste".into(), ("frase-sintetica".into(), vec![espera.entity_id()]));
            })
        });
        // a conexão que não estava na espera é recusada: a pendência fica
        cx.update(|cx| {
            fora.update(cx, |c, _| {
                c.status = Status::NeedsPassphrase {
                    destino: "bastion-teste".into(),
                    recusada: true,
                    detalhe: "incorrect passphrase supplied".into(),
                };
            })
        });
        cx.update(|cx| view.update(cx, |w, cx| w.frase_em_uso(&fora, cx)));
        assert!(cx.update(|cx| view.read(cx).frases_a_guardar.contains_key("bastion-teste")));
        // a conexão que estava na espera é recusada: a pendência sai
        cx.update(|cx| {
            espera.update(cx, |c, _| {
                c.status = Status::NeedsPassphrase {
                    destino: "bastion-teste".into(),
                    recusada: true,
                    detalhe: "incorrect passphrase supplied".into(),
                };
            })
        });
        cx.update(|cx| view.update(cx, |w, cx| w.frase_em_uso(&espera, cx)));
        assert!(!cx.update(|cx| view.read(cx).frases_a_guardar.contains_key("bastion-teste")));
    }

    /// A senha pendente de "Guardar" (#22) só vai ao cofre quando a conexão abre com ela. Recusada (1045),
    /// uma conexão sai da pendência sem gravar nada; outra senha ou outro servidor não a tira; o formulário
    /// (`remember_password`) e o apagar/renomear (`forget_password`) também a tiram. Sem `Connected` com a
    /// senha pendente aqui: a gravação no cofre do sistema não roda nos testes.
    #[gpui_kit::test]
    fn pendencia_de_guardar_so_sai_pela_recusa_ou_pelo_formulario(cx: &mut TestAppContext) {
        use mygui_db::TlsState;
        let (_handle, view) = janela_de_estado(cx);
        let info = |url: &str| ConnInfo::from_url(url).unwrap();
        let com_senha = info("mysql://root:senha-sintetica@127.0.0.1:1/demo");
        let quem = password::identity(&com_senha);
        let conn = cx.update(|cx| {
            cx.new(|cx| Connection::new(info("mysql://root@127.0.0.1:1/demo"), Some("alvo-teste".into()), cx))
        });
        let pendente = |w: &mut MainWindow| {
            w.senhas_a_guardar.insert("alvo-teste".into(), (quem.clone(), "senha-sintetica".into()));
        };
        let tem = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).senhas_a_guardar.contains_key("alvo-teste"));
        // conectou com outra senha: a pendência segue
        cx.update(|cx| view.update(cx, |w, _| pendente(w)));
        cx.update(|cx| {
            conn.update(cx, |c, cx| {
                c.status = Status::Connected { version: "teste".into(), tls: TlsState::Plain };
                cx.notify();
            })
        });
        cx.update(|cx| view.update(cx, |w, cx| w.senha_em_uso(&conn, cx)));
        assert!(tem(cx), "a conexão abriu com outra senha: a pendência não devia sair");
        // recusada de novo (1045): a pendência sai, sem gravar
        cx.update(|cx| {
            conn.update(cx, |c, cx| {
                c.status = Status::Denied("Access denied".into());
                cx.notify();
            })
        });
        cx.update(|cx| view.update(cx, |w, cx| w.senha_em_uso(&conn, cx)));
        assert!(!tem(cx), "a senha recusada continuou pendente");
        // o formulário grava a senha: a pendência antiga não pode sobrescrevê-la depois
        cx.update(|cx| view.update(cx, |w, _| pendente(w)));
        cx.update(|cx| view.update(cx, |w, _| w.remember_password("alvo-teste", &com_senha)));
        assert!(!tem(cx), "o formulário deixou a pendência para trás");
        // apagar ou renomear a conexão também tira a pendência
        cx.update(|cx| view.update(cx, |w, _| pendente(w)));
        cx.update(|cx| view.update(cx, |w, _| w.forget_password("alvo-teste")));
        assert!(!tem(cx), "a conexão apagada manteve a pendência");
    }

    /// A senha pendente de "Guardar" (#22), com a conexão aberta com ela, pede a gravação ao cofre uma vez só:
    /// as passadas seguintes, já sem pendência, não gravam de novo. O gravador do teste só anota a chamada.
    #[gpui_kit::test]
    fn senha_guardada_pede_a_gravacao_ao_cofre_uma_vez(cx: &mut TestAppContext) {
        use mygui_db::TlsState;
        let (_handle, view) = janela_de_estado(cx);
        let sem = ConnInfo::from_url("mysql://root@127.0.0.1:1/demo").unwrap();
        let com = ConnInfo::from_url("mysql://root:senha-sintetica@127.0.0.1:1/demo").unwrap();
        // a conexão salva não traz senha: é dela que o cofre passa a ser a fonte
        cx.update(|cx| {
            view.update(cx, |w, _| {
                w.saved = vec![SavedConnection { alias: "alvo-teste".into(), info: sem.clone() }];
                w.senhas_a_guardar.insert("alvo-teste".into(), (password::identity(&com), "senha-sintetica".into()));
            })
        });
        let conn = cx.update(|cx| cx.new(|cx| Connection::new(com.clone(), Some("alvo-teste".into()), cx)));
        cx.update(|cx| {
            conn.update(cx, |c, cx| {
                c.status = Status::Connected { version: "teste".into(), tls: TlsState::Plain };
                cx.notify();
            })
        });
        let mut gravacoes: Vec<(String, String)> = Vec::new();
        for _ in 0..2 {
            cx.update(|cx| {
                view.update(cx, |w, cx| {
                    w.senha_em_uso_com(&conn, cx, |_, alias, info, _| {
                        gravacoes.push((alias.to_string(), info.password.clone().unwrap_or_default()));
                    })
                })
            });
        }
        assert_eq!(gravacoes, [("alvo-teste".to_string(), "senha-sintetica".to_string())]);
        assert!(!cx.update(|cx| view.read(cx).senhas_a_guardar.contains_key("alvo-teste")));
    }

    /// A janela de teste abre sem nenhum diálogo: qualquer alerta que um teste confere é deste teste, e não de
    /// uma senha pedida pela fixture.
    #[gpui_kit::test]
    fn janela_de_teste_abre_sem_nenhum_dialogo(cx: &mut TestAppContext) {
        let (handle, _view) = janela_de_estado(cx);
        cx.run_until_parked();
        assert!(!alerta_aberto(cx, handle), "a janela de teste não traz diálogo");
    }

    /// `USE outro` que deu certo na aba (`TabEvent::UseDb`): a aba passa a apontar para a conexão com `outro`, e a
    /// aba fica sozinha nisso. A metade do runner (a próxima execução usa esse banco) está em `tab::assist`.
    #[gpui_kit::test]
    fn use_da_aba_troca_o_banco_do_destino_so_nela(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, cx| {
                let aba = win.active_tab().clone();
                aba.update(cx, |_, cx| cx.emit(TabEvent::UseDb { db: "outro".into() }));
            })
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, cx| {
                let aba = win.active_tab().read(cx);
                assert_eq!(aba.connection().read(cx).info.db.as_deref(), Some("outro"));
            })
        })
        .unwrap();
    }

    /// Último banco por conexão (`dbs` do `state.json`, #46): o banco escolhido numa conexão volta quando a janela
    /// reabre, e escolher essa conexão de novo usa esse banco; a outra fica no banco da própria URL. A aba ativa é a
    /// de `outra`, para que escolher `local` não caia no banco que a aba já tinha.
    #[gpui_kit::test]
    fn ultimo_banco_de_cada_conexao_volta_ao_reabrir_a_janela(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::ultimo_banco_de_cada_conexao_volta_ao_reabrir_a_janela",
        ) else {
            return;
        };
        let state = casa.join(".config").join("my-gui").join("state.json");
        grava_sessao(&state, &[("local", "SELECT 1"), ("outra", "SELECT 2")], 0);
        let home = || Home { alias: Some("local".into()), info: conexao_de_teste("local").info };
        let saved = || vec![conexao_de_teste("local"), conexao_de_teste("outra")];

        let (handle, view) = abre_janela(cx, home(), saved(), false);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.choose_db("vendas", window, cx);
                w.activate(1, window, cx);
            })
        })
        .unwrap();
        // a gravação agendada pelas escolhas: é o arquivo que a próxima abertura lê
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        let gravada = state_file::load_session(&state);
        assert_eq!(gravada.dbs.get("local").map(String::as_str), Some("vendas"));
        assert!(!gravada.dbs.contains_key("outra"), "o banco de `local` não entra em `outra`");
        assert_eq!(gravada.act, 1);

        cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        drop(view);
        cx.run_until_parked();

        let (handle, view) = abre_janela(cx, home(), saved(), false);
        cx.run_until_parked();
        let (abas, ativa) = estado_das_abas(cx, &view);
        assert_eq!(abas, [par("local", "SELECT 1"), par("outra", "SELECT 2")]);
        assert_eq!(ativa, 1, "a aba ativa da sessão volta");
        assert_eq!(bancos_das_abas(cx, &view), [Some("vendas".to_string()), Some("outra".to_string())]);

        // escolher `local` de novo, na aba de `outra`, põe o banco que ficou escolhido nela
        cx.update_window(handle, |_, window, cx| view.update(cx, |w, cx| w.choose_alias("local", window, cx))).unwrap();
        assert_eq!(bancos_das_abas(cx, &view)[1], Some("vendas".to_string()));
        // e `outra`, que nunca teve banco escolhido, volta ao da própria URL
        cx.update_window(handle, |_, window, cx| view.update(cx, |w, cx| w.choose_alias("outra", window, cx))).unwrap();
        assert_eq!(bancos_das_abas(cx, &view), [Some("vendas".to_string()), Some("outra".to_string())]);
    }

    /// Banco de destino de cada aba, na ordem (`None` quando a conexão não tem banco).
    fn bancos_das_abas(cx: &mut TestAppContext, view: &Entity<MainWindow>) -> Vec<Option<String>> {
        cx.read(|cx| view.read(cx).tabs().iter().map(|t| t.read(cx).connection().read(cx).info.db.clone()).collect())
    }

    /// Pedido de `my -g ALIAS` com a janela aberta: a conexão salva depois de a janela abrir vale, porque
    /// `open_alias_tab` relê o `~/.myclirc` antes de recusar (#46). O `HOME` é a casa temporária do teste.
    #[gpui_kit::test]
    fn open_alias_tab_rele_o_myclirc_antes_de_recusar(cx: &mut TestAppContext) {
        let Some(casa) =
            crate::tab::teste_casa::em_casa_temporaria("window::tests::open_alias_tab_rele_o_myclirc_antes_de_recusar")
        else {
            return;
        };
        let (handle, view) = abre_janela_inicial(cx);
        // a conexão é salva no ~/.myclirc depois de a janela abrir, como faz o formulário
        std::fs::write(casa.join(".myclirc"), "[alias_dsn]\nnovo = mysql://test:segredo-de-teste@127.0.0.1:1/demo\n")
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                assert!(!win.open_alias_tab("inexistente", window, cx), "alias que não existe não abre aba");
                assert_eq!(win.tabs.itens().len(), 1);
                assert!(win.open_alias_tab("novo", window, cx), "a conexão salva depois de abrir também abre");
                assert_eq!(win.tabs.itens().len(), 2);
                let aba = win.tabs.itens()[1].read(cx);
                assert_eq!(aba.connection().read(cx).alias.as_deref(), Some("novo"));
            });
        })
        .unwrap();
    }

    /// Abre de verdade (`MainWindow::new`) a janela com a conexão `local`, como o app abre. O `HOME` é o que o teste
    /// preparou (`em_casa_temporaria`).
    fn abre_janela_inicial(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        let local = conexao_de_teste("local");
        let home = Home { alias: Some("local".into()), info: local.info.clone() };
        abre_janela(cx, home, vec![local], false)
    }

    /// Conexão salva de teste, com senha sintética: sem ela, a conexão pede senha e abre um diálogo que não é deste teste.
    fn conexao_de_teste(alias: &str) -> SavedConnection {
        let url = format!("mysql://test:segredo-de-teste@127.0.0.1:1/{alias}");
        SavedConnection { alias: alias.into(), info: ConnInfo::from_url(&url).unwrap() }
    }

    /// Abre de verdade (`MainWindow::new`) a janela com `home` e as conexões `saved`. `alias_pedido` é o que o `main`
    /// manda: o alias de `home` veio da linha de comando (`my-gui <conexão>`).
    fn abre_janela(
        cx: &mut TestAppContext,
        home: Home,
        saved: Vec<SavedConnection>,
        alias_pedido: bool,
    ) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, move |window, cx| {
                let relaunch = mygui_update::Relaunch { args: Vec::new(), dsn: None };
                cx.new(|cx| MainWindow::new(home, saved, relaunch, alias_pedido, window, cx))
            })
            .unwrap()
        });
        // a checagem de atualização que a abertura agenda não roda no teste (sem rede): o `Updater` vira o parado
        cx.update(|cx| view.update(cx, |w, cx| w.updater = cx.new(|_| Updater::idle())));
        (handle, view)
    }

    /// Grava no `state.json` da casa de teste uma sessão com as abas `(alias, sql)`, e `act` como a aba ativa.
    fn grava_sessao(state: &std::path::Path, abas: &[(&str, &str)], act: usize) {
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        let tabs = abas
            .iter()
            .map(|(alias, sql)| TabState {
                title: String::new(),
                sql: sql.to_string(),
                pinned: false,
                alias: alias.to_string(),
                db: String::new(),
                limit: 200,
                chart: None,
            })
            .collect();
        let session = Session { alias: abas[act].0.into(), act, tabs, ..Default::default() };
        state_file::save_session(state, &session).unwrap();
    }

    /// Alias (vazio sem alias) e SQL de cada aba, na ordem, e a posição da aba ativa. Confere que nenhuma aba executa.
    fn estado_das_abas(cx: &mut TestAppContext, view: &Entity<MainWindow>) -> (Vec<(String, String)>, usize) {
        cx.read(|cx| {
            let w = view.read(cx);
            let abas = w
                .tabs()
                .iter()
                .map(|t| {
                    let t = t.read(cx);
                    assert!(!t.is_running(), "nenhuma aba pode executar sozinha");
                    let alias = t.connection().read(cx).alias.clone().unwrap_or_default();
                    (alias, t.editor.read(cx).value().to_string())
                })
                .collect();
            (abas, w.tabs.ativa())
        })
    }

    fn par(alias: &str, sql: &str) -> (String, String) {
        (alias.to_string(), sql.to_string())
    }

    /// `my-gui outra` com a sessão de `local`: a janela abre numa aba de `outra` (nova, porque não havia uma vazia),
    /// e as abas de `local` ficam como estavam (#293).
    #[gpui_kit::test]
    fn alias_pedido_abre_na_conexao_pedida_sem_perder_as_abas(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::alias_pedido_abre_na_conexao_pedida_sem_perder_as_abas",
        ) else {
            return;
        };
        // a aba ativa é a primeira: a última, que o laço de restauração deixaria ativa, não pode ser a esperada
        grava_sessao(
            &casa.join(".config").join("my-gui").join("state.json"),
            &[("local", "SELECT 1"), ("local", "SELECT 2")],
            0,
        );
        let home = Home { alias: Some("outra".into()), info: conexao_de_teste("outra").info };
        let (_handle, view) = abre_janela(cx, home, vec![conexao_de_teste("local"), conexao_de_teste("outra")], true);
        cx.run_until_parked();
        let (abas, ativa) = estado_das_abas(cx, &view);
        assert_eq!(abas, [par("local", "SELECT 1"), par("local", "SELECT 2"), par("outra", "")]);
        assert_eq!(ativa, 2, "a aba ativa é a da conexão pedida");
    }

    /// `my-gui outra` com uma aba vazia de `outra` já restaurada: ela é a ativa, e nenhuma aba nova é criada (#293).
    /// A vazia não é a última, para o laço de restauração não a deixar ativa por acaso.
    #[gpui_kit::test]
    fn alias_pedido_ativa_a_aba_vazia_da_conexao_pedida(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::alias_pedido_ativa_a_aba_vazia_da_conexao_pedida",
        ) else {
            return;
        };
        grava_sessao(
            &casa.join(".config").join("my-gui").join("state.json"),
            &[("outra", ""), ("local", "SELECT 1")],
            1,
        );
        let home = Home { alias: Some("outra".into()), info: conexao_de_teste("outra").info };
        let (_handle, view) = abre_janela(cx, home, vec![conexao_de_teste("local"), conexao_de_teste("outra")], true);
        cx.run_until_parked();
        let (abas, ativa) = estado_das_abas(cx, &view);
        assert_eq!(abas, [par("outra", ""), par("local", "SELECT 1")]);
        assert_eq!(ativa, 0, "a aba vazia da conexão pedida ficou ativa");
    }

    /// Sem argumento (o alias é só a primeira conexão salva), a aba ativa é a que a sessão diz, como antes (#293).
    /// A ativa não é a última: o laço de restauração deixa a última ativa, e o teste só passa se a sessão mandar.
    #[gpui_kit::test]
    fn sem_alias_pedido_a_sessao_manda_na_aba_ativa(cx: &mut TestAppContext) {
        let Some(casa) =
            crate::tab::teste_casa::em_casa_temporaria("window::tests::sem_alias_pedido_a_sessao_manda_na_aba_ativa")
        else {
            return;
        };
        grava_sessao(
            &casa.join(".config").join("my-gui").join("state.json"),
            &[("outra", "SELECT 2"), ("local", "SELECT 1")],
            0,
        );
        let home = Home { alias: Some("local".into()), info: conexao_de_teste("local").info };
        let (_handle, view) = abre_janela(cx, home, vec![conexao_de_teste("local"), conexao_de_teste("outra")], false);
        cx.run_until_parked();
        let (abas, ativa) = estado_das_abas(cx, &view);
        assert_eq!(abas, [par("outra", "SELECT 2"), par("local", "SELECT 1")]);
        assert_eq!(ativa, 0, "sem pedido, a aba ativa é a da sessão");
    }

    /// `my-gui outra` sem nenhuma aba salva (primeira abertura): a única aba já é da conexão pedida (#293).
    #[gpui_kit::test]
    fn alias_pedido_na_primeira_abertura_abre_a_conexao_pedida(cx: &mut TestAppContext) {
        let Some(_casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::alias_pedido_na_primeira_abertura_abre_a_conexao_pedida",
        ) else {
            return;
        };
        let home = Home { alias: Some("outra".into()), info: conexao_de_teste("outra").info };
        let (_handle, view) = abre_janela(cx, home, vec![conexao_de_teste("local"), conexao_de_teste("outra")], true);
        cx.run_until_parked();
        let (abas, ativa) = estado_das_abas(cx, &view);
        assert_eq!(abas, [par("outra", "")]);
        assert_eq!(ativa, 0);
    }

    /// Com URL pedida de propósito (`MYGUI_DSN`, sem alias), a aba ativa é da URL. As abas restauradas caem no destino
    /// da janela (`resolve_alias` devolve `None` sem alias), então o caso não precisa da regra do alias pedido (#293).
    #[gpui_kit::test]
    fn dsn_pedida_abre_na_propria_url(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria("window::tests::dsn_pedida_abre_na_propria_url")
        else {
            return;
        };
        grava_sessao(
            &casa.join(".config").join("my-gui").join("state.json"),
            &[("local", "SELECT 1"), ("local", "SELECT 2")],
            0,
        );
        let info = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:1/dsn_db").unwrap();
        let home = Home { alias: None, info };
        let (_handle, view) = abre_janela(cx, home, vec![conexao_de_teste("local")], false);
        cx.run_until_parked();
        cx.read(|cx| {
            let w = view.read(cx);
            let conn = w.active_connection(cx);
            assert_eq!(conn.read(cx).alias, None, "a aba ativa é da URL, sem alias");
            assert_eq!(conn.read(cx).info.db.as_deref(), Some("dsn_db"));
        });
    }

    /// O relançamento de `my-gui outra` (o `raw` não traz o argv[0]), com o `--new-instance` que o `main` acrescenta.
    fn relancamento_de_teste() -> mygui_update::Relaunch {
        mygui_update::Relaunch { args: ["outra", "--new-instance"].map(std::ffi::OsString::from).to_vec(), dsn: None }
    }

    #[test]
    fn relancamento_com_state_tira_o_alias_pedido() {
        let sem = relancamento_sem_alias(relancamento_de_teste(), Some("outra"), true, true);
        assert_eq!(sem.args, ["--new-instance"].map(std::ffi::OsString::from));
    }

    #[test]
    fn relancamento_sem_state_mantem_o_alias_pedido() {
        let com = relancamento_sem_alias(relancamento_de_teste(), Some("outra"), true, false);
        assert_eq!(com.args, ["outra", "--new-instance"].map(std::ffi::OsString::from));
    }

    #[test]
    fn relancamento_sem_pedido_mantem_os_argumentos() {
        let com = relancamento_sem_alias(relancamento_de_teste(), Some("outra"), false, true);
        assert_eq!(com.args, ["outra", "--new-instance"].map(std::ffi::OsString::from));
    }

    /// Abrir de verdade (`MainWindow::new`) com o `state.json` ilegível: a recuperação pelo `.bak` acontece antes
    /// de ler, a marca de Produção volta, o arquivo ilegível fica ao lado e o alerta abre na janela.
    #[gpui_kit::test]
    fn abrir_com_state_ilegivel_recupera_pelo_bak_e_abre_o_alerta(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::abrir_com_state_ilegivel_recupera_pelo_bak_e_abre_o_alerta",
        ) else {
            return;
        };
        // o `new` lê o caminho do `HOME` do teste: o `state.json` fica onde ele espera
        let state = casa.join(".config").join("my-gui").join("state.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        state_com_producao_e_principal_corrompido(&state);
        let (handle, view) = abre_janela_inicial(cx);
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| assert!(window.has_active_dialog(cx), "o alerta abre")).unwrap();
        cx.read(|cx| {
            assert_eq!(
                view.read(cx).environments.get("local"),
                Some(&state_file::Environment::Production),
                "a marca de Produção veio do .bak"
            );
        });
        assert!(state.with_extension("json.ilegivel").exists(), "o ilegível foi guardado ao lado");
        assert!(state_file::load_estrito(&state).is_ok(), "o recuperado vale como atual");
        assert!(state_file::aviso_pendente(&state).is_some(), "a pendência fica no arquivo");
    }

    /// Fechar com a pendência de recuperação: a janela não fecha e mostra o alerta. Dispensado sem OK, o fechar
    /// seguinte fecha, e a pendência continua no arquivo.
    #[gpui_kit::test]
    fn fechar_com_state_recuperado_mostra_o_alerta_antes_de_fechar(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::fechar_com_state_recuperado_mostra_o_alerta_antes_de_fechar",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        state_file::set_protection(&state, None, "local", false, state_file::Environment::Production).unwrap();
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        // a gravação seguinte põe a marca no `.bak`; depois o principal some do disco, corrompido
        state_file::set_pref_flag(&state, settings::CONNECTION_NEW_TAB, true).unwrap();
        std::fs::write(&state, "{ truncado").unwrap();

        let fechar = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| view.update(cx, |w, cx| w.should_close(window, cx))).unwrap()
        };
        assert!(!fechar(cx), "com a pendência, a janela não fecha");
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| assert!(window.has_active_dialog(cx), "o alerta abre")).unwrap();
        assert!(state_file::aviso_pendente(&state).is_some(), "a pendência fica no arquivo até o OK");
        // dispensado sem OK: o alerta sai, e o fechar seguinte fecha com a pendência no arquivo
        fecha_alerta(cx, handle);
        assert!(!alerta_aberto(cx, handle), "o alerta saiu");
        assert!(fechar(cx), "o fechar seguinte fecha");
        assert!(state_file::aviso_pendente(&state).is_some(), "sem o OK, a pendência continua");
        assert_eq!(
            state_file::environments(&state_file::load(&state)).get("local"),
            Some(&state_file::Environment::Production)
        );
    }

    /// A pendência que a gravação deixa abre o alerta pelo handle da própria janela, e só um por vez.
    #[gpui_kit::test]
    fn pendencia_da_gravacao_abre_o_alerta_pelo_handle_da_janela(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::pendencia_da_gravacao_abre_o_alerta_pelo_handle_da_janela",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        state_com_producao_e_principal_corrompido(&state);
        state_file::recupera(&state).unwrap();
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        // fora de `update_window`, como a gravação agendada: a janela não está emprestada
        cx.update(|cx| view.update(cx, |w, cx| w.mostra_aviso_pendente_na_janela(cx)));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| assert!(window.has_active_dialog(cx), "o alerta abre")).unwrap();
        assert!(cx.read(|cx| view.read(cx).aviso_aberto));
        // com o alerta na tela, a próxima chamada não abre outro: fechar o único que há não deixa outro por trás
        cx.update(|cx| view.update(cx, |w, cx| w.mostra_aviso_pendente_na_janela(cx)));
        cx.run_until_parked();
        fecha_alerta(cx, handle);
        assert!(!alerta_aberto(cx, handle), "um alerta só: fechar o único não deixa outro por trás");
        // dispensado sem OK, o aviso volta na chamada seguinte (a flag não prende)
        cx.update(|cx| view.update(cx, |w, cx| w.mostra_aviso_pendente_na_janela(cx)));
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "dispensado sem OK, o aviso volta");
    }

    /// Sem foco (o cofre pode ter tirado o foco do app), o aviso de conexão, disparado depois de uma tarefa assíncrona,
    /// abre na janela e não a traz para a frente.
    #[gpui_kit::test]
    fn aviso_de_conexao_abre_com_a_janela_inativa(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        assert!(cx.update(|cx| cx.active_window().is_none()), "a janela de teste nasce sem foco");
        cx.update(|cx| {
            view.update(cx, |_, cx| {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    _ = this.update(cx, |w, cx| w.show_connection_error("Não deu para gravar a senha.", cx));
                })
                .detach();
            })
        });
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o aviso abre mesmo sem foco");
        assert!(cx.update(|cx| cx.active_window().is_none()), "o aviso não traz a janela para a frente");
    }

    /// O aviso disparado com a janela já emprestada (dentro do próprio `update` dela, como um botão ou um formulário
    /// faz) abre depois do ciclo, e sobrevive ao fechamento do diálogo que o chamou.
    #[gpui_kit::test]
    fn aviso_de_conexao_dentro_da_janela_emprestada_sobrevive_ao_fechar_o_formulario(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            window.open_alert_dialog(cx, |alert, _, _| alert.title("Formulário de teste"));
            view.update(cx, |w, cx| w.show_connection_error("Encerre as transações antes de desconectar.", cx));
            window.close_dialog(cx);
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o aviso abre depois de o formulário fechar");
    }

    /// O caminho real da gravação agendada: com o principal corrompido, o `schedule_save` depois do `SAVE_DELAY` abre
    /// o alerta uma vez, e a gravação seguinte não abre outro.
    #[gpui_kit::test]
    fn gravacao_agendada_com_principal_corrompido_abre_um_alerta(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::gravacao_agendada_com_principal_corrompido_abre_um_alerta",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        state_com_producao_e_principal_corrompido(&state);
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        for _ in 0..2 {
            cx.update_window(handle, |_, _, cx| view.update(cx, |w, cx| w.schedule_save(cx))).unwrap();
            cx.executor().advance_clock(SAVE_DELAY);
            cx.run_until_parked();
        }
        assert!(alerta_aberto(cx, handle), "a gravação recupera e abre o alerta");
        assert!(state_file::aviso_pendente(&state).is_some(), "a pendência fica no arquivo");
        fecha_alerta(cx, handle);
        assert!(!alerta_aberto(cx, handle), "um alerta só: fechar o único não deixa outro por trás");
    }

    /// O OK (Enter) tira a pendência do arquivo e solta as flags. Uma recuperação nova depois dele volta a aparecer
    /// no fechar, em vez de a janela fechar.
    #[gpui_kit::test]
    fn ok_do_alerta_tira_a_pendencia_e_uma_nova_volta_no_fechar(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::ok_do_alerta_tira_a_pendencia_e_uma_nova_volta_no_fechar",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        state_com_producao_e_principal_corrompido(&state);
        state_file::recupera(&state).unwrap();
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        let fechar = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| view.update(cx, |w, cx| w.should_close(window, cx))).unwrap()
        };
        assert!(!fechar(cx), "com a pendência, a janela não fecha");
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o alerta abre");
        // o OK do alerta chama `confirma_aviso`: tira a pendência do arquivo
        fecha_alerta(cx, handle);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, cx| w.confirma_aviso(cx))).unwrap();
        cx.run_until_parked();
        assert!(!alerta_aberto(cx, handle), "o OK fecha o alerta");
        assert!(state_file::aviso_pendente(&state).is_none(), "o OK tira a pendência do arquivo");
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(!w.aviso_aberto && !w.aviso_ao_fechar, "o OK solta as flags");
        });
        // uma recuperação nova, depois do OK: o fechar mostra o alerta de novo
        std::fs::write(&state, "{ truncado de novo").unwrap();
        state_file::recupera(&state).unwrap();
        assert!(!fechar(cx), "a recuperação nova volta a aparecer no fechar");
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o alerta volta");
    }

    /// O OK com o principal ilegível de novo não tira nada: aparece um alerta de erro, e o Enter seguinte o fecha.
    #[gpui_kit::test]
    fn ok_com_principal_ilegivel_mostra_o_erro_e_nao_apaga_nada(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::ok_com_principal_ilegivel_mostra_o_erro_e_nao_apaga_nada",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        state_com_producao_e_principal_corrompido(&state);
        state_file::recupera(&state).unwrap();
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        cx.update(|cx| view.update(cx, |w, cx| w.mostra_aviso_pendente_na_janela(cx)));
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o alerta abre");
        // o alerta da pendência sai antes; o OK, com o principal ilegível de novo, não tira nada
        fecha_alerta(cx, handle);
        std::fs::write(&state, "{ de novo truncado").unwrap();
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, cx| w.confirma_aviso(cx))).unwrap();
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o erro do OK aparece e continua na tela");
        assert_eq!(std::fs::read_to_string(&state).unwrap(), "{ de novo truncado", "nada foi gravado");
        cx.read(|cx| assert!(!view.read(cx).aviso_aberto, "o alerta da pendência já não está aberto"));
        fecha_alerta(cx, handle);
        assert!(!alerta_aberto(cx, handle), "fechado o erro, não sobra diálogo");
    }

    /// Salvar conexão com a pendência no arquivo não tira as marcas da memória (a de Produção, em especial), e o OK
    /// devolve as marcas que o arquivo recuperado tem.
    #[gpui_kit::test]
    fn salvar_conexao_com_pendencia_nao_perde_marca_da_memoria(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::salvar_conexao_com_pendencia_nao_perde_marca_da_memoria",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        // o arquivo recuperado não tem a marca de `local`; a memória tem
        state_file::set_protection(&state, None, "outra", false, state_file::Environment::Staging).unwrap();
        state_file::set_pref_flag(&state, settings::CONNECTION_NEW_TAB, true).unwrap();
        std::fs::write(&state, "{ truncado").unwrap();
        state_file::recupera(&state).unwrap();
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, _| {
                w.state_path = Some(state.clone());
                w.environments.insert("local".into(), state_file::Environment::Production);
                w.read_only.insert("local".into());
            });
        })
        .unwrap();

        // o formulário salva uma conexão: `saved_changed` relê o arquivo com a pendência
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, cx| w.saved_changed(cx))).unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| assert!(window.has_active_dialog(cx), "o alerta abre")).unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert_eq!(w.environments.get("local"), Some(&state_file::Environment::Production));
            assert!(w.read_only.contains("local"));
        });

        // o texto do alerta diz quais marcas da sessão o OK mantém, e como tirar uma delas
        let (texto, _) = cx.read(|cx| view.read(cx).texto_da_pendencia()).expect("há pendência");
        assert!(texto.contains("Marcas mantidas desta sessão: local (Produção e somente leitura)"), "{texto}");
        assert!(!texto.contains("outra"), "{texto}");

        // o OK tira a pendência e grava no arquivo as marcas que a sessão tinha e ele perdeu; `outra` não muda
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, cx| w.confirma_aviso(cx))).unwrap();
        assert!(state_file::aviso_pendente(&state).is_none());
        let doc = state_file::load_estrito(&state).unwrap();
        assert_eq!(state_file::environments(&doc).get("local"), Some(&state_file::Environment::Production));
        assert!(state_file::read_only_aliases(&doc).contains("local"));
        assert_eq!(state_file::environments(&doc).get("outra"), Some(&state_file::Environment::Staging));
        cx.read(|cx| {
            let w = view.read(cx);
            assert_eq!(w.environments.get("local"), Some(&state_file::Environment::Production));
            assert!(w.read_only.contains("local"));
            assert_eq!(w.environments.get("outra"), Some(&state_file::Environment::Staging));
        });
    }

    /// Uma gravação agendada, como a que o app faz a cada tecla: espera o `SAVE_DELAY` e roda o `schedule_save`.
    fn gravacao_agendada(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle, view: &Entity<MainWindow>) {
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, cx| w.schedule_save(cx))).unwrap();
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
    }

    /// Editar a conexão durante a pendência vale na tela e no arquivo: o formulário grava o arquivo e chama
    /// `protecao_editada` (desmarcar, renomear e apagar). O OK não traz de volta o que a pessoa tirou (#274).
    #[gpui_kit::test]
    fn edicao_explicita_durante_a_pendencia_vence_na_tela_e_no_arquivo(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::edicao_explicita_durante_a_pendencia_vence_na_tela_e_no_arquivo",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        // o `.bak` não tem marca nenhuma: as marcas de `local`, `outra` e `apagada` existem só na memória da janela
        state_file::set_pref_flag(&state, settings::CONNECTION_NEW_TAB, true).unwrap();
        state_file::set_pref_flag(&state, settings::CONNECTION_NEW_TAB, false).unwrap();
        std::fs::write(&state, "{ truncado").unwrap();
        state_file::recupera(&state).unwrap();
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, _| {
                w.state_path = Some(state.clone());
                for alias in ["local", "outra", "apagada"] {
                    w.environments.insert(alias.into(), state_file::Environment::Production);
                }
                w.read_only.insert("local".into());
            });
        })
        .unwrap();

        // o formulário desmarca `local`, renomeia `outra` para `nova` (somente leitura) e apaga `apagada`
        state_file::set_protection(&state, None, "local", false, state_file::Environment::Unspecified).unwrap();
        state_file::set_protection(&state, Some("outra"), "nova", true, state_file::Environment::Unspecified).unwrap();
        state_file::set_protection(&state, None, "apagada", false, state_file::Environment::Unspecified).unwrap();
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                w.protecao_editada(None, "local", false, state_file::Environment::Unspecified);
                w.protecao_editada(Some("outra"), "nova", true, state_file::Environment::Unspecified);
                w.protecao_editada(None, "apagada", false, state_file::Environment::Unspecified);
                w.saved_changed(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        // na tela, nada do que a pessoa tirou volta; o alerta não lista marca nenhuma (a memória já é a do arquivo)
        cx.read(|cx| {
            let w = view.read(cx);
            assert_eq!(w.environments.get("local"), None);
            assert!(!w.read_only.contains("local"));
            assert!(!w.environments.contains_key("apagada"));
            assert!(!w.environments.contains_key("outra") && !w.read_only.contains("outra"));
            assert!(w.read_only.contains("nova"));
            assert!(!w.texto_da_pendencia().expect("há pendência").0.contains("Marcas mantidas"));
        });

        // o OK grava só o que a memória tem, que é a somente leitura de `nova` (já no arquivo)
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, cx| w.confirma_aviso(cx))).unwrap();
        assert!(state_file::aviso_pendente(&state).is_none());
        let doc = state_file::load_estrito(&state).unwrap();
        assert!(state_file::environments(&doc).is_empty(), "{doc}");
        assert_eq!(state_file::read_only_aliases(&doc), HashSet::from(["nova".to_string()]));
    }

    /// O alerta dispensado sem OK (Esc, X) não volta a cada gravação da sessão, que acontece a cada tecla. Fechar a
    /// janela mostra o alerta uma vez; a pendência continua no arquivo (#274).
    #[gpui_kit::test]
    fn alerta_dispensado_nao_reabre_a_cada_gravacao(cx: &mut TestAppContext) {
        let Some(casa) =
            crate::tab::teste_casa::em_casa_temporaria("window::tests::alerta_dispensado_nao_reabre_a_cada_gravacao")
        else {
            return;
        };
        let state = casa.join("state.json");
        state_com_producao_e_principal_corrompido(&state);
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        gravacao_agendada(cx, handle, &view);
        assert!(alerta_aberto(cx, handle), "a gravação recupera e abre o alerta");
        fecha_alerta(cx, handle);
        for _ in 0..3 {
            gravacao_agendada(cx, handle, &view);
            assert!(!alerta_aberto(cx, handle), "dispensado, a gravação não reabre o alerta");
        }
        assert!(state_file::aviso_pendente(&state).is_some(), "a pendência fica no arquivo");
        // fechar a janela mostra o alerta uma vez, e o fechar seguinte fecha
        let fechar = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| view.update(cx, |w, cx| w.should_close(window, cx))).unwrap()
        };
        assert!(!fechar(cx), "o fechar mostra o alerta");
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o alerta volta ao fechar");
        fecha_alerta(cx, handle);
        assert!(fechar(cx), "o fechar seguinte fecha");
    }

    /// Dispensado o alerta, ele volta com uma recuperação nova (o arquivo ficou ilegível de novo) e ao salvar uma
    /// conexão (o formulário grava a marca e avisa a janela).
    #[gpui_kit::test]
    fn recuperacao_nova_e_salvar_conexao_reabrem_o_alerta_dispensado(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::recuperacao_nova_e_salvar_conexao_reabrem_o_alerta_dispensado",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        state_com_producao_e_principal_corrompido(&state);
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        gravacao_agendada(cx, handle, &view);
        assert!(alerta_aberto(cx, handle), "a gravação recupera e abre o alerta");
        fecha_alerta(cx, handle);

        // o arquivo fica ilegível de novo: a gravação recupera de novo, e isso é uma pendência nova
        std::fs::write(&state, "{ truncado de novo").unwrap();
        gravacao_agendada(cx, handle, &view);
        assert!(alerta_aberto(cx, handle), "uma recuperação nova reabre o alerta");
        fecha_alerta(cx, handle);
        gravacao_agendada(cx, handle, &view);
        assert!(!alerta_aberto(cx, handle), "a mesma pendência, já mostrada, não reabre");

        // apagar uma conexão não reabre o alerta dispensado (a marca dela sai da tela e do arquivo)
        state_file::set_protection(&state, None, "local", false, state_file::Environment::Unspecified).unwrap();
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                w.protecao_editada(None, "local", false, state_file::Environment::Unspecified);
                w.saved_changed(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!alerta_aberto(cx, handle), "apagar uma conexão não reabre o alerta");

        // salvar uma conexão reabre o alerta dispensado (o formulário chama `conexao_gravada` antes do `saved_changed`)
        state_file::set_protection(&state, None, "local", true, state_file::Environment::Production).unwrap();
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                w.protecao_editada(None, "local", true, state_file::Environment::Production);
                w.conexao_gravada();
                w.saved_changed(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "salvar uma conexão reabre o alerta");
    }

    /// Salvar a conexão no formulário, mesmo quando só a marca falha, libera o alerta dispensado: o `conexao_gravada`
    /// é o que o formulário chama nos dois ramos (a conexão já está no `~/.myclirc`).
    #[gpui_kit::test]
    fn conexao_gravada_libera_o_alerta_dispensado_mesmo_sem_a_marca(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::conexao_gravada_libera_o_alerta_dispensado_mesmo_sem_a_marca",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        state_com_producao_e_principal_corrompido(&state);
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        gravacao_agendada(cx, handle, &view);
        fecha_alerta(cx, handle);
        gravacao_agendada(cx, handle, &view);
        assert!(!alerta_aberto(cx, handle), "dispensado, a gravação não reabre");
        // o ramo em que `set_protection` falhou: sem marca, mas a conexão foi salva
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                w.conexao_gravada();
                w.saved_changed(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "salvar a conexão, sem a marca, reabre o alerta");
    }

    /// O OK que não grava (o `state.json` não lê na hora) mostra o erro, e a pendência segue no arquivo. Fechar a janela
    /// mostra o alerta uma vez, mesmo depois desse OK que falhou: o fechar seguinte fecha (#274).
    #[gpui_kit::test]
    fn ok_que_falha_nao_prende_o_fechar_alem_do_alerta_de_uma_vez(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::tests::ok_que_falha_nao_prende_o_fechar_alem_do_alerta_de_uma_vez",
        ) else {
            return;
        };
        let state = casa.join("state.json");
        state_com_producao_e_principal_corrompido(&state);
        let (handle, view) = janela_de_estado(cx);
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, _| w.state_path = Some(state.clone()))).unwrap();
        let fechar = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| view.update(cx, |w, cx| w.should_close(window, cx))).unwrap()
        };
        // o primeiro fechar recupera e mostra o alerta, e a janela fica
        assert!(!fechar(cx), "com a pendência, a janela não fecha");
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o alerta abre");
        fecha_alerta(cx, handle);
        // a gravação do OK falha: uma pasta no caminho do temporário impede a escrita, e o arquivo segue legível
        std::fs::create_dir(state.with_extension("json.tmp")).unwrap();
        cx.update_window(handle, |_, _, cx| view.update(cx, |w, cx| w.confirma_aviso(cx))).unwrap();
        cx.run_until_parked();
        assert!(alerta_aberto(cx, handle), "o erro do OK aparece");
        fecha_alerta(cx, handle);
        assert!(state_file::aviso_pendente(&state).is_some(), "a pendência segue no arquivo");
        // o fechar seguinte mostra o alerta uma vez, e o outro fecha: o OK que falhou não prende a janela
        assert!(fechar(cx), "o fechar não fica preso: o alerta já foi mostrado nesta janela");
        std::fs::remove_dir(state.with_extension("json.tmp")).unwrap();
    }

    /// Depois de uma recuperação por largura (o app fechou antes de avisar), abrir de novo mostra o alerta: a
    /// pendência é do arquivo, não da memória.
    #[gpui_kit::test]
    fn abrir_com_pendencia_no_arquivo_abre_o_alerta(cx: &mut TestAppContext) {
        let Some(casa) =
            crate::tab::teste_casa::em_casa_temporaria("window::tests::abrir_com_pendencia_no_arquivo_abre_o_alerta")
        else {
            return;
        };
        let state = casa.join(".config").join("my-gui").join("state.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        state_com_producao_e_principal_corrompido(&state);
        // a gravação de uma largura recupera pelo `.bak` e deixa a pendência; o app fecha sem avisar
        state_file::set_table_column_widths(&state, "app.t", &HashMap::from([("id".into(), 64.0)])).unwrap();
        assert!(state_file::aviso_pendente(&state).is_some());
        let (handle, view) = abre_janela_inicial(cx);
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| assert!(window.has_active_dialog(cx), "o alerta abre")).unwrap();
        cx.read(|cx| {
            assert_eq!(view.read(cx).environments.get("local"), Some(&state_file::Environment::Production));
        });
    }

    #[test]
    fn alias_action_preserva_aba_e_transacao_ao_trocar_para_outra_conexao() {
        assert_eq!(alias_action(false, Some("a"), "b", false), AliasAction::RetargetCurrentTab);
        assert_eq!(alias_action(false, Some("a"), "b", true), AliasAction::BlockTransaction);

        assert_eq!(alias_action(true, Some("a"), "b", false), AliasAction::OpenNewTab);
        assert_eq!(alias_action(true, Some("a"), "b", true), AliasAction::OpenNewTab);
        assert_eq!(alias_action(true, None, "b", true), AliasAction::OpenNewTab);

        assert_eq!(alias_action(true, Some("a"), "a", false), AliasAction::RetargetCurrentTab);
        assert_eq!(alias_action(true, Some("a"), "a", true), AliasAction::BlockTransaction);
    }

    #[test]
    fn preferencia_connection_new_tab_persiste_no_state_file() {
        let dir = std::env::temp_dir().join(format!("mygui-conn-new-tab-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");

        assert!(!state_file::pref_flag(&state_file::load(&path), settings::CONNECTION_NEW_TAB));
        state_file::set_pref_flag(&path, settings::CONNECTION_NEW_TAB, true).unwrap();
        assert!(state_file::pref_flag(&state_file::load(&path), settings::CONNECTION_NEW_TAB));
        state_file::set_pref_flag(&path, settings::CONNECTION_NEW_TAB, false).unwrap();
        assert!(!state_file::pref_flag(&state_file::load(&path), settings::CONNECTION_NEW_TAB));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn trocar_de_conexao_pode_abrir_nova_aba_preservando_aba_atual(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let info_b = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_b").unwrap();
                let saved = vec![
                    SavedConnection { alias: "a".into(), info: info_a.clone() },
                    SavedConnection { alias: "b".into(), info: info_b },
                ];
                let home = Home { alias: Some("a".into()), info: info_a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                win.choose_alias("b", window, cx);
                assert_eq!(win.tabs.itens().len(), 2);
                assert_eq!(win.tabs.ativa(), 1);
                assert_eq!(win.tabs.itens()[0].read(cx).connection().read(cx).alias.as_deref(), Some("a"));
                assert_eq!(win.tabs.itens()[0].read(cx).editor.read(cx).value(), "SELECT 1");
                assert_eq!(win.tabs.itens()[1].read(cx).connection().read(cx).alias.as_deref(), Some("b"));
                assert_eq!(win.tabs.itens()[1].read(cx).editor.read(cx).value(), "");

                // Selecionar a mesma conexão não abre outra aba.
                win.choose_alias("b", window, cx);
                assert_eq!(win.tabs.itens().len(), 2);

                // Pedido de instância única abre exatamente uma nova aba na conexão pedida.
                win.open_alias_tab("a", window, cx);
                assert_eq!(win.tabs.itens().len(), 3);
                assert_eq!(win.tabs.ativa(), 2);
                assert_eq!(win.tabs.itens()[2].read(cx).connection().read(cx).alias.as_deref(), Some("a"));

                // Com a preferência desligada, troca na própria aba e preserva o SQL dela.
                win.connection_new_tab = false;
                win.tabs.itens()[2]
                    .update(cx, |t, cx| t.editor.update(cx, |e, cx| e.set_value("SELECT 2", window, cx)));
                win.choose_alias("b", window, cx);
                assert_eq!(win.tabs.itens().len(), 3);
                assert_eq!(win.tabs.itens()[2].read(cx).connection().read(cx).alias.as_deref(), Some("b"));
                assert_eq!(win.tabs.itens()[2].read(cx).editor.read(cx).value(), "SELECT 2");
            });
        })
        .unwrap();
    }

    /// Resultado com `id` e `nome` por linha, para a comparação entre abas.
    fn pedidos(linhas: &[(&str, &str)]) -> mygui_db::ResultSet {
        mygui_db::ResultSet {
            columns: vec!["id".into(), "nome".into()],
            rows: linhas
                .iter()
                .map(|(id, nome)| {
                    let linha: mygui_db::Row = Box::new([Some((*id).into()), Some((*nome).into())]);
                    linha
                })
                .collect(),
            ..Default::default()
        }
    }

    #[gpui_kit::test]
    fn encerrar_ia_cancela_o_pedido_em_curso_da_aba(cx: &mut TestAppContext) {
        let (handle, view, tab) = janela_com_duas_abas(cx);
        let cancel = std::sync::Arc::new(mygui_ai::Cancel::new());
        cx.update_window(handle, |_, _, cx| {
            tab.update(cx, |t, _| t.pedido_em_curso_para_teste(cancel.clone()));
            view.update(cx, |w, cx| w.encerrar_ia(cx));
        })
        .unwrap();
        assert!(cancel.is_cancelled(), "encerrar a IA deixou o pedido em curso andando");
    }

    /// Janela com duas abas de resultado: a segunda (ativa) é a origem; a primeira é a outra opção.
    fn janela_com_duas_abas(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>, Entity<Tab>) {
        use gpui_kit::test::TestWindowExt as _;

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(700.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info.clone() }];
                let home = Home { alias: Some("a".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });
        let origem = cx
            .update_window(handle, |_, window, cx| {
                view.update(cx, |win, cx| {
                    let outra = win.tabs.itens()[0].clone();
                    let origem = win.new_tab("SELECT 2", window, cx);
                    outra.update(cx, |t, cx| t.show_result_for_test(pedidos(&[("1", "a"), ("2", "b")]), window, cx));
                    origem.update(cx, |t, cx| {
                        t.show_result_for_test(pedidos(&[("1", "a"), ("2", "B"), ("3", "c")]), window, cx)
                    });
                    origem
                })
            })
            .unwrap();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
        (handle, view, origem)
    }

    /// Abre a comparação pela entrada da paleta e confirma que a aba ficou presa a ela. Nada executa.
    /// Com `avancar`, o relógio anda antes: a animação do diálogo assenta, mas um alerta de conexão
    /// pode aparecer junto (e aí o diálogo fica sem clique único, ver `fechar_pelo_x…`).
    fn comparar_pela_paleta(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        view: &Entity<MainWindow>,
        origem: &Entity<Tab>,
        avancar: bool,
    ) {
        use gpui_kit::test::TestWindowExt as _;

        if avancar {
            cx.executor().advance_clock(Duration::from_secs(1));
        }
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let (_, _, comparar) = *commands::COMMANDS
                    .iter()
                    .find(|(nome, _, _)| *nome == "Comparar resultado com outra aba…")
                    .expect("comando na paleta");
                comparar(win, window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| origem.read(cx).comparing()), "a paleta abre a comparação");
    }

    #[gpui_kit::test]
    fn fechar_pelo_botao_solta_a_aba_e_devolve_o_foco(cx: &mut TestAppContext) {
        use gpui_kit::Focusable as _;
        use gpui_kit::test::TestWindowExt as _;

        let (handle, view, origem) = janela_com_duas_abas(cx);
        comparar_pela_paleta(cx, handle, &view, &origem, false);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("diff-fechar", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
        assert!(!cx.read(|cx| origem.read(cx).comparing()), "o botão Fechar solta a aba");
        let editor = cx.read(|cx| origem.read(cx).editor.clone());
        let focado = cx.update_window(handle, |_, window, cx| editor.focus_handle(cx).is_focused(window)).unwrap();
        assert!(focado, "o botão Fechar devolve o foco ao editor da origem");
    }

    #[gpui_kit::test]
    fn comparar_sem_resultado_pela_paleta_nao_prende_a_aba(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;

        let (handle, view, _) = janela_com_duas_abas(cx);
        // a aba nova não tem resultado em grade e vira a ativa
        let vazia = cx
            .update_window(handle, |_, window, cx| view.update(cx, |win, cx| win.new_tab("SELECT 3", window, cx)))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let (_, _, comparar) = *commands::COMMANDS
                    .iter()
                    .find(|(nome, _, _)| *nome == "Comparar resultado com outra aba…")
                    .expect("comando na paleta");
                comparar(win, window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        // o diálogo abre com a explicação (o botão Fechar está na tela), mas sem prender a aba
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("diff-fechar").is_some(), "a paleta explica por que não há o que comparar");
        })
        .unwrap();
        assert!(cx.read(|cx| view.read(cx).active_tab().entity_id() == vazia.entity_id()), "a aba vazia é a ativa");
        assert!(!cx.read(|cx| vazia.read(cx).comparing()), "sem resultado, a paleta não prende a aba");
    }

    #[gpui_kit::test]
    fn comparar_abas_pela_paleta_nao_executa_e_fechar_devolve_o_foco(cx: &mut TestAppContext) {
        use gpui_kit::Focusable as _;
        use gpui_kit::test::TestWindowExt as _;

        let (handle, view, origem) = janela_com_duas_abas(cx);
        comparar_pela_paleta(cx, handle, &view, &origem, true);

        // o diálogo anima ao abrir: avança o relógio e assenta antes de clicar
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("diff-aba", 0usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let altura = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.find(("diff-chave", 0usize)).bounds().size.height
            })
            .unwrap();
        assert!(altura > px(0.), "clicar na aba mostra as chaves no diálogo");
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("diff-chave", 0usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let linha = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.find(("diff-linha", 0usize)).bounds().size.height
            })
            .unwrap();
        assert!(linha > px(0.), "clicar na chave mostra a lista com linhas");

        // com a comparação aberta, o editor da origem recebe os atalhos e nada executa
        let editor = cx.read(|cx| origem.read(cx).editor.clone());
        let hist_antes = cx.read(|cx| view.read(cx).hist.len());
        cx.update_window(handle, |_, window, cx| window.focus(&editor.focus_handle(cx), cx)).unwrap();
        for tecla in ["f5", "ctrl-enter", "ctrl-e", "ctrl-shift-enter"] {
            cx.simulate_keystrokes(handle, tecla);
            cx.run_until_parked();
        }
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                let (_, _, executar) = *commands::COMMANDS
                    .iter()
                    .find(|(nome, _, _)| *nome == "Executar consulta")
                    .expect("comando na paleta");
                executar(win, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| origem.read(cx).resultado_em_grade_para_teste()), "a grade fica e nada executa");
        assert_eq!(cx.read(|cx| view.read(cx).hist.len()), hist_antes, "nenhuma consulta entrou no histórico");
    }

    #[gpui_kit::test]
    fn esc_pela_paleta_solta_a_aba_sem_mexer_no_foco(cx: &mut TestAppContext) {
        use gpui_kit::Focusable as _;
        use gpui_kit::test::TestWindowExt as _;

        let (handle, view, origem) = janela_com_duas_abas(cx);
        // sem avançar o relógio: um alerta de conexão apareceria junto e tiraria o Esc do diálogo
        comparar_pela_paleta(cx, handle, &view, &origem, false);
        // o diálogo abre com o foco nele: o Esc chega à comparação sem nenhum foco forçado aqui
        cx.simulate_keystrokes(handle, "escape");
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
        assert!(!cx.read(|cx| origem.read(cx).comparing()), "o Esc solta a aba");
        let editor = cx.read(|cx| origem.read(cx).editor.clone());
        let focado = cx.update_window(handle, |_, window, cx| editor.focus_handle(cx).is_focused(window)).unwrap();
        assert!(focado, "o Esc devolve o foco ao editor da origem");
    }

    #[gpui_kit::test]
    fn painel_impede_sql_oculto_pelo_botao_paleta_e_atalhos(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Modifiers, VisualTestContext};
        use std::cell::Cell;
        use std::rc::Rc;

        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/demo").unwrap();
                cx.new(|cx| MainWindow::for_test(Home { alias: None, info }, vec![], false, "SELECT 42", window, cx))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(handle, cx);
        let executou = Rc::new(Cell::new(0));
        let eventos = executou.clone();
        let tab = view.read_with(&cx, |w, _| w.active_tab().clone());
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&tab, move |_, e, _| {
                if matches!(e, TabEvent::Ran { .. }) {
                    eventos.set(eventos.get() + 1);
                }
            })
        });
        for entrada in [
            "botão",
            "Executar consulta",
            "Executar script inteiro",
            "Explicar plano de execução",
            "f5",
            secondary!("enter"),
            secondary!("e"),
            secondary!("shift-enter"),
        ] {
            cx.update(|window, cx| {
                view.update(cx, |w, cx| w.open_server_panel(window, cx));
                window.activate_window();
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.render_frame(cx));
            let filtro = cx.debug_bounds("filtro-processos").expect("filtro na tela");
            cx.simulate_click(filtro.center(), Modifiers::default());
            cx.simulate_input("app");
            match entrada {
                "botão" => {
                    let botao = cx.debug_bounds("executar").expect("botão na tela");
                    cx.simulate_click(botao.center(), Modifiers::default());
                }
                "Executar consulta" | "Executar script inteiro" | "Explicar plano de execução" => {
                    cx.update(|window, cx| view.update(cx, |w, cx| w.open_command_palette(window, cx)));
                    cx.run_until_parked();
                    cx.simulate_input(entrada);
                    cx.simulate_keystrokes("enter");
                }
                tecla => cx.simulate_keystrokes(tecla),
            }
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert!(view.read(cx).server_panel.is_none(), "{entrada}");
                assert!(tab.read(cx).editor.focus_handle(cx).is_focused(window), "{entrada}");
                assert_eq!(tab.read(cx).editor.read(cx).value(), "SELECT 42");
                assert!(!tab.read(cx).is_running(), "{entrada}");
            });
            assert_eq!(executou.get(), 0, "{entrada}");
        }
        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        assert_eq!(executou.get(), 1, "a segunda tentativa executa com o editor visível");
    }

    #[gpui_kit::test]
    fn painel_do_servidor_abre_aba_sem_executar_e_fecha(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info.clone() }];
                let home = Home { alias: Some("a".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                win.open_server_panel(window, cx);
                assert!(win.server_panel.is_some());
            });
        })
        .unwrap();
        // "Abrir no editor" vem de um clique dentro do próprio painel, fora da atualização da janela
        cx.update_window(handle, |_, window, cx| {
            let painel = view.read(cx).server_panel.clone().expect("painel aberto");
            painel.update(cx, |p, cx| p.abre_no_editor("SELECT 42", window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, cx| {
                assert!(win.server_panel.is_none(), "o painel fecha ao abrir a aba");
                assert_eq!(win.tabs.itens().len(), 2);
                let nova = win.tabs.itens()[1].read(cx);
                assert_eq!(nova.editor.read(cx).value(), "SELECT 42");
                // a aba só mostra o texto: nada rodou, então não há resultado
                assert!(!nova.is_running());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn painel_do_servidor_fecha_quando_a_conexao_ativa_muda(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                // com senha: a troca de destino não pede senha (o pedido levaria o foco, outro caso)
                let info = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info.clone() }];
                let home = Home { alias: Some("a".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| win.open_server_panel(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        // antes da troca, o foco está no painel: o editor da aba não o tem
        cx.update_window(handle, |_, window, cx| {
            let editor = view.read(cx).active_tab().read(cx).editor.clone();
            assert!(!editor.focus_handle(cx).is_focused(window), "com o painel aberto, o foco é dele");
        })
        .unwrap();

        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |win, cx| {
                let conn = win.active_connection(cx);
                let outra = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:1/db_b").unwrap();
                conn.update(cx, |c, cx| c.set_info(outra, cx));
            });
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).server_panel.is_none(), "trocar o destino fecha o painel");
            // o foco não some com o painel: volta ao editor da aba
            let editor = view.read(cx).active_tab().read(cx).editor.clone();
            assert!(editor.focus_handle(cx).is_focused(window), "o foco volta ao editor");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn painel_em_queda_nao_repete_sozinho(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info.clone() }];
                let home = Home { alias: Some("a".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| win.open_server_panel(window, cx));
        })
        .unwrap();
        // a porta 1 recusa a conexão: a primeira leitura cai e o painel para em "Caiu"
        cx.run_until_parked();
        let painel =
            cx.update_window(handle, |_, _, cx| view.read(cx).server_panel.clone()).unwrap().expect("painel aberto");
        assert!(painel.read_with(cx, |p, _| p.caiu_para_teste()), "a conexão recusada deixa o painel em queda");

        // passam vários intervalos: sem o botão "Tentar de novo", o painel não volta a ler sozinho
        for _ in 0..3 {
            cx.executor().advance_clock(Duration::from_secs(2));
            cx.run_until_parked();
        }
        assert!(painel.read_with(cx, |p, _| p.caiu_para_teste()), "a queda continua até o usuário tentar de novo");
    }

    /// Uma janela sem alias (`127.0.0.1:1` recusa na hora), com `SELECT 42` no editor. Traz senha, para a
    /// janela não abrir o pedido de senha sozinha (ele tomaria o foco que o teste quer medir).
    fn janela_de_teste(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:1/demo").unwrap();
                cx.new(|cx| MainWindow::for_test(Home { alias: None, info }, vec![], false, "SELECT 42", window, cx))
            })
            .unwrap()
        })
    }

    /// Invólucro do topo nos testes: o `MainWindow` ocupa a barra, que mede a janela menos os 100 px dos
    /// botões do sistema (o harness não os desenha). A janela tem a largura toda, então é ela que decide
    /// entre uma linha e duas, como no app.
    struct Barra {
        main: Entity<MainWindow>,
        largura: f32,
    }

    impl Render for Barra {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(self.largura)).h_full().child(self.main.clone())
        }
    }

    /// O que muda no topo além do básico (TLS sem validar, produção e nomes longos).
    #[derive(Clone, Copy, Debug)]
    enum Cenario {
        /// conectado, com a cifra e o aviso de certificado não validado
        Conectado,
        /// como `Conectado`, com atualização disponível: o botão de atualizar entra na versão
        Atualizavel,
        /// falha de conexão com mensagem longa: o estado é que tem de cortar
        Falha,
        /// como `Conectado`, com uma consulta em curso: o botão vira "Cancelar"
        Consultando,
    }

    /// Topo de uma janela de `janela` px no `cenario`, já desenhado. A barra mede `janela` menos os 100 px
    /// dos botões do sistema.
    fn topo_no_cenario(cx: &mut TestAppContext, janela: f32, cenario: Cenario) -> gpui_kit::VisualTestContext {
        use crate::connection::Status;
        use crate::update::Phase;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Bounds, VisualTestContext, WindowBounds, point, size};
        use mygui_db::TlsState;
        use mygui_db::state_file::Environment;

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(janela), px(700.))))),
            ..Default::default()
        };
        let (handle, main) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            let (handle, barra) = gpui_kit::open_window(options, cx, |window, cx| {
                let url = "mysql://test:segredo-de-teste@servidor-com-nome-bem-comprido.exemplo.invalid:3306/banco_com_nome_bem_comprido?ssl=true";
                let mut info = ConnInfo::from_url(url).unwrap();
                info.ssh_host = Some("bastion-com-nome-bem-comprido.exemplo.invalid".into());
                let home = Home { alias: Some("conexao-de-producao-com-nome-bem-comprido".into()), info };
                let main = cx.new(|cx| MainWindow::for_test(home, vec![], false, "SELECT 42", window, cx));
                cx.new(|_| Barra { main, largura: janela - header::CONTROLS_WIDTH })
            })
            .unwrap();
            let main = barra.read(cx).main.clone();
            (handle, main)
        });
        let mut cx = VisualTestContext::from_window(handle, cx);
        cx.update(|window, cx| {
            main.update(cx, |w, cx| {
                let conn = w.active_connection(cx);
                let mensagem = "não foi possível conectar em servidor-com-nome-bem-comprido.exemplo.invalid:3306 \
                    pelo túnel bastion-com-nome-bem-comprido.exemplo.invalid: o servidor não respondeu em 30 \
                    segundos; confira o endereço, a porta, o túnel SSH e o firewall";
                conn.update(cx, |c, _| {
                    c.environment = Environment::Production;
                    c.status = match cenario {
                        Cenario::Falha => Status::Failed(mensagem.into()),
                        _ => Status::Connected {
                            version: "8.4.13".into(),
                            tls: TlsState::Cipher("TLS_AES_256_GCM_SHA384".into()),
                        },
                    };
                });
                if matches!(cenario, Cenario::Atualizavel) {
                    w.updater().update(cx, |u, _| u.phase = Phase::Available(crate::update::tests::sample_pkg()));
                }
                if matches!(cenario, Cenario::Consultando) {
                    w.active_tab().update(cx, |t, _| t.marca_em_curso_para_teste());
                }
            });
            window.render_frame(cx);
        });
        cx
    }

    /// Confere o topo de uma janela de `janela` px no `cenario`: cada controle inteiro dentro da barra e
    /// nenhum sobre outro (um que contém o outro é do mesmo bloco, então não conta). O estado e a versão
    /// ficam numa linha só, na altura do Executar. O ⚠ do certificado, quando há, fica antes do Executar.
    /// A janela decide entre uma linha e duas, como em `header::one_row`.
    fn confere_topo(cx: &mut gpui_kit::VisualTestContext, janela: f32, cenario: Cenario) {
        let barra = janela - header::CONTROLS_WIDTH;
        let rotulo = format!("janela de {janela} px (barra de {barra} px), cenário {cenario:?}");
        // [esquerda, topo, direita, fundo] de cada controle que está na tela
        let nomes = [
            "status",
            "status-2",
            "status-texto",
            "status-2-texto",
            "versao",
            "atualizar",
            "aviso-certificado",
            "historico",
            "ajustes",
            "executar",
        ];
        let caixas: Vec<(&str, [f32; 4])> = nomes
            .iter()
            .filter_map(|nome| {
                cx.debug_bounds(nome).map(|b| {
                    (*nome, [f32::from(b.left()), f32::from(b.top()), f32::from(b.right()), f32::from(b.bottom())])
                })
            })
            .collect();
        let alvo = |nome: &str| caixas.iter().find(|(n, _)| *n == nome).map(|(_, r)| *r);
        let altura = |r: [f32; 4]| r[3] - r[1];

        let atualizar = matches!(cenario, Cenario::Atualizavel);
        assert_eq!(alvo("atualizar").is_some(), atualizar, "{rotulo}: botão de atualizar");
        assert_eq!(
            alvo("status-2").is_some(),
            !header::one_row(janela, atualizar),
            "{rotulo}: o estado vai para a segunda linha só quando a barra não cabe numa"
        );
        assert_eq!(
            alvo("aviso-certificado").is_some(),
            !matches!(cenario, Cenario::Falha),
            "{rotulo}: aviso do certificado"
        );
        for (nome, r) in &caixas {
            assert!(r[0] >= 0. && r[2] <= barra, "{rotulo}: {nome} sai da barra: {r:?}");
        }
        // os únicos pares em que um fica dentro do outro: (pai, filho), e o filho tem de caber no pai
        const FILHOS: [(&str, &str); 3] =
            [("versao", "aviso-certificado"), ("status", "status-texto"), ("status-2", "status-2-texto")];
        let contem = |x: [f32; 4], y: [f32; 4]| x[0] <= y[0] && x[1] <= y[1] && y[2] <= x[2] && y[3] <= x[3];
        for (i, (nome_a, a)) in caixas.iter().enumerate() {
            for (nome_b, b) in &caixas[i + 1..] {
                if FILHOS.contains(&(*nome_a, *nome_b)) {
                    assert!(contem(*a, *b), "{rotulo}: {nome_b} sai de {nome_a}: {a:?} {b:?}");
                    continue;
                }
                let sobrepoe = a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3];
                assert!(!sobrepoe, "{rotulo}: {nome_a} e {nome_b} se sobrepõem: {a:?} {b:?}");
            }
        }

        let executar = alvo("executar").expect("Executar na tela");
        let meio = |r: [f32; 4]| (r[1] + r[3]) / 2.;
        // o texto do estado (não só o ponto) tem de caber na linha: é ele que pode vazar para o lado.
        // Na segunda linha, o que conta é o da linha de baixo (o ponto da barra é outro elemento)
        let estado = if header::one_row(janela, atualizar) { "status-texto" } else { "status-2-texto" };
        for nome in [estado, "versao"] {
            if let Some(r) = alvo(nome) {
                assert!(altura(r) <= 20., "{rotulo}: {nome} em uma linha só: {r:?}");
                assert!(
                    (meio(r) - meio(executar)).abs() <= 4.,
                    "{rotulo}: {nome} não está na linha do Executar: {r:?} {executar:?}"
                );
            }
        }
        if let Some(aviso) = alvo("aviso-certificado") {
            assert!(aviso[2] <= executar[0], "{rotulo}: o ⚠ fica antes do Executar: {aviso:?} {executar:?}");
        }
    }

    #[gpui_kit::test]
    fn topo_com_tls_sem_validar_cabe_na_barra_da_janela_minima(cx: &mut TestAppContext) {
        // a janela mínima (640 px) dá uma barra de 540 px
        let mut cx = topo_no_cenario(cx, 640., Cenario::Conectado);
        confere_topo(&mut cx, 640., Cenario::Conectado);
    }

    #[gpui_kit::test]
    fn topo_com_tls_sem_validar_cabe_na_barra_de_1280_px(cx: &mut TestAppContext) {
        let mut cx = topo_no_cenario(cx, 1280., Cenario::Conectado);
        confere_topo(&mut cx, 1280., Cenario::Conectado);
    }

    #[gpui_kit::test]
    fn topo_cabe_nos_cenarios_em_cada_largura_de_teste(cx: &mut TestAppContext) {
        // 640 e 1280 px (barras de 540 e 1180); os dois lados da passagem para uma linha: 1099 e 1100 px
        // (barras de 999 e 1000, a de uma linha começa em `ONE_ROW_MIN`) e, com atualização, 1367 e 1368 px
        for janela in [640., 1099., 1100., 1280., 1367., 1368.] {
            for cenario in [Cenario::Conectado, Cenario::Atualizavel, Cenario::Falha, Cenario::Consultando] {
                let mut cx = topo_no_cenario(cx, janela, cenario);
                confere_topo(&mut cx, janela, cenario);
            }
        }
    }

    #[gpui_kit::test]
    fn topo_largo_mantem_conexao_e_banco_na_largura_cheia(cx: &mut TestAppContext) {
        // com espaço de sobra, nada encolhe: a conexão chega ao máximo (260 px) e o banco fica com 200 px
        let mut cx = topo_no_cenario(cx, 1920., Cenario::Conectado);
        let conexao = cx.debug_bounds("conn-gatilho").expect("conexão na tela");
        let banco = cx.debug_bounds("db-gatilho").expect("banco na tela");
        assert_eq!(f32::from(conexao.size.width), 260., "conexão: {conexao:?}");
        assert_eq!(f32::from(banco.size.width), 200., "banco: {banco:?}");
        confere_topo(&mut cx, 1920., Cenario::Conectado);
    }

    #[gpui_kit::test]
    fn historico_cede_o_editor_sem_executar_e_o_f5_seguinte_executa(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Modifiers, VisualTestContext};
        use std::cell::Cell;
        use std::rc::Rc;

        // Alt+H (diálogo, com clique no item) e Ctrl+R (paleta, com Enter): os dois com o painel aberto
        for atalho in ["alt-h", "ctrl-r"] {
            let (handle, view) = janela_de_teste(cx);
            let mut cx = VisualTestContext::from_window(handle, cx);
            let executou = Rc::new(Cell::new(0));
            let eventos = executou.clone();
            let tab = view.read_with(&cx, |w, _| w.active_tab().clone());
            let _sub = cx.update(|_, cx| {
                cx.subscribe(&tab, move |_, e, _| {
                    if matches!(e, TabEvent::Ran { .. }) {
                        eventos.set(eventos.get() + 1);
                    }
                })
            });
            cx.update(|_, cx| {
                view.update(cx, |w, _| {
                    w.hist = vec![HistEntry { sql: "SELECT 7".into(), ..Default::default() }];
                });
            });
            cx.update(|window, cx| {
                view.update(cx, |w, cx| w.open_server_panel(window, cx));
                window.activate_window();
            });
            cx.run_until_parked();
            // o foco vai ao painel como com o usuário: um clique no filtro da lista (depois de um desenho)
            cx.update(|window, cx| window.render_frame(cx));
            let filtro = cx.debug_bounds("filtro-processos").expect("filtro na tela");
            cx.simulate_click(filtro.center(), Modifiers::default());

            cx.simulate_keystrokes(atalho);
            cx.run_until_parked();
            if atalho == "alt-h" {
                cx.update(|window, cx| window.render_frame(cx));
                let item = cx.debug_bounds("hist-item-0").expect("item do histórico na tela");
                cx.simulate_click(item.center(), Modifiers::default());
            } else {
                cx.simulate_keystrokes("enter");
            }
            cx.run_until_parked();

            cx.update(|window, cx| {
                assert!(view.read(cx).server_panel.is_none(), "{atalho}: o painel fecha");
                assert!(tab.read(cx).editor.focus_handle(cx).is_focused(window), "{atalho}: o foco vai ao editor");
                assert_eq!(tab.read(cx).editor.read(cx).value(), "SELECT 7", "{atalho}");
                assert!(!tab.read(cx).is_running(), "{atalho}: nada rodou");
            });
            assert_eq!(executou.get(), 0, "{atalho}: a escolha só põe o SQL no editor");

            cx.simulate_keystrokes("f5");
            cx.run_until_parked();
            assert_eq!(executou.get(), 1, "{atalho}: o F5 seguinte executa");
        }
    }

    #[gpui_kit::test]
    fn ir_para_objeto_com_alt_enter_cede_o_editor_sem_executar(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Modifiers, VisualTestContext};
        use std::cell::Cell;
        use std::rc::Rc;

        let (handle, view) = janela_de_teste(cx);
        let mut cx = VisualTestContext::from_window(handle, cx);
        let executou = Rc::new(Cell::new(0));
        let eventos = executou.clone();
        let tab = view.read_with(&cx, |w, _| w.active_tab().clone());
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&tab, move |_, e, _| {
                if matches!(e, TabEvent::Ran { .. }) {
                    eventos.set(eventos.get() + 1);
                }
            })
        });
        // um objeto no catálogo da conexão, para o "Ir para" ter o que inserir
        cx.update(|_, cx| {
            view.update(cx, |w, cx| {
                let conn = w.active_connection(cx);
                let schema = mygui_db::Schema {
                    db: "demo".into(),
                    tables: vec![mygui_db::TableInfo {
                        name: "pedidos".into(),
                        view: false,
                        loaded: false,
                        columns: vec![],
                    }],
                };
                conn.update(cx, |c, _| c.schema = std::sync::Arc::new(schema));
            });
        });
        cx.update(|window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
            window.activate_window();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
        let filtro = cx.debug_bounds("filtro-processos").expect("filtro na tela");
        cx.simulate_click(filtro.center(), Modifiers::default());

        cx.simulate_keystrokes(secondary!("p"));
        cx.run_until_parked();
        cx.simulate_input("pedidos");
        cx.simulate_keystrokes("alt-enter");
        cx.run_until_parked();

        cx.update(|window, cx| {
            assert!(view.read(cx).server_panel.is_none(), "o painel fecha");
            assert!(tab.read(cx).editor.focus_handle(cx).is_focused(window), "o foco vai ao editor");
            assert!(
                tab.read(cx).editor.read(cx).value().contains("`pedidos`"),
                "{}",
                tab.read(cx).editor.read(cx).value()
            );
            assert!(!tab.read(cx).is_running(), "nada rodou");
        });
        assert_eq!(executou.get(), 0, "inserir não executa");

        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        assert_eq!(executou.get(), 1, "o F5 seguinte executa");
    }

    #[gpui_kit::test]
    fn foco_preso_no_editor_coberto_pelo_painel_nao_executa(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;
        use gpui_kit::test::TestWindowExt as _;
        use std::cell::Cell;
        use std::rc::Rc;

        let (handle, view) = janela_de_teste(cx);
        let mut cx = VisualTestContext::from_window(handle, cx);
        let executou = Rc::new(Cell::new(0));
        let eventos = executou.clone();
        let tab = view.read_with(&cx, |w, _| w.active_tab().clone());
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&tab, move |_, e, _| {
                if matches!(e, TabEvent::Ran { .. }) {
                    eventos.set(eventos.get() + 1);
                }
            })
        });
        cx.update(|window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
            window.activate_window();
        });
        cx.run_until_parked();
        // o foco fica no editor, por baixo do painel: o editor continua desenhado, então recebe a tecla
        cx.update(|window, cx| {
            let editor = tab.read(cx).editor.clone();
            editor.update(cx, |e, cx| e.focus(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(view.read(cx).server_panel.is_none(), "o F5 mostra o editor e fecha o painel");
            assert!(tab.read(cx).editor.focus_handle(cx).is_focused(window), "o foco fica no editor");
        });
        assert_eq!(executou.get(), 0, "o F5 de baixo do painel não executa");

        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        assert_eq!(executou.get(), 1, "o F5 seguinte executa");
    }

    #[gpui_kit::test]
    fn mapa_nao_abre_por_baixo_do_painel(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_teste(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_er_map(window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, _, cx| {
            let w = view.read(cx);
            assert!(w.server_panel.is_none(), "abrir o mapa fecha o painel");
            assert!(w.map.is_some(), "o mapa abre");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn painel_recem_aberto_recebe_o_foco_sem_clique(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;
        use gpui_kit::test::TestWindowExt as _;

        let (handle, view) = janela_de_teste(cx);
        let mut cx = VisualTestContext::from_window(handle, cx);
        cx.update(|window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
            window.activate_window();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        // sem clicar: o Escape chega ao painel, que fecha e devolve o foco ao editor
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(view.read(cx).server_panel.is_none(), "o painel recém-aberto tem o foco e fecha com Escape");
        });
    }

    #[gpui_kit::test]
    fn troca_para_conexao_que_pede_senha_nao_leva_o_foco_ao_editor(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;
        use gpui_kit::test::TestWindowExt as _;

        let (handle, view) = janela_de_teste(cx);
        let mut cx = VisualTestContext::from_window(handle, cx);
        cx.update(|window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
            window.activate_window();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        // a conexão nova não traz senha: a janela pede a senha, e o campo dela é que deve ter o foco
        cx.update(|_, cx| {
            view.update(cx, |w, cx| {
                let conn = w.active_connection(cx);
                let sem_senha = ConnInfo::from_url("mysql://test@127.0.0.1:1/outro").unwrap();
                conn.update(cx, |c, cx| c.set_info(sem_senha, cx));
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        cx.update(|window, cx| {
            let w = view.read(cx);
            assert!(w.server_panel.is_none(), "trocar a conexão fecha o painel");
            assert!(w.prompting.contains(""), "o pedido de senha está aberto");
            let editor = w.active_tab().read(cx).editor.clone();
            assert!(
                !editor.focus_handle(cx).is_focused(window),
                "o editor não tem o foco: a senha é digitada no diálogo"
            );
        });

        // fechar o diálogo devolve o foco ao editor, e não a um painel que já saiu
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let w = view.read(cx);
            assert!(!w.prompting.contains(""), "o Escape fecha o pedido de senha");
            let editor = w.active_tab().read(cx).editor.clone();
            assert!(editor.focus_handle(cx).is_focused(window), "ao fechar o diálogo, o foco volta ao editor");
        });
    }

    #[gpui_kit::test]
    fn escape_fecha_o_painel_e_devolve_o_foco_ao_editor(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Modifiers, VisualTestContext};

        let (handle, view) = janela_de_teste(cx);
        let mut cx = VisualTestContext::from_window(handle, cx);
        cx.update(|window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
            window.activate_window();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
        let filtro = cx.debug_bounds("filtro-processos").expect("filtro na tela");
        cx.simulate_click(filtro.center(), Modifiers::default());

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(view.read(cx).server_panel.is_none(), "Escape fecha o painel");
            let editor = view.read(cx).active_tab().read(cx).editor.clone();
            assert!(editor.focus_handle(cx).is_focused(window), "o foco volta ao editor");
        });
    }

    #[gpui_kit::test]
    fn menu_de_conexoes_com_o_painel_aberto_troca_a_conexao_e_mostra_o_editor(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Modifiers, VisualTestContext};

        // duas conexões salvas, ambas com senha sintética (sem ela, a troca abriria o pedido de senha)
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let a = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:1/demo").unwrap();
                let b = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:2/demo").unwrap();
                let saved = vec![
                    SavedConnection { alias: "a".into(), info: a.clone() },
                    SavedConnection { alias: "b".into(), info: b },
                ];
                let home = Home { alias: Some("a".into()), info: a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 42", window, cx))
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(handle, cx);
        cx.update(|window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
            window.activate_window();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
        let filtro = cx.debug_bounds("filtro-processos").expect("filtro na tela");
        cx.simulate_click(filtro.center(), Modifiers::default());

        // o menu de conexões abre pelo gatilho do cabeçalho e escolhe "b" pelo teclado
        cx.update(|window, cx| window.render_frame(cx));
        let gatilho = cx.debug_bounds("conn-gatilho").expect("gatilho das conexões na tela");
        cx.simulate_click(gatilho.center(), Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();

        cx.update(|window, cx| {
            let w = view.read(cx);
            assert_eq!(w.active_connection(cx).read(cx).alias.as_deref(), Some("b"), "a conexão ativa passou a ser b");
            assert!(w.server_panel.is_none(), "trocar a conexão fecha o painel");
            let editor = w.active_tab().read(cx).editor.clone();
            assert!(editor.focus_handle(cx).is_focused(window), "o foco vai ao editor");
        });
    }

    #[gpui_kit::test]
    fn seletor_de_banco_do_cabecalho_com_o_painel_aberto_mostra_o_editor(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Modifiers, VisualTestContext};

        let (handle, view) = janela_de_teste(cx);
        let mut cx = VisualTestContext::from_window(handle, cx);
        cx.update(|_, cx| {
            view.update(cx, |w, cx| {
                let conn = w.active_connection(cx);
                conn.update(cx, |c, _| c.databases = std::sync::Arc::new(vec!["db_a".into(), "db_b".into()]));
            });
        });
        cx.update(|window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
            window.activate_window();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
        let filtro = cx.debug_bounds("filtro-processos").expect("filtro na tela");
        cx.simulate_click(filtro.center(), Modifiers::default());

        // o seletor de banco do cabeçalho abre por cima do painel e escolhe db_b pelo clique
        cx.update(|window, cx| window.render_frame(cx));
        let gatilho = cx.debug_bounds("db-gatilho").expect("seletor de banco na tela");
        cx.simulate_click(gatilho.center(), Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
        let item = cx.debug_bounds("db-item-1").expect("db_b na lista");
        cx.simulate_click(item.center(), Modifiers::default());
        cx.run_until_parked();

        cx.update(|window, cx| {
            assert!(view.read(cx).server_panel.is_none(), "trocar o banco fecha o painel");
            let editor = view.read(cx).active_tab().read(cx).editor.clone();
            assert!(editor.focus_handle(cx).is_focused(window), "o foco vai ao editor, não ao painel já fechado");
        });
    }

    #[gpui_kit::test]
    fn painel_fecha_com_o_foco_no_editor_ao_trocar_o_banco(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_teste(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.choose_db("db_b", window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).server_panel.is_none(), "trocar o banco fecha o painel");
            let editor = view.read(cx).active_tab().read(cx).editor.clone();
            assert!(editor.focus_handle(cx).is_focused(window), "o foco volta ao editor");
        })
        .unwrap();
    }
}
