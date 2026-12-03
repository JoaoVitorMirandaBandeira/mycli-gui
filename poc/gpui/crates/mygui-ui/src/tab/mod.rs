//! Uma aba: editor SQL, a sessão própria da aba e o resultado.
pub mod output;
mod runner;

use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState};
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::table::TableState;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement, IntoElement, KeyBinding, ParentElement,
    Render, SharedString, Styled, Subscription, Task, Window, actions, div, px, relative, transparent_black,
};
use mygui_core::{plan, sql::Document};
use mygui_db::DbResult;

use crate::connection::{Connection, Status};
use crate::editor::{SqlCompletion, fold_ranges};
use crate::grid::{ResultGrid, Source};
use crate::plan_view::PlanView;
use crate::theme::Palette;
use output::{GridOutput, Output};
use runner::{Answer, Request, Runner};

actions!(tab, [RunStatement, ExplainStatement, CancelRun]);

/// Limite de linhas por resultado (o padrão da v1).
pub const LIMIT: usize = 1000;

pub(crate) fn bind_keys(cx: &mut App) {
    // Ctrl+Enter chega pelo InputEvent::PressEnter. F5 e Ctrl+E também valem dentro do
    // editor ("Input"), acima dos atalhos dele.
    cx.bind_keys([
        KeyBinding::new("f5", RunStatement, Some("Input")),
        KeyBinding::new("ctrl-e", ExplainStatement, Some("Input")),
        KeyBinding::new("f5", RunStatement, Some("Tab")),
        KeyBinding::new("ctrl-e", ExplainStatement, Some("Tab")),
        KeyBinding::new("escape", CancelRun, Some("Tab")),
    ]);
}

pub struct Tab {
    pub title: SharedString,
    pub editor: Entity<EditorState>,
    runner: Runner,
    connection: Entity<Connection>,
    output: Output,
    /// SQL da última execução, para a barra do resultado.
    last_sql: SharedString,
    task: Task<()>,
    _subs: Vec<Subscription>,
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
                this.update_title(cx);
            }
            InputEvent::PressEnter { secondary: true, .. } => this.run(false, window, cx),
            _ => {}
        })];
        let mut tab = Tab {
            title: title_of(&sql_title),
            editor,
            runner: Runner::new(connection.read(cx).info.clone()),
            connection: connection.clone(),
            output: Output::Empty,
            last_sql: SharedString::default(),
            task: Task::ready(()),
            _subs: subs,
        };
        tab.apply_folds(cx);
        tab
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

    pub fn is_running(&self) -> bool {
        matches!(self.output, Output::Running(_))
    }

    /// A seleção ou, sem seleção, a instrução sob o cursor (`tests/spec/statement-at.json`).
    fn current_sql(&self, cx: &App) -> Result<Option<String>, String> {
        let state = self.editor.read(cx);
        let text = state.value();
        let selection = state.selected_range();
        if !selection.is_empty() {
            return Ok(Some(text[selection].to_string()));
        }
        let statement = Document::new(&text).statement_at(state.cursor()).map_err(|e| e.0)?;
        Ok(statement.map(|s| text[s.from..s.body_end].trim().to_string()).filter(|s| !s.is_empty()))
    }

    pub fn run(&mut self, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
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
        self.last_sql = sql.split_whitespace().collect::<Vec<_>>().join(" ").into();
        let request = if explain { Request::Explain { sql } } else { Request::Query { sql, limit: LIMIT } };
        let runner = self.runner.clone();
        let work = cx.background_spawn(async move { runner.execute(request) });
        let started = Instant::now();
        self.output = Output::Running(started);
        cx.notify();
        self.task = cx.spawn_in(window, async move |this, cx| {
            let answer = work.await;
            _ = this.update_in(cx, |this, window, cx| this.show(answer, started, window, cx));
        });
    }

    fn show(&mut self, answer: DbResult<Answer>, started: Instant, window: &mut Window, cx: &mut Context<Self>) {
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let sql = self.last_sql.clone();
        self.output = match answer {
            Err(e) => Output::Error(e.to_string().into()),
            Ok(Answer::Plan(json)) => match plan::parse(&json) {
                Ok(p) => {
                    let server = match &self.connection.read(cx).status {
                        Status::Connected { version } => format!("MySQL {version}"),
                        _ => "MySQL".into(),
                    };
                    let meta = format!("Plano estimado · {server} · {ms:.0} ms").into();
                    let aliases = crate::editor::table_aliases(&sql);
                    Output::Plan(cx.new(|cx| PlanView::new(p, json, aliases, sql, meta, cx)))
                }
                Err(e) => Output::Error(e.0.into()),
            },
            Ok(Answer::Sets(sets)) => {
                let affected: u64 = sets.iter().map(|s| s.affected).sum();
                match sets.into_iter().rfind(|s| !s.columns.is_empty()) {
                    Some(set) => self.grid_output(set, sql, ms, window, cx),
                    None => Output::Done { sql, meta: format!("{affected} linha(s) afetada(s) · {ms:.0} ms").into() },
                }
            }
        };
        cx.notify();
    }

    fn grid_output(
        &mut self,
        set: mygui_db::ResultSet,
        sql: SharedString,
        ms: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Output {
        let (n, truncated) = (set.rows.len(), set.truncated);
        let count = format!("{n}{} linha(s) · {ms:.0} ms", if truncated { "+" } else { "" }).into();
        let warn = truncated.then(|| "cortado no máximo de linhas".into());
        let table = cx
            .new(|cx| TableState::new(ResultGrid::new(Source::Result(Arc::new(set)), grid_width(window)), window, cx));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar resultado…"));
        let t = table.clone();
        self._subs.push(cx.subscribe(&filter, move |_, filter, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                let text = filter.read(cx).value();
                t.update(cx, |t, cx| {
                    t.delegate_mut().set_filter(&text);
                    t.refresh(cx);
                });
            }
        }));
        Output::Grid(GridOutput { table, filter, sql, count, warn })
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            let runner = self.runner.clone();
            cx.background_spawn(async move { runner.cancel() }).detach();
        }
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
            TableState::new(ResultGrid::new(Source::Synthetic { rows, cols }, grid_width(window)), window, cx)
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

/// Título da aba como na v1.
fn title_of(sql: &str) -> SharedString {
    let flat = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = flat.chars().take(28).collect();
    if title.is_empty() { "consulta".into() } else { title.into() }
}

impl Render for Tab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        if self.is_running() {
            window.request_animation_frame(); // o contador de segundos anda
        }
        // `#ed:focus-within` da v1: contorno azul de 2 px por dentro
        let focused = self.editor.focus_handle(cx).contains_focused(window, cx);
        let ring = if focused { p.acc } else { transparent_black() };
        div()
            .key_context("Tab")
            .on_action(cx.listener(|this, _: &RunStatement, window, cx| this.run(false, window, cx)))
            .on_action(cx.listener(|this, _: &ExplainStatement, window, cx| this.run(true, window, cx)))
            .on_action(cx.listener(|this, _: &CancelRun, _, cx| this.cancel(cx)))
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
                        resizable_panel()
                            .child(div().size_full().bg(p.bg).text_color(p.fg).child(self.output.render(&p, cx))),
                    ),
            )
    }
}

/// Largura da área da grade: a janela menos a lateral (250 px) e a barra de rolagem.
fn grid_width(window: &Window) -> f32 {
    f32::from(window.viewport_size().width) - 250.0 - 14.0
}
