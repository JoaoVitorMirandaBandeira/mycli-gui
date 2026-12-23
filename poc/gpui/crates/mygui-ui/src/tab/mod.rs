//! Uma aba: editor SQL, a sessão própria da aba e o resultado.
mod ai;
mod assist;
pub(crate) use assist::{AskSession, tirar_permissao};
mod chart;
mod compare;
mod confirm;
mod edit;
mod file;
mod grid_controls;
mod index;
mod inspector;
pub mod output;
mod paging;
mod params;
pub(crate) mod protection;
mod query_map;
mod record;
mod results;
pub(crate) mod runner;
mod script;
mod transfer;

use std::rc::Rc;
use std::time::Instant;

use params::{Prepared, Then};

use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::input::{Editor, EditorState, FoldRange, InputEvent, InputState, ShowCompletions};
use gpui_kit::component::resizable::{ResizableState, resizable_panel, v_resizable};
use gpui_kit::component::table::TableState;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, Focusable as _, InteractiveElement, IntoElement, KeyBinding,
    KeyDownEvent, ParentElement, Render, SharedString, Styled, Subscription, Task, Window, actions, div, px, relative,
    transparent_black,
};
use mygui_core::sql::{Document, danger_reason, format_sql, toggle_line_comment};
use mygui_core::target::use_database;
use mygui_db::DbResult;

use crate::connection::Connection;
use crate::editor::{SqlCompletion, analyze_on_change, completion_keys, reticencias_do_recolhimento};
use crate::grid::{ResultGrid, Source, Step};
use crate::theme::Palette;
pub(crate) use edit::downloads_dir;
pub use index::show_index_sql;
use output::{Extras, GridOutput, GridScrollbar, Output};
pub use runner::Editable;
use runner::{Answer, CancelAction, Request, Runner};

actions!(
    tab,
    [
        RunStatement,
        ExplainStatement,
        RunScript,
        FormatSql,
        ToggleComment,
        CancelRun,
        GoBack,
        AddRow,
        SaveEdits,
        CopyCell,
        DeleteRow,
        FindInGrid,
        AskAi,
        FecharPedido
    ]
);

/// Pedidos da aba à janela.
pub enum TabEvent {
    /// Ctrl+clique no ↗ de uma FK: abrir e executar numa aba nova.
    Open { sql: String },
    /// O SQL mudou: a janela agenda a gravação da sessão.
    Changed,
    /// Um `USE banco` deu certo: a aba passa a usar esse banco (e só ela).
    UseDb { db: String },
    /// Uma instrução saiu para o servidor: a janela a põe no histórico.
    Ran { sql: String },
    /// A instrução de um `Ran` terminou: a janela grava duração e linhas (ou o erro) no histórico.
    Finished { sql: String, outcome: mygui_core::history::Outcome },
    /// "Abrir em nova aba" no plano: a aba nova leva o SQL e, com `report`, já mostra o plano.
    OpenPlan { sql: String, report: Option<std::sync::Arc<mygui_db::PlanReport>> },
    /// "Comparar resultado com outra aba…": a janela junta as outras abas com resultado em grade.
    Compare,
}

/// Onde a grade estava ao seguir uma FK: a primeira linha à vista e a célula ativa, como linhas da
/// fonte (a mesma consulta devolve a mesma ordem).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GridView {
    pub top: Option<usize>,
    pub current: Option<crate::grid::Target>,
}

/// Uma navegação por FK que o "← Voltar" desfaz: o SQL de antes e o resultado de antes, inteiro
/// (grade com rolagem, filtro e sub-abas), para voltar sem executar de novo.
struct BackEntry {
    sql: String,
    view: Option<GridView>,
    shown: Option<Shown>,
}

/// O resultado à vista numa aba, guardado pelo "← Voltar".
struct Shown {
    output: Output,
    results: Vec<results::ResultTab>,
    active: usize,
    last_sql: SharedString,
    last_raw: String,
    last_source: String,
    grid_subs: Vec<Subscription>,
    fk_tasks: Vec<Task<()>>,
}

/// Linhas por resultado de uma aba nova (a opção "1000" da v1).
const DEFAULT_LIMIT: usize = 1000;

/// Quantas navegações por FK o "← Voltar" lembra (como a v1).
const BACK_DEPTH: usize = 20;

fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("ctrl-space", ShowCompletions, Some("Input && mode == editor")),
        KeyBinding::new("f5", RunStatement, Some("Input")),
        KeyBinding::new(secondary!("e"), ExplainStatement, Some("Input")),
        KeyBinding::new(secondary!("shift-f"), FormatSql, Some("Input")),
        KeyBinding::new(secondary!("/"), ToggleComment, Some("Input && mode == editor")),
        KeyBinding::new(secondary!("shift-enter"), RunScript, Some("Input")),
        // Ctrl+I só no editor: no campo de pedido ele não reabriria o campo
        KeyBinding::new(secondary!("i"), AskAi, Some("Input && mode == editor")),
        // Esc no campo de pedido fecha o campo, antes do "Cancelar execução" da aba (ver `assist_bar`)
        KeyBinding::new("escape", FecharPedido, Some("AssistPedido > Input")),
        KeyBinding::new("f5", RunStatement, Some("Tab")),
        KeyBinding::new(secondary!("shift-enter"), RunScript, Some("Tab")),
        KeyBinding::new(secondary!("shift-f"), FormatSql, Some("Tab")),
        KeyBinding::new(secondary!("e"), ExplainStatement, Some("Tab")),
        KeyBinding::new("escape", CancelRun, Some("Tab")),
        KeyBinding::new("alt-left", GoBack, Some("Tab")),
        // grade (o editor SQL, mais por dentro, fica com as próprias teclas)
        KeyBinding::new("alt-insert", AddRow, Some("Tab")),
        KeyBinding::new(secondary!("s"), SaveEdits, Some("Tab")),
        KeyBinding::new(secondary!("c"), CopyCell, Some("Tab")),
        KeyBinding::new("delete", DeleteRow, Some("Tab")),
        KeyBinding::new(secondary!("f"), FindInGrid, Some("Tab")),
    ]
}

pub(crate) fn bind_keys(cx: &mut App) {
    // Ctrl+Enter chega pelo InputEvent::PressEnter. F5 e Ctrl+E também valem dentro do
    // editor ("Input"), acima dos atalhos dele.
    cx.bind_keys(key_bindings());
}

pub struct Tab {
    pub title: SharedString,
    pub editor: Entity<EditorState>,
    // Mantém as alturas do editor e dos resultados enquanto a aba está fora da janela.
    editor_split: Entity<ResizableState>,
    runner: Runner,
    query_map: Option<query_map::MapView>,
    show_query_map: bool,
    opening_page: Option<mygui_db::paging::PagedQuery>,
    manual_override: Option<bool>,
    tx_busy: bool,
    connection_sub: Subscription,
    /// Destino da aba: conexão salva e banco. Trocar aqui não mexe nas outras abas.
    connection: Entity<Connection>,
    /// "linhas máx." da aba.
    pub limit: usize,
    /// Aba fixada na v1. A v2 ainda não fixa abas, mas guarda o flag para não apagá-lo do
    /// `state.json` (quem volta para a v1 com `my --v1` encontra as abas fixadas como estavam).
    pub pinned: bool,
    output: Output,
    chart: Option<chart::Chart>,
    saved_chart: Option<chart::SavedChart>,
    /// SQL da última execução: achatado para a barra do resultado, e o que foi ao servidor (com os
    /// valores dos parâmetros).
    last_sql: SharedString,
    last_raw: String,
    /// Como o usuário escreveu a última execução (com os marcadores `:nome`, `?`…): é o que vai ao
    /// editor, ao histórico, ao gráfico salvo e à IA. Igual a `last_raw` sem parâmetros.
    last_source: String,
    /// Texto do editor antes de cada navegação por FK, para o "← Voltar".
    back: Vec<BackEntry>,
    /// Rolagem e linha a devolver à grade quando o resultado do "← Voltar" chegar.
    restore_view: Option<GridView>,
    /// Aviso rápido no rodapé ("Copiado", "Alterações salvas").
    toast: Option<SharedString>,
    inspector: Option<inspector::CellInspector>,
    /// Aba de índices (`SHOW INDEX`): a tabela, para o "＋ Novo índice" e o "Excluir índice".
    index_target: Option<index::IndexTarget>,
    /// Painel do registro inteiro: a linha (da fonte) aberta pelo clique no número.
    record: Option<usize>,
    _index_task: Task<()>,
    /// Onde a área da grade está na janela (o duplo clique na parte vazia compara com ela).
    grid_bounds: Rc<std::cell::Cell<gpui_kit::Bounds<gpui_kit::Pixels>>>,
    _toast_task: Task<()>,
    _edit_task: Task<()>,
    export_task: Option<Task<()>>,
    transfer: Option<transfer::Active>,
    transfer_task: Task<()>,
    _fk_tasks: Vec<Task<()>>,
    /// Redesenha o cronômetro a cada 0,1 s enquanto a consulta roda (sem animar a 60+ FPS).
    _tick_task: Task<()>,
    /// Reaplica os recolhimentos da especificação depois que o tree-sitter termina de reler o texto.
    /// Os recolhimentos da especificação (valem por cima dos do tree-sitter) e o que o editor
    /// guardou depois de aplicá-los: se mudar sem a gente, foi o realce assíncrono.
    spec_folds: Vec<FoldRange>,
    applied_folds: Vec<FoldRange>,
    task: Task<()>,
    /// Os outros resultados da execução (sub-abas); o mostrado fica em `output`. Vazio com um só.
    results: Vec<results::ResultTab>,
    /// Qual das sub-abas está em `output`.
    active: usize,
    /// Por que o texto do editor não divide em instruções (rotina sem `DELIMITER`): o editor
    /// mostra em vermelho. `None` quando o script divide.
    syntax_error: Option<SharedString>,
    /// O script em execução (Ctrl+Shift+Enter): as instruções que já voltaram.
    script: Option<script::ScriptRun>,
    _subs: Vec<Subscription>,
    /// "✨ Corrigir com IA": a resposta do assistente ao erro em `output` (#40).
    ai: Option<ai::AiFix>,
    /// Gerar SQL, Explicar e Documentar com IA (#40): o pedido em curso, e o campo de pedido.
    assist: Option<assist::Assist>,
    assist_input: Option<assist::AssistInput>,
    /// O campo da pergunta de "Perguntar ao resultado" (#40), com as sugestões.
    pergunta_input: Option<assist::AssistInput>,
    /// A checagem de Produção e permissão ao abrir o campo da pergunta (em segundo plano).
    pergunta_abrir: Task<()>,
    /// O alias salvo da conexão da última execução, capturado ao começar (ver `execute_prepared`).
    run_alias: Option<String>,
    /// A conexão da última execução, capturada junto com o alias: o resultado guarda esta, e não o runner
    /// atual, que pode ter sido trocado enquanto a consulta roda.
    run_origin: Option<std::sync::Arc<mygui_db::ConnInfo>>,
    /// Assinaturas da grade e do filtro do resultado atual: trocadas a cada consulta.
    _grid_subs: Vec<Subscription>,
    /// Estado de filtros/ordenação preservado durante reexecução da grade no servidor (#33).
    pending_grid_state: Option<grid_controls::PendingGridState>,
    grid_rerun: bool,
    _width_save_task: Task<()>,
    /// A comparação de resultados aberta a partir desta aba (#37), enquanto estiver na tela.
    compare: Option<gpui_kit::WeakEntity<crate::result_diff_view::ResultDiffView>>,
    /// Um salvar terminou com a comparação aberta: a releitura da grade espera a comparação fechar.
    releitura_pendente: bool,
    /// Arquivo da pasta de consultas em que a aba está ligada (#34), se houver.
    pub(crate) arquivo: Option<file::Ligacao>,
    /// O editor tem alterações que o arquivo ainda não tem.
    pub(crate) modificado_arquivo: bool,
}

