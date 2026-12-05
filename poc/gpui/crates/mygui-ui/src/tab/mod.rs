//! Uma aba: editor SQL, a sessão própria da aba e o resultado.
mod confirm;
mod edit;
mod inspector;
pub mod output;
mod runner;
mod script;

use std::rc::Rc;
use std::time::Instant;

use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState, ShowCompletions};
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::table::TableState;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, Focusable as _, InteractiveElement, IntoElement, KeyBinding,
    KeyDownEvent, ParentElement, Render, SharedString, Styled, Subscription, Task, Window, actions, div, px, relative,
    transparent_black,
};
use mygui_core::plan;
use mygui_core::sql::{Document, danger_reason, format_sql, simple_select, toggle_line_comment};
use mygui_core::target::use_database;
use mygui_db::{DbError, DbResult};

use crate::connection::{Connection, Status};
use crate::editor::{SqlCompletion, fold_ranges};
use crate::grid::{FollowFk, ResultGrid, Source, Toast};
use crate::plan_view::PlanView;
use crate::theme::Palette;
use output::{Extras, GridOutput, Output};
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
        DeleteRow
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
    runner: Runner,
    /// Destino da aba: conexão salva e banco. Trocar aqui não mexe nas outras abas.
    connection: Entity<Connection>,
    /// "linhas máx." da aba.
    pub limit: usize,
    output: Output,
    /// SQL da última execução: achatado para a barra do resultado, e como foi escrito.
    last_sql: SharedString,
    last_raw: String,
    /// Texto do editor antes de cada navegação por FK, para o "← Voltar".
    back: Vec<String>,
    /// Aviso rápido no rodapé ("Copiado", "Alterações salvas").
    toast: Option<SharedString>,
    inspector: Option<inspector::CellInspector>,
    _toast_task: Task<()>,
    _edit_task: Task<()>,
    _csv_task: Task<()>,
    _fk_task: Task<()>,
    /// Redesenha o cronômetro a cada 0,1 s enquanto a consulta roda (sem animar a 60+ FPS).
    _tick_task: Task<()>,
    /// Reaplica os recolhimentos da especificação depois que o tree-sitter termina de reler o texto.
    _fold_task: Task<()>,
    task: Task<()>,
    /// O script em execução (Ctrl+Shift+Enter): as instruções que já voltaram.
    script: Option<script::ScriptRun>,
    _subs: Vec<Subscription>,
    /// Assinaturas da grade e do filtro do resultado atual: trocadas a cada consulta.
    _grid_subs: Vec<Subscription>,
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
        editor.update(cx, |state, cx| {
            state.lsp_mut().completion_provider = Some(completion);
            cx.notify();
        });
        let subs = vec![cx.subscribe_in(&editor, window, |this: &mut Self, _, e: &InputEvent, window, cx| match e {
            InputEvent::Change => {
                this.apply_folds(cx);
                this.reapply_folds_later(cx);
                this.update_title(cx);
                cx.emit(TabEvent::Changed);
            }
            InputEvent::PressEnter { secondary: true, .. } => this.run(false, window, cx),
            _ => {}
        })];
        let mut tab = Tab {
            title: title_of(&sql_title),
            editor,
            runner: Runner::new(connection.read(cx).info.clone()),
            connection: connection.clone(),
            limit: DEFAULT_LIMIT,
            output: Output::Empty,
            last_sql: SharedString::default(),
            last_raw: String::new(),
            back: Vec::new(),
            toast: None,
            inspector: None,
            _toast_task: Task::ready(()),
            _edit_task: Task::ready(()),
            _csv_task: Task::ready(()),
            _fk_task: Task::ready(()),
            _tick_task: Task::ready(()),
            _fold_task: Task::ready(()),
            task: Task::ready(()),
            script: None,
            _subs: subs,
            _grid_subs: Vec::new(),
        };
        tab.apply_folds(cx);
        tab.reapply_folds_later(cx);
        tab
    }

    /// O realce do tree-sitter relê o texto em segundo plano e, ao terminar, troca os
    /// recolhimentos pelos dele (inclusive acima de 300 mil caracteres). Sem como saber quando
    /// termina, a especificação é reaplicada pouco depois da última edição.
    fn reapply_folds_later(&mut self, cx: &mut Context<Self>) {
        self._fold_task = cx.spawn(async move |this, cx| {
            for wait in [150u64, 600] {
                cx.background_executor().timer(std::time::Duration::from_millis(wait)).await;
                if this.update(cx, |t, cx| t.apply_folds(cx)).is_err() {
                    return;
                }
            }
        });
    }

    /// O tree-sitter também propõe recolhimentos; os da especificação valem por cima.
    fn apply_folds(&mut self, cx: &mut Context<Self>) {
        self.editor.update(cx, |state, cx| {
            let folds = fold_ranges(&state.value());
            state.apply_highlighter_fold_candidates(folds, cx);
        });
    }

    /// Como a v1: o SQL com os espaços colapsados, até 28 caracteres; vazio vira "consulta".
    fn update_title(&mut self, cx: &mut Context<Self>) {
        let title = title_of(&self.editor.read(cx).value());
        if title != self.title {
            self.title = title;
            cx.notify();
        }
    }

    /// A grade do resultado tem o foco (e não o editor, o filtro ou o painel).
    fn grid_focused(&self, window: &Window, cx: &App) -> bool {
        self.grid().is_some_and(|t| t.focus_handle(cx).is_focused(window))
    }

    pub fn is_running(&self) -> bool {
        matches!(self.output, Output::Running { .. })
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

    /// Ctrl+Shift+F: formata a seleção ou, sem seleção, o documento. A troca entra no histórico
    /// do editor (Ctrl+Z desfaz).
    pub fn format_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = {
            let state = self.editor.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        let Some((range, formatted)) = format_edit(&text, selection) else { return };
        self.editor.update(cx, |state, cx| {
            if range.len() == text.len() {
                state.replace_all(formatted, window, cx);
            } else {
                state.set_selected_range(range, cx);
                state.replace(formatted, window, cx);
            }
        });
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
        if self.is_running() {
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

    /// Executa `sql` na sessão da aba. Com alterações pendentes na grade, pergunta antes.
    pub fn execute(&mut self, sql: String, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        if self.has_pending_edits(cx) {
            self.confirm_discard(move |t, window, cx| t.execute(sql.clone(), explain, window, cx), window, cx);
            return;
        }
        // `sql` é uma instrução só (já escolhida pelo cursor ou pela seleção): o texto inteiro vale,
        // sem dividir de novo (o corpo de uma rotina não se divide sem o `DELIMITER` dela)
        if !explain && let Some(reason) = danger_reason(&sql) {
            let to_run = sql.clone();
            self.confirm_danger(
                reason,
                &sql,
                move |t, window, cx| t.start(to_run.clone(), false, window, cx),
                window,
                cx,
            );
            return;
        }
        self.start(sql, explain, window, cx);
    }

    /// Manda `sql` ao servidor: tudo já foi perguntado (alterações pendentes, comando perigoso).
    fn start(&mut self, sql: String, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        self.begin_execution(&sql, cx);
        let limit = self.limit;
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
    fn begin_execution(&mut self, sql: &str, cx: &mut Context<Self>) {
        self.last_sql = sql.split_whitespace().collect::<Vec<_>>().join(" ").into();
        self.last_raw = sql.to_string();
        self.inspector = None;
        let info = self.connection.read(cx).info.clone();
        if !self.runner.uses(&info) {
            self.runner = Runner::new(info); // trocou a conexão ou o banco
        }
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
        self.connection = connection;
        cx.notify();
    }

    pub fn connection(&self) -> &Entity<Connection> {
        &self.connection
    }

    /// "conexão · banco" embaixo do título da aba.
    pub fn subtitle(&self, cx: &App) -> SharedString {
        let c = self.connection.read(cx);
        let alias = c.alias.clone().unwrap_or_else(|| c.info.user.clone());
        let db = c.info.db.clone().unwrap_or_else(|| "(sem banco)".into());
        format!("{alias} · {db}").into()
    }

    fn show(&mut self, answer: DbResult<Answer>, started: Instant, window: &mut Window, cx: &mut Context<Self>) {
        if answer.is_ok()
            && let Some(db) = use_database(&self.last_raw)
        {
            cx.emit(TabEvent::UseDb { db });
        }
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        self.show_with(answer, ms, window, cx);
    }

    /// Mostra a resposta da última instrução enviada (`last_sql`), que levou `ms`.
    fn show_with(&mut self, answer: DbResult<Answer>, ms: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.inspector = None;
        self._grid_subs.clear();
        self._tick_task = Task::ready(());
        let sql = self.last_sql.clone();
        self.output = match answer {
            Err(DbError::Cancelled) => {
                Output::Cancelled { sql, meta: format!("Consulta cancelada · {ms:.0} ms").into() }
            }
            Err(e) => Output::Error(e.to_string().into()),
            Ok(Answer::Plan(json)) => match plan::parse(&json) {
                Ok(p) => {
                    let server = match &self.connection.read(cx).status {
                        Status::Connected { version } => version.to_string(),
                        _ => "MySQL".into(),
                    };
                    let meta = format!("Plano estimado · {server} · {ms:.0} ms").into();
                    let aliases = crate::editor::table_aliases(&sql);
                    Output::Plan(cx.new(|cx| PlanView::new(p, json, aliases, sql, meta, cx)))
                }
                Err(e) => Output::Error(e.0.into()),
            },
            Ok(Answer::ForeignKeys(_)) => return,
            Ok(Answer::Sets(sets, editable)) => {
                let affected: u64 = sets.iter().map(|s| s.affected).sum();
                match sets.into_iter().rfind(|s| !s.columns.is_empty()) {
                    Some(set) => self.grid_output(set, editable, sql, ms, window, cx),
                    None => Output::Done { sql, meta: format!("{affected} linha(s) afetada(s) · {ms:.0} ms").into() },
                }
            }
        };
        cx.notify();
    }

    fn grid_output(
        &mut self,
        set: mygui_db::ResultSet,
        editable: Editable,
        sql: SharedString,
        ms: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Output {
        let (n, truncated) = (set.rows.len(), set.truncated);
        let count = format!("{n}{} linha(s) · {ms:.0} ms", if truncated { "+" } else { "" }).into();
        let warn = truncated.then(|| "cortado no máximo de linhas".into());
        let tab = cx.entity().downgrade();
        let toast: Toast = Rc::new(move |text, window, cx| {
            _ = tab.update(cx, |t, cx| t.toast(text, window, cx));
        });
        let tab_inspect = cx.entity().downgrade();
        let inspect: crate::grid::InspectCell = Rc::new(move |target, edit, window, cx| {
            _ = tab_inspect.update(cx, |t, cx| t.inspect_cell(target, edit, window, cx));
        });
        let mut grid = ResultGrid::new(Source::Result(set), grid_width(window, cx, false));
        grid.set_editable(editable);
        grid.set_toast(toast);
        grid.set_inspect(inspect);
        let table = cx.new(|cx| TableState::new(grid, window, cx));
        // a barra (Salvar, contagem) acompanha o que muda na grade
        // e o painel da célula segue o cursor da grade (fora do `render`, que não cria entidades)
        let mut subs = vec![cx.observe_in(&table, window, |this, _, window, cx| {
            this.sync_inspector(window, cx);
            cx.notify();
        })];
        self.load_foreign_keys(&table, cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar resultado…"));
        let t = table.clone();
        subs.push(cx.subscribe(&filter, move |_, filter, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                let text = filter.read(cx).value();
                t.update(cx, |t, cx| {
                    t.delegate_mut().set_filter(&text);
                    t.refresh(cx);
                });
            }
        }));
        self._grid_subs = subs;
        Output::Grid(GridOutput { table, filter, sql, count, warn })
    }

    /// Resultado de `SELECT` simples de uma tabela: busca as FKs dela e liga o ↗ nas células.
    fn load_foreign_keys(&mut self, table: &Entity<TableState<ResultGrid>>, cx: &mut Context<Self>) {
        let Some(source) = simple_select(&self.last_raw) else { return };
        let Some(db) = source.db.or_else(|| self.runner_db()) else { return };
        let runner = self.runner.clone();
        let work =
            cx.background_spawn(async move { runner.execute(None, Request::ForeignKeys { db, table: source.table }) });
        let (table, tab) = (table.downgrade(), cx.entity().downgrade());
        self._fk_task = cx.spawn(async move |_, cx| {
            let Ok(Answer::ForeignKeys(fks)) = work.await else { return };
            if fks.is_empty() {
                return;
            }
            let follow: FollowFk = Rc::new(move |sql, _title, new_tab, window, cx| {
                _ = tab.update(cx, |t, cx| t.follow(sql, new_tab, window, cx));
            });
            _ = table.update(cx, |t, cx| {
                t.delegate_mut().set_foreign_keys(fks, follow);
                t.refresh(cx);
            });
        });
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
        let before = self.editor.read(cx).value().to_string();
        self.back.push(before);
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
            self.confirm_discard(
                |t, window, cx| {
                    if let Some(sql) = t.back.pop() {
                        t.set_sql_and_run(&sql, window, cx);
                    }
                },
                window,
                cx,
            );
            return;
        }
        if let Some(sql) = self.back.pop() {
            self.set_sql_and_run(&sql, window, cx);
        }
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    /// Põe o SQL no editor (cursor no fim, dentro da instrução) e executa.
    pub fn set_sql_and_run(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.set_value(sql.to_string(), window, cx));
        self.update_title(cx);
        self.run(false, window, cx);
    }

    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                let info = self.runner.info().clone();
                self.runner = Runner::new(info);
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
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar resultado…"));
        self.output = Output::Grid(GridOutput {
            table: table.clone(),
            filter,
            sql: "grade sintética".into(),
            count: format!("{rows} linha(s) × {cols} colunas").into(),
            warn: None,
        });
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

/// O trecho a formatar (a seleção ou o documento) e o texto novo; `None` se nada muda.
fn format_edit(text: &str, selection: std::ops::Range<usize>) -> Option<(std::ops::Range<usize>, String)> {
    let range = if selection.is_empty() { 0..text.len() } else { selection };
    let formatted = format_sql(&text[range.clone()]);
    (formatted != text[range.clone()]).then_some((range, formatted))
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
            let width = grid_width(window, cx, self.inspector.is_some());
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
            extras.notice = self.edit_notice(g, &p, cx);
            extras.body = self.vertical_view(g, &p, cx);
            extras.side = self.render_inspector(&p, cx);
        }
        extras.back = self.can_go_back().then(|| {
            crate::widgets::button("go-back", &p)
                .py(px(3.))
                .px(px(10.))
                .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)))
                .child("← Voltar")
                .into_any_element()
        });
        let ring = if focused { p.acc } else { transparent_black() };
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
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "space" && !e.keystroke.modifiers.modified() && this.grid_focused(window, cx) {
                    cx.stop_propagation();
                    this.toggle_inspector(window, cx);
                }
            }))
            .relative()
            .size_full()
            .child(
                v_resizable("tab-split")
                    .child(
                        resizable_panel().size(px(150.)).size_range(px(56.)..px(4000.)).child(
                            div()
                                .size_full()
                                .bg(p.bg)
                                .border_2()
                                .border_color(ring)
                                .font_family(Palette::mono(cx))
                                .text_size(px(13.))
                                .line_height(px(19.5))
                                .child(Editor::new(&self.editor).h(relative(1.)).bordered(false)),
                        ),
                    )
                    .child(
                        resizable_panel().child(
                            div().size_full().bg(p.bg).text_color(p.fg).child(self.output.render(extras, &p, cx)),
                        ),
                    ),
            )
            .children(self.render_toast(&p))
    }
}

/// Largura da área da grade: a janela menos a sombra da borda (Linux), a lateral (250 px) e a
/// barra de rolagem.
fn grid_width(window: &Window, cx: &App, inspector: bool) -> f32 {
    let shadow = window.client_inset().map_or(0.0, f32::from) * 2.0;
    let sidebar = if crate::window::sidebar_open(cx) { 250.0 } else { 0.0 };
    let panel = if inspector { 460.0 } else { 0.0 };
    f32::from(window.viewport_size().width) - shadow - sidebar - panel - 14.0
}

impl EventEmitter<TabEvent> for Tab {}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{KeyContext, Keymap, Keystroke};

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
    fn formata_selecao_ou_documento() {
        let text = "select a,b from t;\nselect 1";
        // sem seleção: o documento inteiro
        let (range, out) = format_edit(text, 3..3).expect("muda");
        assert_eq!(range, 0..text.len());
        assert_eq!(out, format_sql(text));
        // com seleção: só ela (a segunda instrução fica como está)
        let (range, out) = format_edit(text, 0..18).expect("muda");
        assert_eq!(range, 0..18);
        assert_eq!(out, format_sql(&text[..18]));
        // já formatado: nada a fazer
        assert!(format_edit(&format_sql(text), 0..0).is_none());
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