impl Tab {
    pub fn new(sql: &str, connection: &Entity<Connection>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sql = sql.to_string();
        let sql_title = sql.clone();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .folding(true)
                .default_value(sql)
                .placeholder("Escreva SQL…")
        });
        let completion = Rc::new(SqlCompletion::new(connection.clone()));
        let reticencias = reticencias_do_recolhimento(editor.downgrade());
        editor.update(cx, |state, cx| {
            state.lsp_mut().completion_provider = Some(completion);
            state.set_fold_placeholder_renderer(Some(reticencias), cx);
            cx.notify();
        });
        let subs = vec![cx.subscribe_in(&editor, window, |this: &mut Self, _, e: &InputEvent, window, cx| match e {
            InputEvent::Change => {
                this.query_map = None;
                this.show_query_map = false;
                this.apply_folds(cx);
                this.abrir_recolhido_sob_o_cursor(cx);
                this.update_title(cx);
                cx.emit(TabEvent::Changed);
            }
            InputEvent::PressEnter { secondary: true, .. } => this.run(false, window, cx),
            _ => {}
        })];
        let mut subs = subs;
        subs.push(cx.observe(&editor, |this, _, cx| {
            this.restore_spec_folds(cx);
            if this.show_query_map {
                cx.notify();
            }
        }));
        let mut tab = Tab {
            title: title_of(&sql_title),
            editor,
            editor_split: cx.new(|_| ResizableState::default()),
            runner: Self::runner_for(connection.read(cx), None),
            query_map: None,
            show_query_map: false,
            opening_page: None,
            manual_override: None,
            tx_busy: false,
            connection_sub: Self::observe_protection(connection, cx),
            connection: connection.clone(),
            limit: DEFAULT_LIMIT,
            pinned: false,
            output: Output::Empty,
            chart: None,
            saved_chart: None,
            last_sql: SharedString::default(),
            last_raw: String::new(),
            last_source: String::new(),
            back: Vec::new(),
            restore_view: None,
            toast: None,
            inspector: None,
            index_target: None,
            record: None,
            _index_task: Task::ready(()),
            grid_bounds: Rc::default(),
            _toast_task: Task::ready(()),
            _edit_task: Task::ready(()),
            export_task: None,
            transfer: None,
            transfer_task: Task::ready(()),
            _fk_tasks: Vec::new(),
            _tick_task: Task::ready(()),
            spec_folds: Vec::new(),
            applied_folds: Vec::new(),
            task: Task::ready(()),
            results: Vec::new(),
            active: 0,
            syntax_error: None,
            script: None,
            _subs: subs,
            ai: None,
            assist: None,
            assist_input: None,
            pergunta_input: None,
            pergunta_abrir: Task::ready(()),
            run_alias: None,
            run_origin: None,
            _grid_subs: Vec::new(),
            pending_grid_state: None,
            grid_rerun: false,
            _width_save_task: Task::ready(()),
            compare: None,
            releitura_pendente: false,
            arquivo: None,
            modificado_arquivo: false,
        };
        tab.apply_folds(cx);
        tab
    }

    /// O tree-sitter também propõe recolhimentos; os da especificação valem por cima. O mesmo
    /// parse diz se o script tem erro de delimitador (o editor avisa). Acima de 300 mil caracteres
    /// não há análise a cada tecla (`analyze_on_change`): sem setas e sem aviso.
    fn apply_folds(&mut self, cx: &mut Context<Self>) {
        let mut error = None;
        let mut spec = Vec::new();
        self.editor.update(cx, |state, cx| {
            let analysis = analyze_on_change(state.text().len_utf16(), || state.value().to_string());
            error = analysis.error;
            spec = analysis.folds.clone();
            state.apply_highlighter_fold_candidates(analysis.folds, cx);
        });
        self.spec_folds = spec;
        self.applied_folds = self.editor.read(cx).fold_candidates().to_vec();
        let error = error.map(SharedString::from);
        if error != self.syntax_error {
            self.syntax_error = error;
            cx.notify();
        }
    }

    /// Digitar numa linha escondida (um recolhimento deixou o cursor nela, como ao recolher com o
    /// cursor no fim) abre o trecho: a digitação não fica invisível. Trecho já aberto não muda.
    fn abrir_recolhido_sob_o_cursor(&mut self, cx: &mut Context<Self>) {
        if self.spec_folds.is_empty() {
            return;
        }
        let escondidos: Vec<usize> = {
            let state = self.editor.read(cx);
            let linha = state.value()[..state.cursor()].matches('\n').count();
            self.spec_folds
                .iter()
                .filter(|f| f.start_line < linha && linha < f.end_line)
                .map(|f| f.start_line)
                .collect()
        };
        if escondidos.is_empty() {
            return;
        }
        self.editor.update(cx, |state, cx| {
            for inicio in escondidos {
                state.set_folded(inicio, false, cx);
            }
        });
    }

    /// O realce do tree-sitter relê o texto em segundo plano e, ao terminar, troca os
    /// recolhimentos pelos dele (inclusive acima de 300 mil caracteres) e avisa com `notify`.
    /// Se os candidatos do editor não são os que aplicamos, repõe os da especificação, sem
    /// esperar tempo nenhum e sem reler o texto.
    fn restore_spec_folds(&mut self, cx: &mut Context<Self>) {
        if self.editor.read(cx).fold_candidates() == self.applied_folds.as_slice() {
            return;
        }
        let folds = self.spec_folds.clone();
        self.editor.update(cx, |state, cx| state.apply_highlighter_fold_candidates(folds, cx));
        self.applied_folds = self.editor.read(cx).fold_candidates().to_vec();
    }

    /// Como a v1: o SQL com os espaços colapsados, até 28 caracteres; vazio vira "consulta".
    /// Toda troca do texto passa aqui (digitação, `set_sql`, histórico, FK): recalcula o título e
    /// se a aba ligada tem alterações não salvas.
    fn update_title(&mut self, cx: &mut Context<Self>) {
        self.atualizar_modificado(cx);
        let title = self.titulo_da_aba(cx);
        if title != self.title {
            self.title = title;
            cx.notify();
        }
    }

    /// A grade do resultado tem o foco (e não o editor, o filtro ou o painel).
    fn grid_focused(&self, window: &Window, cx: &App) -> bool {
        self.grid().is_some_and(|t| t.focus_handle(cx).is_focused(window))
    }

    /// Ao fechar a janela: marca a execução como cancelada e devolve a sessão e o id a matar com
    /// `KILL QUERY`. `None` se a aba não executa ou ainda está conectando (nada foi enviado).
    pub fn kill_on_close(&self) -> Option<(Runner, u32)> {
        if !self.is_running() {
            return None;
        }
        if let Some(script) = &self.script {
            script.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        match self.runner.request_cancel() {
            CancelAction::Kill(id) => Some((self.runner.clone(), id)),
            CancelAction::AbortConnect | CancelAction::None => None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.tx_busy || matches!(self.output, Output::Running { .. })
    }

    /// O texto selecionado, se não for só espaço.
    fn selected_text(&self, cx: &App) -> Option<String> {
        let state = self.editor.read(cx);
        let selection = state.selected_range();
        let text = state.value();
        (!selection.is_empty()).then(|| text[selection].to_string()).filter(|s| !s.trim().is_empty())
    }

    /// A seleção ou, sem seleção, a instrução sob o cursor (`tests/spec/statement-at.json`).
    fn current_sql(&self, cx: &App) -> Result<Option<String>, String> {
        let state = self.editor.read(cx);
        let text = state.value();
        let selection = state.selected_range();
        if !selection.is_empty() {
            // seleção só de espaços não manda SQL vazio ao servidor
            return Ok(Some(text[selection].to_string()).filter(|s| !s.trim().is_empty()));
        }
        let statement = Document::new(&text).statement_at(state.cursor()).map_err(|e| e.0)?;
        Ok(statement.map(|s| text[s.from..s.body_end].trim().to_string()).filter(|s| !s.is_empty()))
    }

    /// Ctrl+Shift+F, como a v1: formata a seleção ou, sem seleção, só a instrução sob o cursor. A
    /// troca entra no histórico do editor (Ctrl+Z desfaz de uma vez).
    pub fn format_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = {
            let state = self.editor.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let had_selection = !selection.is_empty();
        match format_edit(&text, selection) {
            Ok(Some((range, formatted))) => {
                // sem seleção, o cursor vai ao começo da instrução; com seleção, o trecho novo fica selecionado
                let cursor =
                    if had_selection { range.start..range.start + formatted.len() } else { range.start..range.start };
                self.editor.update(cx, |state, cx| {
                    state.set_selected_range(range, cx);
                    state.replace(formatted, window, cx);
                    state.set_selected_range(cursor, cx);
                });
            }
            Ok(None) => self.toast("Já está formatado", window, cx),
            Err(aviso) => self.toast(aviso, window, cx),
        }
    }

    /// Ctrl+/: comenta ou descomenta as linhas da seleção (ou a do cursor), numa edição só no
    /// histórico do editor.
    pub fn toggle_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = {
            let state = self.editor.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let Some(edit) = toggle_line_comment(&text, selection) else { return };
        self.editor.update(cx, |state, cx| {
            state.set_selected_range(edit.range, cx);
            state.replace(edit.text, window, cx);
            state.set_selected_range(edit.selection, cx);
        });
    }

    pub fn run(&mut self, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        // com a comparação na tela, o editor escondido não executa (Executar, F5, paleta, atalhos)
        if self.is_running() || self.comparing() {
            return;
        }
        // Seleção com várias instruções (ou com `DELIMITER`, que o servidor não entende): é script.
        if !explain
            && let Some(selected) = self.selected_text(cx)
            && script::is_script(&selected)
        {
            self.execute_script(selected, window, cx);
            return;
        }
        let sql = match self.current_sql(cx) {
            Ok(Some(sql)) => sql,
            Ok(None) => return,
            Err(e) => {
                self.output = Output::Error(e.into());
                cx.notify();
                return;
            }
        };
        self.execute(sql, explain, window, cx);
    }

    /// Executa `sql` na sessão da aba. Com parâmetros, o formulário pede os valores antes. Com
    /// alterações pendentes na grade, pergunta antes.
    pub fn execute(&mut self, sql: String, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() || self.comparing() {
            return;
        }
        let then: Then = Rc::new(move |t, prepared, window, cx| t.execute_prepared(prepared, explain, window, cx));
        if self.ask_params(&sql, then, window, cx) {
            return;
        }
        self.execute_prepared(Prepared::plain(sql), explain, window, cx);
    }

    /// `execute` com o SQL já substituído (ou sem parâmetros). As proteções veem o SQL que vai ao
    /// servidor; o formulário não se abre de novo.
    fn execute_prepared(&mut self, prepared: Prepared, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() || self.comparing() {
            return;
        }
        let sql = prepared.sql.clone();
        if !explain && self.is_production(cx) && script::is_script(&sql) {
            self.execute_script_prepared(prepared, window, cx);
            return;
        }
        if !explain && self.refuse_write(&sql, cx) {
            return;
        }
        if self.has_pending_edits(cx) {
            let again = prepared.clone();
            self.confirm_discard(
                move |t, window, cx| t.execute_prepared(again.clone(), explain, window, cx),
                window,
                cx,
            );
            return;
        }
        // `sql` é uma instrução só (já escolhida pelo cursor ou pela seleção): o texto inteiro vale,
        // sem dividir de novo (o corpo de uma rotina não se divide sem o `DELIMITER` dela)
        if !explain && self.is_production(cx) {
            let to_run = prepared.clone();
            if self.confirm_production(
                std::slice::from_ref(&sql),
                move |t, window, cx| {
                    t.start(to_run.clone(), false, window, cx);
                },
                window,
                cx,
            ) {
                return;
            }
        }
        if !explain && let Some(reason) = danger_reason(&sql) {
            let to_run = prepared.clone();
            self.confirm_danger(
                reason,
                &sql,
                move |t, window, cx| t.start(to_run.clone(), false, window, cx),
                window,
                cx,
            );
            return;
        }
        self.start(prepared, explain, window, cx);
    }

    /// Repete a última execução com o SQL que já foi ao servidor: sem abrir o formulário de novo.
    /// Com a comparação na tela, a repetição fica pendente e roda quando ela fecha (ver `compare.rs`):
    /// a grade não muda enquanto a pessoa compara, e a releitura não se perde.
    pub(super) fn execute_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.comparing() {
            self.releitura_pendente = true;
            return;
        }
        let prepared = Prepared { sql: self.last_raw.clone(), source: self.last_source.clone() };
        self.execute_prepared(prepared, false, window, cx);
    }

    /// Manda o SQL ao servidor: tudo já foi perguntado (alterações pendentes, comando perigoso).
    fn start(&mut self, prepared: Prepared, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        let sql = prepared.sql.clone();
        if self.is_running() || self.comparing() || !self.sync_runner(cx) || (!explain && self.refuse_write(&sql, cx)) {
            return;
        }
        if !explain
            && self.limit == crate::connection::PAGED
            && mygui_db::paging::can_page(&sql)
            && !self.runner.policy().1
        {
            self.start_paged(prepared, window, cx);
            return;
        }
        self.begin_execution(&prepared, cx);
        cx.emit(TabEvent::Ran { sql: prepared.source.clone() });
        let limit = self.query_limit();
        let request = if explain { Request::Explain { sql } } else { Request::Query { sql, limit } };
        let run_id = self.runner.begin_run();
        let runner = self.runner.clone();
        let work = cx.background_spawn(async move { runner.execute(Some(run_id), request) });
        let started = Instant::now();
        self.output = Output::Running { started, cancelling: false, step: None };
        cx.notify();
        self.spawn_tick(cx);
        self.task = cx.spawn_in(window, async move |this, cx| {
            let answer = work.await;
            _ = this.update_in(cx, |this, window, cx| this.show(answer, started, window, cx));
        });
    }

    /// O que toda execução faz antes de mandar ao servidor: guarda o SQL (para a barra do
    /// resultado, o "Gravar" e as FKs) e confere se a sessão ainda é da conexão atual.
    fn begin_execution(&mut self, prepared: &Prepared, cx: &mut Context<Self>) {
        // uma execução nova substitui a releitura que ficou esperando a comparação
        self.releitura_pendente = false;
        self.remember_chart();
        self.show_query_map = false;
        if !self.grid_rerun {
            self.pending_grid_state = None;
        }
        self.stop_grid_paging(cx);
        self.last_sql = prepared.sql.split_whitespace().collect::<Vec<_>>().join(" ").into();
        self.last_raw = prepared.sql.clone();
        self.last_source = prepared.source.clone();
        // o alias de quem roda agora: o resultado guarda este, mesmo que a aba troque de conexão depois.
        // Toda execução que chega ao servidor passa aqui (também a paginada e cada passo de script).
        self.run_alias = self.connection.read(cx).alias.clone();
        // a conexão do runner que vai executar (o `execute_prepared` clona este mesmo runner logo depois)
        self.run_origin = Some(self.runner.info().clone());
        self.inspector = None;
        self.results.clear();
        self.active = 0;
        self.ai = None;
        // desconectada pelo menu: a consulta reconecta (a aba abre a sessão dela no `execute`)
        self.connection.update(cx, |c, cx| {
            if c.is_disconnected() {
                c.reload(cx);
            }
        });
    }

    /// Fecha a sessão da aba com o servidor (o "Desconectar" da janela): cancela o que estiver
    /// rodando e troca o runner; soltar o antigo fecha o socket. A próxima consulta reabre.
    pub fn drop_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_ai(cx);
        self.fechar_assist(cx);
        self.stop_grid_paging(cx);
        if self.is_running() {
            self.cancel(window, cx);
        }
        self.runner.close();
        self.runner = Self::runner_for(self.connection.read(cx), self.manual_override);
    }

    /// Redesenha o cronômetro a cada 0,1 s enquanto a consulta roda.
    fn spawn_tick(&mut self, cx: &mut Context<Self>) {
        self._tick_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                let Ok(true) = this.update(cx, |t, cx| t.is_running().then(|| cx.notify()).is_some()) else { break };
            }
        });
    }

    /// Destino da aba: a janela troca quando o usuário escolhe outra conexão ou banco.
    /// O autocomplete passa a ler o schema do novo destino.
    pub fn set_connection(&mut self, connection: Entity<Connection>, cx: &mut Context<Self>) {
        if self.connection == connection {
            return;
        }
        let completion = Rc::new(SqlCompletion::new(connection.clone()));
        self.editor.update(cx, |state, cx| {
            state.lsp_mut().completion_provider = Some(completion);
            cx.notify();
        });
        if self.connection.read(cx).alias != connection.read(cx).alias {
            self.manual_override = None;
        }
        if self.opening_page.take().is_some() {
            self.task = Task::ready(());
            self.output = Output::Empty;
        }
        self.stop_grid_paging(cx);
        self.connection_sub = Self::observe_protection(&connection, cx);
        self.connection = connection;
        self.revoke_grid_editing(cx);
        cx.notify();
    }

    pub fn connection(&self) -> &Entity<Connection> {
        &self.connection
    }

    /// "conexão · banco" embaixo do título da aba; "🔒" na conexão somente leitura.
    pub fn subtitle(&self, cx: &App) -> SharedString {
        let c = self.connection.read(cx);
        let alias = c.alias.clone().unwrap_or_else(|| c.info.user.clone());
        let db = c.info.db.clone().unwrap_or_else(|| "(sem banco)".into());
        let lock = if c.read_only { "🔒 " } else { "" };
        let env = if c.environment == mygui_db::state_file::Environment::Unspecified {
            String::new()
        } else {
            format!("{} · ", c.environment.label())
        };
        format!("{env}{lock}{alias} · {db}").into()
    }

    /// Conexão somente leitura (#30) e `sql` escreve (ou pode escrever): mostra o erro na aba e
    /// devolve `true`. Nada vai ao servidor.
    pub(super) fn refuse_write(&mut self, sql: &str, cx: &mut Context<Self>) -> bool {
        let c = self.connection.read(cx);
        if !c.read_only || mygui_core::sql::allowed_on_read_only(sql) {
            return false;
        }
        let alias = c.alias.clone().unwrap_or_default();
        self.output = Output::Error(read_only_message(&alias).into());
        cx.notify();
        true
    }

    fn show(&mut self, answer: DbResult<Answer>, started: Instant, window: &mut Window, cx: &mut Context<Self>) {
        // um `USE` com parâmetro não troca a aba: o nome do banco vem do formulário e não vai ao estado
        if answer.is_ok()
            && self.last_raw == self.last_source
            && let Some(db) = use_database(&self.last_source)
        {
            cx.emit(TabEvent::UseDb { db });
        }
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        if let Some(outcome) = history_outcome(&answer, ms) {
            let outcome = history_error(outcome, self.last_raw != self.last_source);
            cx.emit(TabEvent::Finished { sql: self.last_source.clone(), outcome });
        }
        self.show_with(answer, ms, window, cx);
    }

    fn runner_db(&self) -> Option<String> {
        self.runner.info().db.clone()
    }

    /// ↗ numa FK: troca o SQL da aba pelo do registro apontado e executa (o texto anterior vai
    /// para o "← Voltar"); com Ctrl, pede à janela uma aba nova.
    pub fn follow(&mut self, sql: String, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        if new_tab {
            cx.emit(TabEvent::Open { sql });
            return;
        }
        if self.is_running() {
            return;
        }
        // Com alterações pendentes, nada muda (editor e "← Voltar") antes de a pessoa confirmar.
        if self.has_pending_edits(cx) {
            self.confirm_discard(move |t, window, cx| t.navigate(sql.clone(), window, cx), window, cx);
            return;
        }
        self.navigate(sql, window, cx);
    }

    fn navigate(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.grid_view(cx);
        let shown = match self.output {
            Output::Grid(_) => Some(Shown {
                output: std::mem::replace(&mut self.output, Output::Empty),
                results: std::mem::take(&mut self.results),
                active: self.active,
                last_sql: self.last_sql.clone(),
                last_raw: self.last_raw.clone(),
                last_source: self.last_source.clone(),
                grid_subs: std::mem::take(&mut self._grid_subs),
                fk_tasks: std::mem::take(&mut self._fk_tasks),
            }),
            _ => None,
        };
        self.inspector = None;
        self.record = None;
        let entry = BackEntry { sql: self.editor.read(cx).value().to_string(), view, shown };
        self.back.push(entry);
        self.restore_view = None;
        if self.back.len() > BACK_DEPTH {
            self.back.remove(0);
        }
        self.set_sql_and_run(&sql, window, cx);
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() || self.back.is_empty() {
            return;
        }
        if self.has_pending_edits(cx) {
            self.confirm_discard(|t, window, cx| t.pop_back(window, cx), window, cx);
            return;
        }
        self.pop_back(window, cx);
    }

    /// Volta ao SQL e ao resultado de antes, sem ir ao banco. Só executa de novo se não havia
    /// grade guardada (o resultado de antes era um erro, por exemplo).
    fn pop_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.back.pop() else { return };
        let Some(shown) = entry.shown else {
            self.restore_view = entry.view;
            self.set_sql_and_run(&entry.sql, window, cx);
            return;
        };
        self.remember_chart();
        self.set_sql(&entry.sql, window, cx);
        self.output = shown.output;
        self.results = shown.results;
        self.active = shown.active;
        self.last_sql = shown.last_sql;
        self.last_raw = shown.last_raw;
        self.last_source = shown.last_source;
        self.restore_saved_chart(cx);
        self._grid_subs = shown.grid_subs;
        self._fk_tasks = shown.fk_tasks;
        self.inspector = None;
        self.record = None;
        self.restore_view = None;
        if let Some(view) = entry.view {
            self.restore_grid_view(view, cx);
        }
        cx.notify();
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Troca o texto do editor por `sql` (sem executar), como ao escolher um item do histórico.
    pub fn set_sql(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.trocar_texto(sql, window, cx);
        cx.emit(TabEvent::Changed);
    }

    /// Põe o SQL no editor (cursor no fim, dentro da instrução) e executa.
    pub fn set_sql_and_run(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.trocar_texto(sql, window, cx);
        self.run(false, window, cx);
    }

    /// `set_value` não emite `Change` (só a digitação e as edições por `replace` emitem), então as
    /// setas, o aviso de erro e o título são recalculados aqui, senão as setas da análise anterior
    /// voltam no próximo redesenho.
    fn trocar_texto(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.set_value(sql.to_string(), window, cx));
        self.apply_folds(cx);
        self.update_title(cx);
    }

    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening_page.take().is_some() {
            self.task = Task::ready(());
            self.output = Output::Cancelled { sql: self.last_sql.clone(), meta: "Consulta cancelada".into() };
            cx.notify();
            return;
        }

        // a marca vem antes do pedido ao servidor: ver `script::run_step`
        if let Some(script) = &self.script {
            script.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let Some((started, action)) = begin_cancel(&mut self.output, &self.runner) else {
            if !self.is_running() {
                self.close_inspector(window, cx);
            }
            return;
        };
        match action {
            CancelAction::Kill(id) => {
                let runner = self.runner.clone();
                cx.background_spawn(async move { runner.kill(id) }).detach();
            }
            CancelAction::AbortConnect => {
                // Ainda em `Session::connect`: nenhuma consulta foi enviada ao servidor.
                // Troca o runner para destravar a aba imediatamente; a tentativa antiga
                // fecha a conexão se ela completar depois.
                self.runner.close();
                self.runner = Self::runner_for(self.connection.read(cx), self.manual_override);
                self.task = Task::ready(());
                if self.script.is_some() {
                    self.finish_script(started, window, cx);
                    return;
                }
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                self.output = Output::Cancelled {
                    sql: self.last_sql.clone(),
                    meta: format!("Consulta cancelada · {ms:.0} ms").into(),
                };
            }
            CancelAction::None => {}
        }
        cx.notify();
    }

    /// Põe a aba em consulta sem rodar nada: o topo mostra "Cancelar" (só para os testes do cabeçalho).
    #[cfg(test)]
    pub(crate) fn marca_em_curso_para_teste(&mut self) {
        self.output = Output::Running { started: Instant::now(), cancelling: false, step: None };
    }

    /// Grade sintética (para medir a rolagem sem depender do banco).
    pub fn show_synthetic(
        &mut self,
        rows: usize,
        cols: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TableState<ResultGrid>> {
        let table = cx.new(|cx| {
            TableState::new(
                ResultGrid::new(Source::Synthetic { rows, cols }, grid_width(window, cx, false)),
                window,
                cx,
            )
        });
        let h_scrollbar = cx.new(|cx| GridScrollbar::horizontal(table.clone(), cx));
        let v_scrollbar = cx.new(|cx| GridScrollbar::vertical(table.clone(), cx));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar resultado…"));
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("buscar texto…"));
        let col_filter_val = cx.new(|cx| InputState::new(window, cx).placeholder("valor…"));
        let col_filter_end = cx.new(|cx| InputState::new(window, cx).placeholder("até…"));
        self.output = Output::Grid(Box::new(GridOutput {
            origin: self.connection.read(cx).info.clone(),
            origin_alias: None,
            raw: String::new(),
            table: table.clone(),
            h_scrollbar,
            v_scrollbar,
            filter,
            sql: "grade sintética".into(),
            statement_result: 0,
            base_sql: String::new(),
            base_source: String::new(),
            tail: format!(" × {cols} colunas").into(),
            warn: None,
            find_open: false,
            find_input,
            col_filter_open: None,
            col_filter_op: mygui_core::column_filter::FilterOp::Eq,
            col_filter_val,
            col_filter_end,
            quando: crate::window::history::now_ms(),
        }));
        cx.notify();
        table
    }
}

/// Inicia o cancelamento quando a aba está executando e ainda não entrou em `cancelling`.
/// Chamadas repetidas enquanto `cancelling == true` são ignoradas para evitar abrir múltiplas
/// conexões `KILL QUERY` concorrentes ao segurar ou apertar `Esc` várias vezes.
fn begin_cancel(output: &mut Output, runner: &Runner) -> Option<(Instant, CancelAction)> {
    let Output::Running { started, cancelling, .. } = output else {
        return None;
    };
    if *cancelling {
        return None;
    }
    *cancelling = true;
    Some((*started, runner.request_cancel()))
}

/// Com parâmetros, a mensagem de erro não vai ao histórico: o servidor pode citar os valores digitados
/// de formas que não se reconhecem no texto (aspas dobradas, hexadecimal, cortados). O histórico
/// guarda uma frase fixa; a mensagem completa continua na tela.
fn history_error(outcome: mygui_core::history::Outcome, holds_values: bool) -> mygui_core::history::Outcome {
    match outcome {
        mygui_core::history::Outcome::Error(_) if holds_values => {
            mygui_core::history::Outcome::Error("Erro numa consulta com parâmetros (detalhes só na tela)".into())
        }
        other => other,
    }
}

/// O que vai para o histórico ao terminar: duração e linhas (as do último conjunto com colunas ou,
/// sem nenhum, as afetadas) ou a mensagem de erro. Cancelada não conta.
fn history_outcome(answer: &DbResult<Answer>, ms: f64) -> Option<mygui_core::history::Outcome> {
    use mygui_core::history::Outcome;
    let ms = ms.max(0.0).round() as u64;
    Some(match answer {
        Err(mygui_db::DbError::Cancelled) => return None,
        Err(e) => Outcome::Error(e.to_string()),
        Ok(Answer::Sets(sets, _)) => {
            let rows = match sets.iter().rfind(|s| !s.columns.is_empty()) {
                Some(set) => set.rows.len() as u64,
                None => sets.iter().map(|s| s.affected).sum(),
            };
            Outcome::Ok { ms, rows: Some(rows) }
        }
        Ok(Answer::Plan(_)) => Outcome::Ok { ms, rows: None },
        Ok(_) => return None,
    })
}

/// Começo de rotina, `BEGIN` ou `DELIMITER`: o formatador não mexe nesses trechos (`formatSql` da v1,
/// com o mesmo `\b` em ASCII).
fn rotina_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^\s*(?:delimiter(?-u:\b)|begin(?-u:\b)|create\s+(?:or\s+replace\s+)?(?:definer\s*=\s*\S+\s+)?(?:aggregate\s+)?(?:procedure|function|trigger|event)(?-u:\b))",
        )
        .expect("regex das rotinas")
    })
}

/// O trecho a formatar e o texto novo, como o Ctrl+Shift+F da v1. Com seleção, ela; sem seleção, a
/// instrução sob o cursor (a mesma de Executar). `Ok(None)` se já está formatado; `Err` com o aviso
/// que a v1 mostra quando não dá para formatar.
fn format_edit(
    text: &str,
    selection: std::ops::Range<usize>,
) -> Result<Option<(std::ops::Range<usize>, String)>, String> {
    let range = if selection.is_empty() {
        match Document::new(text).statement_at(selection.start).map_err(|e| e.0)? {
            None => return Err("Nenhuma consulta para formatar".into()),
            Some(s) if s.delimiter != ";" => {
                return Err("Formatação não disponível em blocos com DELIMITER".into());
            }
            Some(s) => s.from..s.body_end,
        }
    } else {
        selection
    };
    let src = &text[range.clone()];
    if rotina_re().is_match(src) {
        return Err("Formatação não disponível para procedures, funções, triggers e eventos".into());
    }
    let lead = &src[..src.len() - src.trim_start().len()];
    let tail = &src[src.trim_end().len()..];
    let out = format_sql(src);
    let out = out.trim();
    if out.is_empty() {
        return Ok(None);
    }
    let formatted = format!("{lead}{out}{tail}");
    Ok((formatted != src).then_some((range, formatted)))
}

/// Título da aba como na v1.
fn title_of(sql: &str) -> SharedString {
    let flat = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = flat.chars().take(28).collect();
    if title.is_empty() { "consulta".into() } else { title.into() }
}

impl Render for Tab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        // a largura muda com a janela, a lateral e o painel: a grade se redimensiona
        if let Output::Grid(g) = &self.output {
            let width = grid_width(window, cx, self.inspector.is_some() || self.record.is_some());
            let table = g.table.clone();
            table.update(cx, |t, cx| {
                if t.delegate_mut().fit(width) {
                    t.refresh(cx);
                }
            });
        }
        // `#ed:focus-within` da v1: contorno azul de 2 px por dentro
        let focused = self.editor.focus_handle(cx).contains_focused(window, cx);
        let mut extras = Extras::default();
        if let Output::Grid(g) = &self.output {
            extras.actions = Some(self.edit_actions(g, &p, cx));
            extras.subbar = self.grid_subbar(g, &p, cx);
            extras.notice = self.edit_notice(g, &p, cx);
            extras.body = self.vertical_view(g, &p, cx);
            extras.side = self.render_inspector(&p, cx).or_else(|| self.render_record(&p, cx));
            extras.statusbar = self.grid_statusbar(g, &p, cx);
            let tab = cx.entity().downgrade();
            extras.area = Some(output::GridArea {
                bounds: self.grid_bounds.clone(),
                on_double_click: Rc::new(move |y, window, cx| {
                    _ = tab.update(cx, |t, cx| t.double_click_empty_area(y, window, cx));
                }),
            });
        }
        extras.back = self.can_go_back().then(|| {
            crate::widgets::button("go-back", &p)
                .py(px(3.))
                .px(px(10.))
                .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)))
                .child("← Voltar")
                .into_any_element()
        });
        if matches!(self.output, Output::Error(_)) {
            extras.actions = self.ai_button(&p, cx);
            extras.notice = self.ai_panel(&p, cx);
        }
        let protection = self.protection_bar(&p, cx);
        let result_tabs = (!self.show_query_map).then(|| self.render_result_tabs(&p, cx)).flatten();
        let body = self
            .render_query_map(&p, cx)
            .or_else(|| self.render_chart(&p, cx))
            .unwrap_or_else(|| self.output.render(extras, &p, cx));
        let map_controls = self.query_map_controls(&p, cx);
        let ring = if self.syntax_error.is_some() {
            p.err
        } else if focused {
            p.acc
        } else {
            transparent_black()
        };
        div()
            .key_context("Tab")
            .on_action(cx.listener(|this, _: &RunStatement, window, cx| this.run(false, window, cx)))
            .on_action(cx.listener(|this, _: &ExplainStatement, window, cx| this.run(true, window, cx)))
            .on_action(cx.listener(|this, _: &RunScript, window, cx| this.run_script(window, cx)))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| this.format_sql(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleComment, window, cx| this.toggle_comment(window, cx)))
            .on_action(cx.listener(|this, _: &CancelRun, window, cx| this.cancel(window, cx)))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| this.go_back(window, cx)))
            .on_action(cx.listener(|this, _: &AddRow, window, cx| this.add_row(window, cx)))
            .on_action(cx.listener(|this, _: &SaveEdits, window, cx| this.save_edits(window, cx)))
            .on_action(cx.listener(|this, _: &AskAi, window, cx| this.open_gerar(window, cx)))
            // Ctrl+C e Delete só são da grade quando ela tem o foco; no editor valem as teclas dele
            .on_action(cx.listener(|this, _: &CopyCell, window, cx| {
                if this.grid_focused(window, cx) {
                    this.copy_cell(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteRow, window, cx| {
                if this.grid_focused(window, cx) {
                    this.delete_row(cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &FindInGrid, window, cx| {
                if this.editor.focus_handle(cx).contains_focused(window, cx) || this.grid().is_none() {
                    cx.propagate();
                } else {
                    this.open_grid_find(window, cx);
                }
            }))
            // setas e Tab na grade: antes das teclas da própria tabela, que só selecionam a linha
            .capture_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let m = e.keystroke.modifiers;
                if m.control || m.platform || m.alt || !this.grid_focused(window, cx) {
                    return;
                }
                if let Some(step) = Step::from_key(&e.keystroke.key) {
                    cx.stop_propagation();
                    if m.shift {
                        this.extend_grid_selection(step, cx);
                    } else {
                        this.move_grid_cursor(step, cx);
                    }
                } else if e.keystroke.key == "tab" && this.tab_in_new_row(!m.shift, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "space" && !e.keystroke.modifiers.modified() && this.grid_focused(window, cx) {
                    cx.stop_propagation();
                    this.toggle_inspector(window, cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .children(protection)
            .children(self.transfer_status(&p, cx))
            .children(self.barra_do_arquivo(&p, cx))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("tab-split")
                        .with_state(&self.editor_split)
                        .child(
                            resizable_panel().size(px(150.)).size_range(px(56.)..px(4000.)).child(
                                completion_keys(div(), &self.editor)
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .bg(p.bg)
                                    .border_2()
                                    .border_color(ring)
                                    .font_family(Palette::mono(cx))
                                    .text_size(px(13.))
                                    .line_height(px(19.5))
                                    .relative()
                                    // a barra do pedido (Ctrl+I) tem a própria linha; o editor fica com o resto
                                    .children(self.assist_bar(&p, cx))
                                    .children(self.pergunta_bar(&p, cx))
                                    .child(
                                        div()
                                            .relative()
                                            .flex_1()
                                            .min_h_0()
                                            .w_full()
                                            .child(Editor::new(&self.editor).h(relative(1.)).bordered(false))
                                            .children(self.syntax_error.clone().map(|e| {
                                                div()
                                                    .absolute()
                                                    .bottom_0()
                                                    .left_0()
                                                    .right_0()
                                                    .px(px(10.))
                                                    .py(px(3.))
                                                    .bg(p.bg2)
                                                    .border_t_1()
                                                    .border_color(p.err)
                                                    .text_color(p.err)
                                                    .text_size(px(12.5))
                                                    .font_family(Palette::ui(cx))
                                                    .child(format!("⚠ {e}"))
                                            })),
                                    ),
                            ),
                        )
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .child(map_controls)
                                    .children(self.assist_panel(&p, cx))
                                    .child(
                                        div().flex_1().min_h_0().child(match result_tabs {
                                            None => div().size_full().bg(p.bg).text_color(p.fg).child(body),
                                            Some(bar) => div()
                                                .size_full()
                                                .flex()
                                                .flex_col()
                                                .bg(p.bg)
                                                .text_color(p.fg)
                                                .child(bar)
                                                .child(div().flex_1().min_h_0().child(body)),
                                        }),
                                    ),
                            ),
                        ),
                ),
            )
            .children(self.render_toast(&p))
    }
}

/// Largura da área da grade: a janela menos a sombra da borda (Linux), a lateral e a
/// barra de rolagem.
fn grid_width(window: &Window, cx: &App, inspector: bool) -> f32 {
    let shadow = window.client_inset().map_or(0.0, f32::from) * 2.0;
    let sidebar = crate::window::sidebar_extent(cx);
    let panel = if inspector { 460.0 } else { 0.0 };
    f32::from(window.viewport_size().width) - shadow - sidebar - panel - 18.0
}

impl EventEmitter<TabEvent> for Tab {}

/// O recado de escrita recusada numa conexão somente leitura.
pub(super) fn read_only_message(alias: &str) -> String {
    format!(
        "A conexão “{alias}” está em somente leitura: o comando altera dados ou estrutura e não foi enviado ao \
         servidor. Para escrever, desmarque “Somente leitura” em Editar conexão."
    )
}

/// Apoio dos testes que leem a casa do app (`state.json`, `~/.myclirc`, log): o processo filho com `HOME`
/// temporário, o servidor falso da IA e os textos sintéticos. Compartilhado pelos testes de IA da aba e da janela.
#[cfg(test)]
pub(crate) mod teste_casa {
    use std::path::{Path, PathBuf};

    use mygui_ai::{AiSettings, ProviderChoice};

    use crate::window::AiRuntime;

    /// Marca do processo filho: com ela, o teste faz o trabalho; sem ela, reexecuta o teste com a casa temporária.
    pub(crate) const CASA_DO_FILHO: &str = "MYGUI_TESTE_CASA_DO_FILHO";
    /// Textos sintéticos da pergunta, da linha e da resposta: nenhum pode acabar num arquivo da casa.
    pub(crate) const PERGUNTA_SENTINELA: &str = "PERGUNTA-SENTINELA-7731";
    pub(crate) const LINHA_SENTINELA: &str = "LINHA-SENTINELA-4412";
    pub(crate) const RESPOSTA_SENTINELA: &str = "RESPOSTA-SENTINELA-9051";
    /// A resposta da IA no formato SSE que o Ollama e as APIs compatíveis com OpenAI usam.
    pub(crate) const RESPOSTA_SSE: &str =
        "data: {\"choices\":[{\"delta\":{\"content\":\"RESPOSTA-SENTINELA-9051\"}}]}\n\ndata: [DONE]\n\n";

    /// Os testes que leem `state.json`, `~/.myclirc` ou o log do app rodam com a casa do app temporária:
    /// no processo do teste (sem a marca), reexecuta só este teste (`caminho_do_teste`, o nome completo do
    /// módulo, como o libtest o lista) num filho com `HOME` e `USERPROFILE` numa pasta temporária, e devolve
    /// `None` (o pai acaba aqui). No filho, com a marca, devolve a pasta. Assim nada lê nem grava os
    /// arquivos desta máquina.
    pub(crate) fn em_casa_temporaria(caminho_do_teste: &str) -> Option<PathBuf> {
        if let Some(casa) = std::env::var_os(CASA_DO_FILHO) {
            return Some(PathBuf::from(casa));
        }
        let nome = caminho_do_teste.rsplit("::").next().unwrap_or(caminho_do_teste);
        let casa = std::env::temp_dir().join(format!("mygui-ui-casa-{}-{nome}", std::process::id()));
        _ = std::fs::remove_dir_all(&casa);
        std::fs::create_dir_all(&casa).unwrap();
        let saida = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", caminho_do_teste, "--test-threads=1"])
            .env_clear()
            .env("HOME", &casa)
            .env("USERPROFILE", &casa)
            .env(CASA_DO_FILHO, &casa)
            .output()
            .unwrap();
        let texto = format!("{}{}", String::from_utf8_lossy(&saida.stdout), String::from_utf8_lossy(&saida.stderr));
        assert!(saida.status.success() && texto.contains("1 passed"), "o teste filho falhou:\n{texto}");
        _ = std::fs::remove_dir_all(&casa);
        None
    }

    /// Os arquivos de `dir` (em todos os níveis) que contêm algum dos `textos`, com o texto achado.
    pub(crate) fn achados_em(dir: &Path, textos: &[&str]) -> Vec<(PathBuf, String)> {
        let mut out = Vec::new();
        let Ok(entradas) = std::fs::read_dir(dir) else { return out };
        for entrada in entradas.flatten() {
            let caminho = entrada.path();
            if caminho.is_dir() {
                out.extend(achados_em(&caminho, textos));
                continue;
            }
            let Ok(bytes) = std::fs::read(&caminho) else { continue };
            let texto = String::from_utf8_lossy(&bytes);
            out.extend(textos.iter().filter(|t| texto.contains(*t)).map(|t| (caminho.clone(), t.to_string())));
        }
        out
    }

    /// Servidor HTTP falso: guarda o corpo da primeira requisição e responde `resposta` (SSE). Dados sintéticos.
    pub(crate) fn servidor_que_grava(resposta: &'static str) -> (String, std::sync::mpsc::Receiver<Vec<u8>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/chat", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = listener.accept() else { return };
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut corpo = vec![0; len];
            if reader.read_exact(&mut corpo).is_ok() {
                let _ = tx.send(corpo);
            }
            let cabecalho = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                resposta.len()
            );
            let _ = s.write_all(cabecalho.as_bytes());
            let _ = s.write_all(resposta.as_bytes());
        });
        (url, rx)
    }

    /// O assistente ligado com o Ollama apontado para `url` (o servidor falso). Chamar depois de montar a
    /// janela: a janela de teste zera o `AiRuntime`.
    pub(crate) fn liga_ia_em(cx: &mut gpui_kit::TestAppContext, url: &str) {
        cx.update(|cx| {
            cx.set_global(AiRuntime {
                ui: Some(AiSettings {
                    provider: ProviderChoice::Ollama,
                    model: "modelo-teste".into(),
                    url: url.into(),
                    ..Default::default()
                }),
                ui_session_override: true,
                ..Default::default()
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::fold_ranges;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, Bounds, KeyContext, Keymap, Keystroke, Pixels, TestAppContext, WindowBounds, WindowOptions,
        point, size,
    };
    use mygui_core::sql::MAX_AUTO_SQL;

    struct TestTabs {
        tabs: [Entity<Tab>; 2],
        active: usize,
    }

    impl Render for TestTabs {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.tabs[self.active].clone())
        }
    }

    #[gpui_kit::test]
    fn editor_height_survives_switching_tabs(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@localhost").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| TestTabs {
                    tabs: ["SELECT 1", "SELECT 2"].map(|sql| cx.new(|cx| Tab::new(sql, &connection, window, cx))),
                    active: 0,
                })
            })
            .unwrap()
        });

        let select = |index, cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.active = index;
                    cx.notify();
                });
                window.render_frame(cx);
                window.render_frame(cx);
                let editor = view.read(cx).tabs[index].read(cx).editor.entity_id();
                window.find(("input", editor)).bounds().size.height
            })
            .unwrap()
        };
        let resize = |delta: Pixels, cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                let handle = window.find(("resizable-handle", 0usize)).bounds().center();
                window.drag(handle, point(handle.x, handle.y + delta), cx);
            })
            .unwrap();
        };

        let initial = select(0, cx);
        resize(px(100.), cx);
        let first = select(0, cx);
        assert!(first > initial);
        assert_eq!(select(1, cx), initial);
        resize(px(-55.), cx);
        let second = select(1, cx);
        assert!(second < initial);

        assert_eq!(select(0, cx), first);
        assert_eq!(select(1, cx), second);
    }

    #[test]
    fn historico_recebe_linhas_duracao_ou_erro() {
        use mygui_core::history::Outcome;
        use mygui_db::{DbError, ResultSet};
        use runner::Editable;
        let set = |cols: usize, rows: usize, affected| ResultSet {
            columns: vec!["c".into(); cols],
            rows: (0..rows).map(|_| Default::default()).collect(),
            affected,
            ..Default::default()
        };
        let sets = |v| Ok(Answer::Sets(v, Editable::default()));
        assert_eq!(
            history_outcome(&sets(vec![set(1, 2, 0), set(1, 5, 0)]), 12.4),
            Some(Outcome::Ok { ms: 12, rows: Some(5) }),
            "linhas do último conjunto com colunas"
        );
        assert_eq!(
            history_outcome(&sets(vec![set(0, 0, 3), set(0, 0, 4)]), 1.0),
            Some(Outcome::Ok { ms: 1, rows: Some(7) }),
            "sem colunas: as afetadas"
        );
        assert_eq!(history_outcome(&Err(DbError::Cancelled), 5.0), None, "cancelada não conta");
        assert_eq!(
            history_outcome(&Err(DbError::EmptyPlan), 5.0),
            Some(Outcome::Error(DbError::EmptyPlan.to_string()))
        );
    }

    #[gpui_kit::test]
    fn parametros_cancelados_nao_executam_nada(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        // conexão que nunca conecta (porta 1): se a consulta saísse, a aba mostraria erro de conexão
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@127.0.0.1:1/demo").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new("SELECT 1", &connection, window, cx))
            })
            .unwrap()
        });
        let sql = "SELECT * FROM t WHERE id = :id";
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.execute(sql.into(), false, window, cx));
        })
        .unwrap();
        let (running, empty, source) = cx.update(|cx| {
            let t = tab.read(cx);
            (t.is_running(), matches!(t.output, Output::Empty), t.last_source.clone())
        });
        assert!(!running && empty && source.is_empty(), "o formulário abre antes de qualquer envio");

        // Cancelar (ou Esc) só fecha o diálogo: nada vai ao servidor nem ao histórico
        cx.update_window(handle, |_, window, cx| window.close_dialog(cx)).unwrap();
        let (running, empty, source) = cx.update(|cx| {
            let t = tab.read(cx);
            (t.is_running(), matches!(t.output, Output::Empty), t.last_source.clone())
        });
        assert!(!running && empty && source.is_empty(), "cancelar não executa");
    }

    #[gpui_kit::test]
    fn seguir_fk_com_valor_de_barra_executa_sem_formulario(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        // conexão que nunca conecta (porta 1): a execução começa, e a aba registra o texto enviado
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@127.0.0.1:1/demo").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new("SELECT 1", &connection, window, cx))
            })
            .unwrap()
        });
        // o ↗ monta o SQL com o valor já em literal: a barra e `:x ?` são texto, não parâmetro
        let fk = mygui_db::ForeignKey {
            name: "fk_pais".into(),
            columns: vec!["pais".into()],
            ref_db: "demo".into(),
            ref_table: "paises".into(),
            ref_columns: vec!["codigo".into()],
            on_delete: "RESTRICT".into(),
            on_update: "RESTRICT".into(),
            kind: mygui_db::LinkKind::Declared,
        };
        let sql = fk.lookup_sql(&[("a\\'b :x ?", false)]).unwrap();
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.follow(sql.clone(), false, window, cx));
        })
        .unwrap();
        let source = cx.update(|cx| tab.read(cx).last_source.clone());
        assert_eq!(source, sql.trim_end_matches(';'), "o ↗ não abre formulário nem recusa o SQL");
    }

    #[gpui_kit::test]
    fn somente_leitura_recusa_o_sql_ja_substituido(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@127.0.0.1:1/demo").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new("UPDATE t SET a = 1 WHERE id = 1", &connection, window, cx))
            })
            .unwrap()
        });
        let connection = cx.update(|cx| tab.read(cx).connection().clone());
        cx.update(|cx| connection.update(cx, |c, _| c.read_only = true));
        let prepared = Prepared {
            sql: "UPDATE t SET a = 'x' WHERE id = 1".into(),
            source: "UPDATE t SET a = :v WHERE id = 1".into(),
        };
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.execute_prepared(prepared, false, window, cx));
        })
        .unwrap();
        let (running, error, source) = cx.update(|cx| {
            let t = tab.read(cx);
            (t.is_running(), matches!(t.output, Output::Error(_)), t.last_source.clone())
        });
        assert!(!running && error, "a proteção recusa a escrita do SQL que iria ao servidor");
        assert!(source.is_empty(), "a recusa não chega a registrar a execução");
    }

    /// Uma aba numa janela, com a conexão só de leitura: uma escrita é recusada antes de ir ao servidor.
    fn aba_so_leitura(cx: &mut TestAppContext, sql: &str) -> (AnyWindowHandle, Entity<Tab>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let sql = sql.to_string();
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@127.0.0.1:1/demo").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                connection.update(cx, |c, _| c.read_only = true);
                cx.new(|cx| Tab::new(&sql, &connection, window, cx))
            })
            .unwrap()
        });
        (handle, tab)
    }

    /// Executa `sql` pela aba, que abre o formulário, e deixa a janela desenhar o diálogo.
    fn pede_parametros(cx: &mut TestAppContext, handle: AnyWindowHandle, tab: &Entity<Tab>, sql: &str) {
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.execute(sql.into(), false, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn parametros_enter_confirma_o_formulario(cx: &mut TestAppContext) {
        let sql = "UPDATE t SET a = :v WHERE id = 1";
        let (handle, tab) = aba_so_leitura(cx, sql);
        pede_parametros(cx, handle, &tab, sql);
        cx.simulate_input(handle, "7");
        cx.simulate_keystrokes(handle, "enter");
        let (running, error, remembered) = cx.update(|cx| {
            let t = tab.read(cx);
            let value = cx.try_global::<params::Remembered>().and_then(|m| m.0.get("v").cloned());
            (t.is_running(), matches!(t.output, Output::Error(_)), value)
        });
        assert_eq!(remembered, Some(mygui_core::sql::ParamValue::Text("7".into())), "Enter confirma e lembra o valor");
        assert!(!running && error, "depois do Enter a consulta segue e a leitura recusa a escrita");
    }

    #[gpui_kit::test]
    fn parametros_esc_fecha_sem_executar(cx: &mut TestAppContext) {
        let sql = "UPDATE t SET a = :v WHERE id = 1";
        let (handle, tab) = aba_so_leitura(cx, sql);
        pede_parametros(cx, handle, &tab, sql);
        cx.simulate_input(handle, "7");
        cx.simulate_keystrokes(handle, "escape");
        // se o diálogo ainda estivesse aberto, este Enter o confirmaria (e a leitura recusaria a escrita)
        cx.simulate_keystrokes(handle, "enter");
        let (running, empty, remembered) = cx.update(|cx| {
            let t = tab.read(cx);
            let value = cx.try_global::<params::Remembered>().and_then(|m| m.0.get("v").cloned());
            (t.is_running(), matches!(t.output, Output::Empty), value)
        });
        assert!(!running && empty, "Esc fecha o diálogo sem executar nada");
        assert!(remembered.is_none(), "Esc não lembra os valores");
    }

    #[gpui_kit::test]
    fn parametros_null_sem_campo_de_texto_mantem_o_teclado(cx: &mut TestAppContext) {
        let sql = "UPDATE t SET a = :v WHERE id = 1";
        let (handle, tab) = aba_so_leitura(cx, sql);
        // o valor lembrado é NULL: o campo não tem `Input` na tela, então o foco vai ao formulário
        cx.update(|cx| {
            let memory = params::Remembered(std::collections::BTreeMap::from([(
                "v".to_string(),
                mygui_core::sql::ParamValue::Null,
            )]));
            cx.set_global(memory);
        });
        pede_parametros(cx, handle, &tab, sql);
        cx.simulate_keystrokes(handle, "enter");
        let (running, error) = cx.update(|cx| {
            let t = tab.read(cx);
            (t.is_running(), matches!(t.output, Output::Error(_)))
        });
        assert!(!running && error, "Enter chega ao diálogo mesmo sem campo de texto focado");
    }

    #[gpui_kit::test]
    fn parametros_tab_vai_ao_campo_seguinte(cx: &mut TestAppContext) {
        let sql = "UPDATE t SET a = :a, b = :b WHERE id = 1";
        let (handle, tab) = aba_so_leitura(cx, sql);
        pede_parametros(cx, handle, &tab, sql);
        cx.simulate_input(handle, "1");
        cx.simulate_keystrokes(handle, "tab");
        cx.simulate_input(handle, "x");
        cx.simulate_keystrokes(handle, "enter");
        let (a, b) = cx.update(|cx| {
            let memory = cx.try_global::<params::Remembered>();
            (memory.and_then(|m| m.0.get("a").cloned()), memory.and_then(|m| m.0.get("b").cloned()))
        });
        assert_eq!(
            a,
            Some(mygui_core::sql::ParamValue::Text("1".into())),
            "o primeiro campo recebe o que foi digitado antes do Tab"
        );
        assert_eq!(b, Some(mygui_core::sql::ParamValue::Text("x".into())), "o Tab leva o foco ao segundo campo");
    }

    /// Foca o botão do tipo pelo Tab a partir do primeiro campo de texto.
    fn foca_botao_do_tipo(cx: &mut TestAppContext, handle: AnyWindowHandle) {
        cx.simulate_keystrokes(handle, "tab");
        let focused = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.find(("param-kind", 0usize)).focused()
            })
            .unwrap();
        assert_eq!(focused, Some(true), "o botão de tipo recebe o foco pelo Tab");
    }

    #[gpui_kit::test]
    fn parametros_botao_de_tipo_muda_com_espaco(cx: &mut TestAppContext) {
        let sql = "UPDATE t SET a = :v WHERE id = 1";
        let (handle, tab) = aba_so_leitura(cx, sql);
        pede_parametros(cx, handle, &tab, sql);
        foca_botao_do_tipo(cx, handle);
        cx.simulate_keystrokes(handle, "space");
        cx.simulate_keystrokes(handle, "shift-tab");
        cx.simulate_input(handle, "7");
        cx.simulate_keystrokes(handle, "enter");
        let (value, running, error) = cx.update(|cx| {
            let t = tab.read(cx);
            let value = cx.try_global::<params::Remembered>().and_then(|m| m.0.get("v").cloned());
            (value, t.is_running(), matches!(t.output, Output::Error(_)))
        });
        assert_eq!(
            value,
            Some(mygui_core::sql::ParamValue::Number("7".into())),
            "Espaço no botão de tipo troca texto por número"
        );
        assert!(!running && error, "depois o Enter no campo confirma e a leitura recusa a escrita");
    }

    #[gpui_kit::test]
    fn parametros_botao_de_tipo_muda_com_enter_sem_enviar(cx: &mut TestAppContext) {
        let sql = "UPDATE t SET a = :v WHERE id = 1";
        let (handle, tab) = aba_so_leitura(cx, sql);
        pede_parametros(cx, handle, &tab, sql);
        foca_botao_do_tipo(cx, handle);
        cx.simulate_keystrokes(handle, "enter");
        let (focused, empty, remembered) = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let focused = window.find(("param-kind", 0usize)).focused();
                let t = tab.read(cx);
                let remembered = cx.try_global::<params::Remembered>().is_some();
                (focused, matches!(t.output, Output::Empty), remembered)
            })
            .unwrap();
        assert_eq!(focused, Some(true), "o foco fica no botão e continua visível");
        assert!(empty && !remembered, "Enter no botão não envia nem lembra o formulário");

        // o tipo mudou para Número: o campo recebe 7 e o envio seguinte vai como número
        cx.simulate_keystrokes(handle, "shift-tab");
        cx.simulate_input(handle, "7");
        cx.simulate_keystrokes(handle, "enter");
        let value = cx.update(|cx| cx.try_global::<params::Remembered>().and_then(|m| m.0.get("v").cloned()));
        assert_eq!(value, Some(mygui_core::sql::ParamValue::Number("7".into())));
    }

    /// A recusa de comentário perigoso com parâmetro mostra o erro, não abre o formulário nem executa.
    fn confere_recusa_de_diretiva(cx: &mut TestAppContext, handle: AnyWindowHandle, tab: &Entity<Tab>) {
        let (error, running, source, form) = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let t = tab.read(cx);
                let error = match &t.output {
                    Output::Error(e) => e.to_string(),
                    _ => String::new(),
                };
                (error, t.is_running(), t.last_source.clone(), window.try_find("param-form").is_some())
            })
            .unwrap();
        assert!(error.to_lowercase().contains("comentário"), "mensagem clara: {error:?}");
        assert!(!running, "nada foi executado");
        assert!(source.is_empty(), "nada foi registrado como executado");
        assert!(!form, "o formulário não abre");
    }

    #[gpui_kit::test]
    fn parametros_com_comentario_perigoso_recusam_no_executar_e_no_ctrl_e(cx: &mut TestAppContext) {
        let sql = "UPDATE t SET a = :x WHERE (/*! '*/' ':x' */)";
        let (handle, tab) = aba_so_leitura(cx, sql);
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.execute(sql.into(), false, window, cx));
        })
        .unwrap();
        confere_recusa_de_diretiva(cx, handle, &tab);

        // Ctrl+E (plano) usa o mesmo caminho
        let (handle_e, tab_e) = aba_so_leitura(cx, sql);
        cx.update_window(handle_e, |_, window, cx| {
            tab_e.update(cx, |t, cx| t.run(true, window, cx));
        })
        .unwrap();
        confere_recusa_de_diretiva(cx, handle_e, &tab_e);
    }

    #[gpui_kit::test]
    fn parametros_com_comentario_perigoso_recusam_no_script_inteiro(cx: &mut TestAppContext) {
        let sql = "UPDATE t SET a = :x WHERE (/*! '*/' ':x' */);\nSELECT 1";
        let (handle, tab) = aba_so_leitura(cx, sql);
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.run_script(window, cx));
        })
        .unwrap();
        confere_recusa_de_diretiva(cx, handle, &tab);
    }

    #[test]
    fn erro_do_historico_nao_leva_os_valores_digitados() {
        use mygui_core::history::Outcome;
        // o servidor pode citar o valor de formas que um replace no texto não pega (aspas dobradas,
        // hexadecimal, zeros à esquerda cortados): por isso o histórico recebe uma frase fixa
        let message = "Duplicate entry 'O''Brien' for key 'nome' near X'4F5C42'";
        let with_params = history_error(Outcome::Error(message.into()), true);
        assert_eq!(with_params, Outcome::Error("Erro numa consulta com parâmetros (detalhes só na tela)".into()));
        assert_eq!(history_error(Outcome::Error(message.into()), false), Outcome::Error(message.into()));
        let ok = Outcome::Ok { ms: 3, rows: Some(1) };
        assert_eq!(history_error(ok.clone(), true), ok);
    }

    #[test]
    fn ctrl_space_dispatches_show_completions_only_in_editor() {
        let keymap = Keymap::new(key_bindings());
        let stroke = [Keystroke::parse("ctrl-space").expect("ctrl-space válido")];

        let editor_ctx = [KeyContext::parse("Input mode=editor").expect("contexto do editor")];
        let (matched, _) = keymap.bindings_for_input(&stroke, &editor_ctx);
        assert!(matched.iter().any(|b| b.action().partial_eq(&ShowCompletions)));

        let plain_input_ctx = [KeyContext::parse("Input").expect("contexto de input simples")];
        let (matched, _) = keymap.bindings_for_input(&stroke, &plain_input_ctx);
        assert!(matched.is_empty());
    }

    #[test]
    fn ctrl_shift_f_formata_no_editor_e_na_aba() {
        let keymap = Keymap::new(key_bindings());
        let stroke = [Keystroke::parse("ctrl-shift-f").expect("ctrl-shift-f válido")];
        for ctx in ["Input mode=editor", "Tab"] {
            let ctx = [KeyContext::parse(ctx).expect("contexto")];
            let (matched, _) = keymap.bindings_for_input(&stroke, &ctx);
            assert!(matched.iter().any(|b| b.action().partial_eq(&FormatSql)), "{ctx:?}");
        }
    }

    #[test]
    fn ctrl_barra_comenta_so_no_editor() {
        let keymap = Keymap::new(key_bindings());
        let stroke = [Keystroke::parse("ctrl-/").expect("ctrl-/ válido")];
        let editor = [KeyContext::parse("Input mode=editor").expect("contexto do editor")];
        let (matched, _) = keymap.bindings_for_input(&stroke, &editor);
        assert!(matched.iter().any(|b| b.action().partial_eq(&ToggleComment)));
        let input = [KeyContext::parse("Input").expect("contexto de input simples")];
        assert!(keymap.bindings_for_input(&stroke, &input).0.is_empty());
    }

    #[test]
    fn ctrl_i_gera_sql_so_no_editor_e_esc_fecha_o_campo_de_pedido() {
        let keymap = Keymap::new(key_bindings());
        let stroke = [Keystroke::parse("ctrl-i").expect("ctrl-i válido")];
        let editor = [KeyContext::parse("Input mode=editor").expect("contexto do editor")];
        let (matched, _) = keymap.bindings_for_input(&stroke, &editor);
        assert!(matched.iter().any(|b| b.action().partial_eq(&AskAi)));
        // no campo de pedido, Ctrl+I não reabre o campo
        let input = [KeyContext::parse("Input").expect("contexto de input simples")];
        assert!(keymap.bindings_for_input(&stroke, &input).0.is_empty());

        // Esc com o foco no campo de pedido (contexto AssistPedido acima do Input) fecha o campo
        let esc = [Keystroke::parse("escape").expect("escape válido")];
        let campo =
            [KeyContext::parse("AssistPedido").expect("contexto"), KeyContext::parse("Input").expect("contexto")];
        let (matched, _) = keymap.bindings_for_input(&esc, &campo);
        assert!(matched.iter().any(|b| b.action().partial_eq(&FecharPedido)));
    }

    #[test]
    fn ctrl_shift_enter_executa_o_script_no_editor_e_na_aba() {
        let keymap = Keymap::new(key_bindings());
        let stroke = [Keystroke::parse("ctrl-shift-enter").expect("ctrl-shift-enter válido")];
        for ctx in ["Input mode=editor", "Tab"] {
            let ctx = [KeyContext::parse(ctx).expect("contexto")];
            let (matched, _) = keymap.bindings_for_input(&stroke, &ctx);
            assert!(matched.iter().any(|b| b.action().partial_eq(&RunScript)), "{ctx:?}");
        }
    }

    #[test]
    fn formata_so_a_instrucao_sob_o_cursor_ou_a_selecao() {
        let text = "select a,b from t;\nselect 1";
        // sem seleção: a instrução do cursor, sem o `;`; a outra fica como está
        let (range, out) = format_edit(text, 3..3).expect("sem aviso").expect("muda");
        assert_eq!(range, 0..17);
        assert_eq!(out, format_sql("select a,b from t"));
        // cursor no fim do documento: a segunda instrução
        let fim = text.len();
        let (range, _) = format_edit(text, fim..fim).expect("sem aviso").expect("muda");
        assert_eq!(&text[range], "select 1");
        // linha vazia entre duas instruções usa a anterior, como Executar
        let vazia = "select 1;\n\nselect 2";
        let (range, _) = format_edit(vazia, 10..10).expect("sem aviso").expect("muda");
        assert_eq!(&vazia[range], "select 1");
        // com seleção: só ela
        let (range, out) = format_edit(text, 0..18).expect("sem aviso").expect("muda");
        assert_eq!(range, 0..18);
        assert_eq!(out, format_sql(&text[..18]));
    }

    #[test]
    fn formatar_recusa_como_a_v1() {
        // bloco com DELIMITER não formata
        let bloco = "DELIMITER $$\nselect 1$$\nDELIMITER ;";
        assert_eq!(format_edit(bloco, 20..20), Err("Formatação não disponível em blocos com DELIMITER".into()));
        // rotina, BEGIN e DELIMITER não formatam nem com seleção
        let rotina = "create or replace procedure p() begin select 1; end";
        let aviso = "Formatação não disponível para procedures, funções, triggers e eventos";
        assert_eq!(format_edit(rotina, 0..rotina.len()), Err(aviso.into()));
        assert_eq!(format_edit("begin select 1; end", 0..19), Err(aviso.into()));
        assert_eq!(format_edit("DELIMITER //", 0..12), Err(aviso.into()));
        // `begins` é só uma palavra: formata
        assert_eq!(format_edit("begins 1", 0..8), Ok(None));
        // erro de parse aparece como aviso
        let erro = "SELECT 1\nDELIMITER $$\nSELECT 2$$";
        assert!(matches!(format_edit(erro, 0..0), Err(e) if e.contains("DELIMITER inválido")));
        // sem consulta sob o cursor
        assert_eq!(format_edit("  \n ", 0..0), Err("Nenhuma consulta para formatar".into()));
        // já formatado: nada a trocar
        let pronto = format!("{};", format_sql("select a,b from t"));
        assert_eq!(format_edit(&pronto, 0..0), Ok(None));
    }

    /// Uma aba com `sql`, sobre uma conexão que nunca conecta (porta 1): nada sai para o servidor.
    fn aba_de_teste(cx: &mut TestAppContext, sql: &str) -> (AnyWindowHandle, Entity<Tab>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@127.0.0.1:1/demo").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new(sql, &connection, window, cx))
            })
            .unwrap()
        })
    }

    /// Depois de uma troca do texto: um redesenho e um `notify` do editor (o que o mouse na margem
    /// provoca), e os recolhimentos que o editor está mostrando.
    fn setas_depois_do_redesenho(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        tab: &Entity<Tab>,
    ) -> Vec<FoldRange> {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            tab.read(cx).editor.clone().update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| tab.read(cx).editor.read(cx).fold_candidates().to_vec())
    }

    const DUAS_INSTRUCOES: &str = "select 1;\nselect\n  2\nfrom t;\nselect\n  3\nfrom u;\n";
    const OUTRAS_INSTRUCOES: &str = "select\n  4\nfrom v;\nselect 5;\nselect\n  6\nfrom w;\n";

    #[gpui_kit::test]
    fn set_sql_mantem_as_setas_depois_do_redesenho(cx: &mut TestAppContext) {
        let (handle, tab) = aba_de_teste(cx, "select 0");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.set_sql(DUAS_INSTRUCOES, window, cx));
        })
        .unwrap();
        let setas = setas_depois_do_redesenho(cx, handle, &tab);
        assert!(!setas.is_empty(), "o texto novo tem instruções de várias linhas");
        assert_eq!(setas, fold_ranges(DUAS_INSTRUCOES));

        // trocar de novo: as setas são as do texto novo, não as do anterior
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.set_sql(OUTRAS_INSTRUCOES, window, cx));
        })
        .unwrap();
        let setas = setas_depois_do_redesenho(cx, handle, &tab);
        assert_eq!(setas, fold_ranges(OUTRAS_INSTRUCOES));
    }

    #[gpui_kit::test]
    fn set_sql_and_run_mantem_as_setas_depois_do_redesenho(cx: &mut TestAppContext) {
        let (handle, tab) = aba_de_teste(cx, "select 0");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.set_sql_and_run(DUAS_INSTRUCOES, window, cx));
        })
        .unwrap();
        let setas = setas_depois_do_redesenho(cx, handle, &tab);
        assert!(!setas.is_empty());
        assert_eq!(setas, fold_ranges(DUAS_INSTRUCOES));
    }

    /// Recolher com o cursor no fim (numa linha que o recolhimento esconde) e digitar: a digitação
    /// abre o trecho, em vez de entrar numa linha que ninguém vê.
    #[gpui_kit::test]
    fn digitar_com_o_cursor_no_trecho_recolhido_abre_o_trecho(cx: &mut TestAppContext) {
        let (handle, tab) = aba_de_teste(cx, "select 0");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.set_sql("select\n  a\nfrom t;", window, cx));
        })
        .unwrap();
        setas_depois_do_redesenho(cx, handle, &tab);
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.editor.update(cx, |state, cx| {
                    let fim = state.value().len();
                    state.set_selected_range(fim..fim, cx);
                    assert!(state.set_folded(0, true, cx), "a seta da instrução recolhe");
                });
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        assert!(vcx.debug_bounds("fold-linha-0").is_some(), "recolhido: o … aparece");

        vcx.update(|window, cx| {
            let editor = tab.read(cx).editor.clone();
            editor.update(cx, |state, cx| state.focus(window, cx));
        });
        vcx.simulate_input("X");
        vcx.run_until_parked();
        vcx.update(|window, cx| window.render_frame(cx));
        let texto = vcx.update(|_, cx| tab.read(cx).editor.read(cx).value().to_string());
        assert_eq!(texto, "select\n  a\nfrom t;X");
        assert!(vcx.debug_bounds("fold-linha-0").is_none(), "digitar abriu o trecho: o … sumiu");
    }

    /// `Tab::new` registra o `…` da linha recolhida: a aba recolhida mostra o elemento.
    #[gpui_kit::test]
    fn aba_mostra_as_reticencias_na_linha_recolhida(cx: &mut TestAppContext) {
        let (handle, tab) = aba_de_teste(cx, "select\n  a,\n  b\nfrom t;\nselect 2;\n");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.editor.update(cx, |state, cx| state.set_folded(0, true, cx)));
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        assert!(vcx.debug_bounds("fold-linha-0").is_some(), "o … da linha recolhida");
    }

    #[gpui_kit::test]
    fn filtro_no_sql_mantem_as_setas_depois_do_redesenho(cx: &mut TestAppContext) {
        let (handle, tab) = aba_de_teste(cx, "select 0");
        // o botão "Aplicar ao SQL" troca o texto por `replace_all` (grid_controls::apply_grid_to_sql)
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.editor.update(cx, |e, cx| e.replace_all(DUAS_INSTRUCOES.to_string(), window, cx));
            });
        })
        .unwrap();
        let setas = setas_depois_do_redesenho(cx, handle, &tab);
        assert_eq!(setas, fold_ranges(DUAS_INSTRUCOES));
    }

    #[gpui_kit::test]
    fn set_sql_acima_do_limite_nao_deixa_setas(cx: &mut TestAppContext) {
        let (handle, tab) = aba_de_teste(cx, DUAS_INSTRUCOES);
        let grande = DUAS_INSTRUCOES.repeat(MAX_AUTO_SQL / DUAS_INSTRUCOES.len() + 1);
        assert!(grande.len() > MAX_AUTO_SQL);
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.set_sql(&grande, window, cx));
        })
        .unwrap();
        let setas = setas_depois_do_redesenho(cx, handle, &tab);
        assert!(setas.is_empty(), "acima de 300 mil caracteres não há análise: {setas:?}");
    }

    #[gpui_kit::test]
    fn ctrl_shift_f_formata_so_a_instrucao_e_ctrl_z_desfaz_de_uma_vez(cx: &mut TestAppContext) {
        let original = "select a,b from t;\nselect 1";
        let (handle, tab) = aba_de_teste(cx, original);
        // cursor na primeira instrução, Ctrl+Shift+F pelo caminho da aba
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.editor.update(cx, |state, cx| state.set_selected_range(3..3, cx));
                t.format_sql(window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (text, selected, cursor) = cx.read(|cx| {
            let state = tab.read(cx).editor.read(cx);
            (state.text().to_string(), state.selected_range(), state.cursor())
        });
        assert_eq!(text, format!("{};\nselect 1", format_sql("select a,b from t")));
        assert!(selected.is_empty());
        assert_eq!(cursor, 0, "o cursor vai ao começo da instrução");

        // Ctrl+Z uma vez volta ao texto original
        cx.update_window(handle, |_, window, cx| {
            let editor = tab.read(cx).editor.clone();
            editor.update(cx, |state, cx| state.focus(window, cx));
        })
        .unwrap();
        cx.simulate_keystrokes(handle, "ctrl-z");
        cx.run_until_parked();
        let text = cx.read(|cx| tab.read(cx).editor.read(cx).text().to_string());
        assert_eq!(text, original);
    }

    #[gpui_kit::test]
    fn acima_do_limite_o_aviso_some_e_o_executar_continua_certo(cx: &mut TestAppContext) {
        let limite = MAX_AUTO_SQL;
        let rotina = "CREATE PROCEDURE p() BEGIN\n  SELECT 1;\nEND;";
        let (handle, tab) = aba_de_teste(cx, "SELECT 1");
        // troca o texto como uma edição (`replace`, como digitar ou colar): ela dispara `Change` e a análise
        let definir = |texto: String, cursor: usize, cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                tab.update(cx, |t, cx| {
                    t.editor.update(cx, |state, cx| {
                        state.set_selected_range(0..state.value().len(), cx);
                        state.replace(texto, window, cx);
                        state.set_selected_range(cursor..cursor, cx);
                    });
                });
            })
            .unwrap();
            cx.run_until_parked();
        };
        // (aviso de erro, setas da especificação, Executar com o cursor)
        let estado = |cx: &mut TestAppContext| {
            cx.read(|cx| {
                let t = tab.read(cx);
                (t.syntax_error.clone(), t.spec_folds.len(), t.current_sql(cx))
            })
        };

        // abaixo do limite: a rotina sem DELIMITER avisa e Executar recusa com a mesma mensagem
        definir(rotina.to_string(), 0, cx);
        let (aviso, _, sql) = estado(cx);
        assert!(aviso.is_some(), "abaixo do limite, o aviso aparece");
        assert!(sql.is_err(), "{sql:?}");

        // acima do limite: nem análise nem aviso; Executar ainda acha a consulta sob o cursor
        let longo = format!("SELECT 1;\n{}\nSELECT 2", " ".repeat(limite));
        let fim = longo.len();
        definir(longo, fim, cx);
        let (aviso, setas, sql) = estado(cx);
        assert!(aviso.is_none() && setas == 0, "acima do limite não há análise");
        assert_eq!(sql, Ok(Some("SELECT 2".to_string())));

        // acima do limite, a rotina continua dando o erro ao executar
        definir(format!("{rotina}{}", " ".repeat(limite)), 0, cx);
        let (aviso, _, sql) = estado(cx);
        assert!(aviso.is_none(), "acima do limite não há aviso");
        assert!(sql.is_err_and(|e| e.contains("DELIMITER")));

        // voltando abaixo do limite, o aviso volta
        definir(rotina.to_string(), 0, cx);
        let (aviso, _, _) = estado(cx);
        assert!(aviso.is_some(), "abaixo do limite, o aviso volta");
    }

    #[test]
    fn cancel_ignora_chamadas_repetidas_enquanto_cancelling() {
        let info = std::sync::Arc::new(mygui_db::ConnInfo::from_url("mysql://root@127.0.0.1:3306/demo").unwrap());
        let runner = Runner::new(info);
        let _run_id = runner.begin_run();
        runner.set_connection_id(777);

        let mut output = Output::Running { started: Instant::now(), cancelling: false, step: None };
        let first = begin_cancel(&mut output, &runner);
        assert!(matches!(first, Some((_, CancelAction::Kill(777)))), "primeira chamada deve disparar KILL QUERY");
        assert!(matches!(output, Output::Running { cancelling: true, .. }));

        // Chamadas subsequentes enquanto `cancelling == true` devem ser ignoradas (idempotente).
        assert!(begin_cancel(&mut output, &runner).is_none());
        assert!(begin_cancel(&mut output, &runner).is_none());
        assert!(matches!(output, Output::Running { cancelling: true, .. }));

        // Fora de `Output::Running`, não dispara cancelamento.
        let mut empty = Output::Empty;
        assert!(begin_cancel(&mut empty, &runner).is_none());
    }
}
