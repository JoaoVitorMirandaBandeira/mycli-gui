//! Os resultados de uma execução: uma grade (ou aviso, erro, plano) por resultado, com sub-abas
//! quando há mais de um (script com várias instruções, `CALL` que devolve vários conjuntos).
//! O resultado mostrado fica em `Tab::output`; os outros esperam em `Tab::results`.
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::table::{TableEvent, TableState};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, Subscription, Task, Window, div, px,
};
use mygui_core::column_filter::FilterOp;
use mygui_core::plan;
use mygui_core::sql::{join_links, select_items};
use mygui_db::{DbError, DbResult, ForeignKey, LinkKind, PlanReport, ResultSet};

use super::grid_controls::{load_table_widths, restore_pending_grid_state};
use super::output::{GridOutput, GridScrollbar, Output};
use super::params::Prepared;
use super::runner::{Answer, Editable, Request};
use super::{Tab, TabEvent, grid_width};
use crate::grid::{FollowFk, InspectCell, ResultGrid, Source, Toast};
use crate::plan_view::{PlanEvent, PlanInit, PlanView};
use crate::theme::Palette;
use crate::widgets::button;
use crate::window::history::now_ms;

/// Como o resultado terminou (a cor da sub-aba).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Health {
    Ok,
    Error,
    Cancelled,
}

/// Um resultado à espera na sub-aba. O que está na tela fica em `Tab::output` (aqui, `Empty`).
pub(super) struct ResultTab {
    label: SharedString,
    /// O SQL enviado ao servidor (alimenta o "Gravar" e as FKs ao voltar a este resultado).
    pub raw: String,
    /// O SQL como o usuário escreveu, com os marcadores (vai ao editor e ao histórico).
    pub source: String,
    pub sql: SharedString,
    health: Health,
    pub(super) output: Output,
}

/// Tudo o que as grades novas precisam manter vivo enquanto valem.
#[derive(Default)]
pub(super) struct Built {
    tabs: Vec<ResultTab>,
    subs: Vec<Subscription>,
    fks: Vec<Task<()>>,
}

impl Built {
    pub fn push_output(&mut self, raw: String, source: String, sql: SharedString, health: Health, output: Output) {
        self.tabs.push(ResultTab { label: SharedString::default(), raw, source, sql, health, output });
    }

    /// O texto do último resultado, se for um erro (o script põe "Comando n de m:" na frente).
    pub fn last_error_mut(&mut self) -> Option<&mut SharedString> {
        match self.tabs.last_mut().map(|t| &mut t.output) {
            Some(Output::Error(e)) => Some(e),
            _ => None,
        }
    }
}

/// O que uma instrução enviada ao servidor deixou para mostrar: o texto, como aparece e o tempo.
pub(super) struct Executed {
    /// O SQL enviado ao servidor.
    pub raw: String,
    /// O mesmo SQL como o usuário escreveu (com os marcadores).
    pub source: String,
    pub sql: SharedString,
    pub ms: f64,
}

impl Executed {
    pub fn new(raw: String, ms: f64) -> Self {
        let sql = raw.split_whitespace().collect::<Vec<_>>().join(" ").into();
        Executed { source: raw.clone(), raw, sql, ms }
    }

    /// Quando o texto digitado é diferente do enviado (parâmetros).
    pub fn with_source(mut self, source: String) -> Self {
        self.source = source;
        self
    }
}

/// "3 · SELECT a, b FROM t" na sub-aba (o SQL com os espaços colapsados, cortado).
fn label(n: usize, sql: &str) -> SharedString {
    let flat = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = flat.chars().take(18).collect();
    let more = if flat.chars().count() > 18 { "…" } else { "" };
    format!("{n} · {}{more}", short.trim_end()).into()
}

/// O SQL e o plano que "Abrir em nova aba" leva. Com parâmetros, se o texto do evento for o próprio
/// SQL executado, a aba nova recebe o original com os marcadores e sem o plano; qualquer ação
/// (reescrita sugerida, SQL reescrito, reescrita da IA) abre o texto dela, com o plano dela.
fn open_plan_target(
    last_source: &str,
    last_raw: &str,
    sql: &str,
    report: &Option<Arc<PlanReport>>,
) -> (String, Option<Arc<PlanReport>>) {
    if last_source != last_raw && sql.trim() == last_raw.trim() {
        (last_source.to_string(), None)
    } else {
        (sql.to_string(), report.clone())
    }
}

impl Tab {
    /// O que o plano pede à aba: mensagem, abrir aba nova, achar a tabela no editor.
    pub(super) fn on_plan_event(&mut self, e: &PlanEvent, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            PlanEvent::Toast(text) => self.toast(text.clone(), window, cx),
            PlanEvent::OpenTab { sql, report } => {
                // com parâmetros, só o próprio SQL executado volta ao texto original (com os marcadores);
                // reescrita sugerida, SQL reescrito e reescrita da IA abrem o texto da ação, com seu plano
                let (sql, report) = open_plan_target(&self.last_source, &self.last_raw, sql, report);
                cx.emit(TabEvent::OpenPlan { sql, report });
            }
            PlanEvent::FindTable { table, alias } => self.find_table(table, alias.as_deref(), window, cx),
        }
    }

    /// Duplo clique num nó de tabela: seleciona a tabela (e o apelido) na consulta, dentro do
    /// texto do editor.
    fn find_table(&mut self, table: &str, alias: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().to_string();
        let Some(base) = text.find(&self.last_source).filter(|_| !self.last_source.is_empty()) else {
            self.toast("A consulta mudou no editor", window, cx);
            return;
        };
        let Some(found) = plan::locate_table(&self.last_source, table, alias) else {
            self.toast("Tabela não encontrada no texto da consulta", window, cx);
            return;
        };
        let range = base + found.start..base + found.end;
        self.editor.update(cx, |state, cx| {
            state.set_selected_range(range, cx);
            state.focus(window, cx);
        });
    }

    /// Mostra um plano que já se tem (o de uma reescrita), sem ir de novo ao servidor.
    pub fn show_plan(
        &mut self,
        report: Arc<PlanReport>,
        shown_sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_execution(&Prepared::plain(shown_sql), cx);
        self.show_with(Ok(Answer::Plan(Box::new((*report).clone()))), 0.0, window, cx);
    }

    /// Senha expirada numa sessão aberta (1820, #288): a conexão da aba passa a pedir a troca. Os resultados
    /// passam por `push_answer`, e a paginação (que tem caminho próprio) chama este método também. Só vale
    /// para os dados que a consulta usou (ver `Connection::senha_expirou`).
    pub(super) fn avisa_senha_expirada(&self, erro: &DbError, cx: &mut Context<Self>) {
        if erro.is_senha_expirada() {
            let usado = self.runner.info().clone();
            let motivo = erro.to_string();
            self.connection.update(cx, |c, cx| c.senha_expirou(&usado, motivo, cx));
        }
    }

    /// Mostra a resposta da última instrução enviada (`last_sql`), que levou `ms`.
    pub(super) fn show_with(&mut self, answer: DbResult<Answer>, ms: f64, window: &mut Window, cx: &mut Context<Self>) {
        let mut built = Built::default();
        let done =
            Executed { raw: self.last_raw.clone(), source: self.last_source.clone(), sql: self.last_sql.clone(), ms };
        self.push_answer(&mut built, answer, done, window, cx);
        self.set_results(built, cx);
    }

    /// Acrescenta o que a instrução `raw` devolveu: um resultado por conjunto com colunas, ou um
    /// aviso de linhas afetadas quando nenhum tem.
    pub(super) fn push_answer(
        &mut self,
        built: &mut Built,
        answer: DbResult<Answer>,
        done: Executed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = &answer {
            self.avisa_senha_expirada(e, cx);
        }
        let Executed { raw, source, sql, ms } = &done;
        let ms = *ms;
        let mut add = |health, output| built.push_output(raw.clone(), source.clone(), sql.clone(), health, output);
        match answer {
            Err(DbError::Cancelled) => add(
                Health::Cancelled,
                Output::Cancelled { sql: sql.clone(), meta: format!("Consulta cancelada · {ms:.0} ms").into() },
            ),
            Err(e) => add(Health::Error, Output::Error(e.to_string().into())),
            Ok(Answer::Plan(report)) => match plan::parse(&report.plan) {
                Ok(p) => {
                    let server = format!("{} {}", report.server.flavor, report.server.version);
                    let meta = format!("Plano estimado · {server} · {} ms", report.ms).into();
                    let init = PlanInit {
                        plan: p,
                        aliases: crate::editor::table_aliases(sql),
                        report: Arc::new(*report),
                        sql: sql.clone(),
                        meta,
                        runner: self.runner.clone(),
                        db: self.runner_db(),
                    };
                    let view = cx.new(|cx| PlanView::new(init, cx));
                    let sub = cx.subscribe_in(&view, window, |tab, _, e: &PlanEvent, window, cx| {
                        tab.on_plan_event(e, window, cx);
                    });
                    add(Health::Ok, Output::Plan(view));
                    built.subs.push(sub);
                }
                Err(e) => add(Health::Error, Output::Error(e.0.into())),
            },
            Ok(Answer::Measure(_)) => add(Health::Error, Output::Error("Resposta inesperada do servidor.".into())),
            Ok(Answer::ForeignKeys(_)) => add(Health::Error, Output::Error("Resposta inesperada do servidor.".into())),
            Ok(Answer::Sets(sets, editable)) => {
                let affected: u64 = sets.iter().map(|s| s.affected).sum();
                let last = sets.iter().rposition(|s| !s.columns.is_empty());
                let Some(last) = last else {
                    let meta = format!("{affected} linha(s) afetada(s) · {ms:.0} ms").into();
                    add(Health::Ok, Output::Done { sql: sql.clone(), meta });
                    return;
                };
                let mut editable = Some(editable);
                for (result, (i, set)) in
                    sets.into_iter().enumerate().filter(|(_, s)| !s.columns.is_empty()).enumerate()
                {
                    // só o último conjunto é o da consulta: é nele que a edição pela grade vale
                    let editable = if i == last { editable.take().unwrap_or_default() } else { Editable::default() };
                    let mut output = self.grid_output(set, editable, &done, built, window, cx);
                    if let Output::Grid(grid) = &mut output {
                        grid.statement_result = result;
                    }
                    built.push_output(raw.clone(), source.clone(), sql.clone(), Health::Ok, output);
                }
            }
        }
    }

    /// Passa os resultados para a tela: o último fica à vista, os outros viram sub-abas.
    pub(super) fn set_results(&mut self, built: Built, cx: &mut Context<Self>) {
        let Built { mut tabs, subs, fks } = built;
        self._grid_subs = subs;
        self._fk_tasks = fks;
        self.inspector = None;
        self._tick_task = Task::ready(());
        let Some(last) = tabs.len().checked_sub(1) else { return };
        self.active = last;
        self.last_raw = tabs[last].raw.clone();
        self.last_source = tabs[last].source.clone();
        self.last_sql = tabs[last].sql.clone();
        self.output = std::mem::replace(&mut tabs[last].output, Output::Empty);
        for (i, t) in tabs.iter_mut().enumerate() {
            t.label = label(i + 1, &t.sql);
        }
        // com um resultado só não há sub-abas
        self.results = if tabs.len() > 1 { tabs } else { Vec::new() };
        self.revoke_grid_editing(cx);
        self.restore_saved_chart(cx);
        // "← Voltar": a grade volta à rolagem e à linha de antes de seguir a FK
        if let Some(view) = self.restore_view.take() {
            self.restore_grid_view(view, cx);
        }
        cx.notify();
    }

    /// Clique numa sub-aba. Alterações pendentes na grade que sai pedem confirmação.
    pub(super) fn select_result(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index == self.active || index >= self.results.len() || self.is_running() {
            return;
        }
        if self.has_pending_edits(cx) {
            self.confirm_discard(move |t, _, cx| t.switch_result(index, cx), window, cx);
            return;
        }
        self.switch_result(index, cx);
    }

    fn switch_result(&mut self, index: usize, cx: &mut Context<Self>) {
        if index == self.active || index >= self.results.len() {
            return;
        }
        self.remember_chart();
        self.refresh_plan_ai(true, cx);
        let leaving = std::mem::replace(&mut self.output, Output::Empty);
        self.results[self.active].output = leaving;
        self.output = std::mem::replace(&mut self.results[index].output, Output::Empty);
        self.active = index;
        self.last_raw = self.results[index].raw.clone();
        self.last_source = self.results[index].source.clone();
        self.last_sql = self.results[index].sql.clone();
        self.inspector = None;
        self.restore_saved_chart(cx);
        cx.notify();
    }

    /// A barra de sub-abas (só com mais de um resultado).
    pub(super) fn render_result_tabs(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.results.is_empty() {
            return None;
        }
        let (acc, accfg) = (p.acc, p.accfg);
        let tabs = self.results.iter().enumerate().map(|(i, t)| {
            let active = i == self.active;
            let color = match t.health {
                Health::Ok => p.fg,
                Health::Error => p.err,
                Health::Cancelled => p.warn,
            };
            let b = button(("result-tab", i), p)
                .py(px(3.))
                .px(px(8.))
                .text_size(px(12.5))
                .text_color(color)
                .on_click(cx.listener(move |this, _, window, cx| this.select_result(i, window, cx)))
                .child(t.label.clone());
            if active { b.bg(acc).border_color(acc).text_color(accfg) } else { b }
        });
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_2()
                .py(px(4.))
                .bg(p.bg2)
                .border_b_1()
                .border_color(p.line)
                .child(div().id("result-tabs").flex().flex_1().min_w_0().gap_1().overflow_x_scroll().children(tabs))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.5))
                        .text_color(p.mut_)
                        .child(format!("{} resultados", self.results.len())),
                )
                .into_any_element(),
        )
    }

    pub(super) fn grid_output(
        &mut self,
        set: ResultSet,
        editable: Editable,
        done: &Executed,
        built: &mut Built,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Output {
        let Executed { raw, source, sql, ms } = done;
        let mut set = set;
        let db = self.runner_db();
        let links = query_links(&mut set, raw, db.as_deref());
        let truncated = set.truncated;
        let tail = format!(" · {ms:.0} ms").into();
        let warn = truncated.then(|| "cortado no máximo de linhas".into());
        let tab = cx.entity().downgrade();
        let toast: Toast = Rc::new(move |text, window, cx| {
            _ = tab.update(cx, |t, cx| t.toast(text, window, cx));
        });
        let tab_inspect = cx.entity().downgrade();
        let inspect: InspectCell = Rc::new(move |target, edit, window, cx| {
            _ = tab_inspect.update(cx, |t, cx| t.inspect_cell(target, edit, window, cx));
        });
        let mut grid = ResultGrid::new(Source::Result(set.into()), grid_width(window, cx, false));
        let editable_table = editable.table.as_ref().map(|t| (t.db.clone(), t.table.clone()));
        if !links.is_empty() {
            grid.add_links(links, self.follow_fk(cx));
        }
        grid.set_editable(editable);
        load_table_widths(&mut grid, editable_table.as_ref().map(|(d, t)| (d.as_str(), t.as_str())));
        let (base_sql, base_source) = if let Some(pending) = self.pending_grid_state.take() {
            let (base, base_source, reason) = restore_pending_grid_state(&mut grid, pending);
            self.toast(reason, window, cx);
            (base, base_source)
        } else {
            (raw.clone(), source.clone())
        };
        grid.set_toast(toast);
        grid.set_inspect(inspect);
        let tab_add = cx.entity().downgrade();
        grid.set_add_row(Rc::new(move |after, window, cx| {
            _ = tab_add.update(cx, |t, cx| t.add_row_after(after, window, cx));
        }));
        let tab_record = cx.entity().downgrade();
        grid.set_open_record(Rc::new(move |row, _, cx| {
            _ = tab_record.update(cx, |t, cx| t.open_record(row, cx));
        }));
        let tab_col_filter = cx.entity().downgrade();
        grid.set_on_column_filter_open(Rc::new(move |col, window, cx| {
            _ = tab_col_filter.update(cx, |t, cx| t.open_column_filter(col, window, cx));
        }));
        let tab_sort = cx.entity().downgrade();
        grid.set_on_server_sort(Rc::new(move |col, window, cx| {
            _ = tab_sort.update(cx, |t, cx| t.sort_column_from_header(col, window, cx));
        }));
        let tab_filters = cx.entity().downgrade();
        grid.set_on_filters_changed(Rc::new(move |window, cx| {
            _ = tab_filters.update(cx, |t, cx| {
                t.sync_grid_after_filter_change("Filtrado no servidor", window, cx);
            });
        }));
        let sources = grid.source_tables();
        let table = cx.new(|cx| TableState::new(grid, window, cx));
        // a barra (Salvar, contagem) acompanha o que muda na grade
        // e o painel da célula segue o cursor da grade (fora do `render`, que não cria entidades)
        built.subs.push(cx.observe_in(&table, window, |this, _, window, cx| {
            this.sync_inspector(window, cx);
            this.sync_record(cx);
            cx.notify();
        }));
        built.subs.push(cx.subscribe_in(&table, window, |this, table, e: &TableEvent, _, cx| {
            if let TableEvent::ColumnWidthsChanged(widths) = e {
                let saved = table.update(cx, |t, _| t.delegate_mut().on_widths_changed(widths));
                if let Some((key, map)) = saved {
                    this.schedule_save_widths(key, map, cx);
                }
            }
        }));
        built.fks.extend(self.load_foreign_keys(&table, sources, cx));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar resultado…"));
        let t = table.clone();
        built.subs.push(cx.subscribe(&filter, move |_, filter, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                let text = filter.read(cx).value();
                t.update(cx, |t, cx| {
                    t.delegate_mut().set_filter(&text);
                    t.refresh(cx);
                });
            }
        }));
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("buscar texto…"));
        let t_find = table.clone();
        built.subs.push(cx.subscribe_in(&find_input, window, move |this, input, e: &InputEvent, _, cx| match e {
            InputEvent::Change => {
                let query = input.read(cx).value().to_string();
                t_find.update(cx, |t, cx| {
                    if let Some((row, vis_col)) = t.delegate_mut().set_find_query(&query) {
                        t.set_selected_row(row, cx);
                        t.scroll_to_row(row, cx);
                        t.scroll_to_col(vis_col + 1, cx);
                    }
                    cx.notify();
                });
            }
            InputEvent::PressEnter { .. } => this.step_grid_find(true, cx),
            _ => {}
        }));
        let col_filter_val = cx.new(|cx| InputState::new(window, cx).placeholder("valor…"));
        let col_filter_end = cx.new(|cx| InputState::new(window, cx).placeholder("até…"));
        for input in [&col_filter_val, &col_filter_end] {
            built.subs.push(cx.subscribe_in(input, window, |this, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    this.apply_column_filter(window, cx);
                }
            }));
        }
        let h_scrollbar = cx.new(|cx| GridScrollbar::horizontal(table.clone(), cx));
        let v_scrollbar = cx.new(|cx| GridScrollbar::vertical(table.clone(), cx));
        Output::Grid(Box::new(GridOutput {
            origin: self.run_origin.clone().unwrap_or_else(|| self.runner.info().clone()),
            origin_alias: self.run_alias.clone(),
            raw: raw.clone(),
            table,
            h_scrollbar,
            v_scrollbar,
            filter,
            sql: sql.clone(),
            statement_result: 0,
            base_sql,
            base_source,
            tail,
            warn,
            find_open: false,
            find_input,
            col_filter_open: None,
            col_filter_op: FilterOp::Eq,
            col_filter_val,
            col_filter_end,
            quando: now_ms(),
        }))
    }

    /// Liga o ↗ nas células com as FKs das tabelas de onde vêm as colunas do resultado (`SELECT *`
    /// de uma tabela ou `JOIN` com alias). As FKs ficam em cache no destino (por tabela) e só o ⟳
    /// da lateral as esquece; a primeira vez vai ao servidor, as seguintes não.
    fn load_foreign_keys(
        &mut self,
        table: &Entity<TableState<ResultGrid>>,
        sources: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) -> Vec<Task<()>> {
        let follow = self.follow_fk(cx);
        let apply = {
            let table = table.downgrade();
            move |db: &str, name: &str, fks: &[ForeignKey], cx: &mut App| {
                if fks.is_empty() {
                    return;
                }
                _ = table.update(cx, |t, cx| {
                    t.delegate_mut().set_foreign_keys(db, name, fks.to_vec(), follow.clone());
                    t.refresh(cx);
                });
            }
        };
        let mut tasks = Vec::new();
        // um JOIN enorme não vira uma rajada de consultas ao `information_schema`
        for (db, name) in sources.into_iter().take(MAX_FK_TABLES) {
            let connection = self.connection.clone();
            if let Some(cached) = connection.read(cx).cached_fks(&db, &name) {
                apply(&db, &name, &cached, cx);
                continue;
            }
            let generation = connection.read(cx).generation();
            let runner = self.runner.clone();
            let request = Request::ForeignKeys { db: db.clone(), table: name.clone() };
            let work = cx.background_spawn(async move { runner.execute(None, request) });
            let apply = apply.clone();
            tasks.push(cx.spawn(async move |_, cx| {
                let Ok(Answer::ForeignKeys(fks)) = work.await else { return };
                let fks = Arc::new(fks);
                connection.update(cx, |c, _| c.store_fks(generation, db.clone(), name.clone(), fks.clone()));
                cx.update(|cx| apply(&db, &name, &fks, cx));
            }));
        }
        tasks
    }
}

impl Tab {
    /// O ↗ de uma célula: segue o link nesta aba (ou noutra, com Ctrl).
    fn follow_fk(&self, cx: &mut Context<Self>) -> FollowFk {
        let tab = cx.entity().downgrade();
        Rc::new(move |sql, _title, new_tab, window, cx| {
            _ = tab.update(cx, |t, cx| t.follow(sql, new_tab, window, cx));
        })
    }
}

/// O que o SQL diz quando o servidor não diz de onde vem a coluna:
/// - coluna de subconsulta (`j.id` de `FROM (SELECT id … FROM jobs) j`): o servidor informa a
///   tabela, mas não o banco nem a coluna real; os dois vêm do banco da aba e do item do `SELECT`,
///   e a coluna passa a ganhar as FKs e a PK de `jobs` como as outras;
/// - `ON s.id = j.sentence_id`: a coluna `j.sentence_id` (ou a mesma expressão calculada) aponta
///   para `sentence.id`.
fn query_links(set: &mut ResultSet, raw: &str, db: Option<&str>) -> Vec<(usize, ForeignKey)> {
    let Some(items) = select_items(raw).filter(|items| items.len() == set.columns.len()) else { return vec![] };
    if let Some(db) = db {
        for (origin, item) in set.origins.iter_mut().zip(&items) {
            if let (true, Some((_, column))) = (origin.db.is_empty() && !origin.org_table.is_empty(), &item.column) {
                origin.db = db.to_string();
                origin.org_name = column.clone();
            }
        }
    }
    join_links(raw)
        .into_iter()
        .filter_map(|link| {
            let ref_db = link.db.or_else(|| db.map(str::to_string))?;
            let fk = ForeignKey {
                name: "ON".into(),
                columns: vec![set.columns.get(link.column)?.clone()],
                ref_db,
                ref_table: link.table,
                ref_columns: vec![link.ref_column],
                on_delete: String::new(),
                on_update: String::new(),
                kind: LinkKind::Inferred,
            };
            Some((link.column, fk))
        })
        .collect()
}

/// Quantas tabelas de um resultado têm as FKs buscadas.
const MAX_FK_TABLES: usize = 12;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executed_acha_o_sql_para_a_barra() {
        let e = Executed::new("SELECT\n  a\nFROM t".into(), 1.5);
        assert_eq!(e.sql, "SELECT a FROM t");
        assert_eq!(e.raw, "SELECT\n  a\nFROM t");
    }

    #[test]
    fn abrir_em_nova_aba_troca_so_o_sql_executado_pelo_original() {
        let report = Arc::new(PlanReport {
            sql: "SELECT * FROM t WHERE id = '7'".into(),
            plan: serde_json::Value::Null,
            rewritten: None,
            notes: vec![],
            tabular: Default::default(),
            server: mygui_db::ServerInfo { flavor: "MySQL".into(), version: "8.4.0".into() },
            ms: 1,
        });
        let raw = "SELECT * FROM t WHERE id = '7'";
        let source = "SELECT * FROM t WHERE id = :id";
        let (sql, kept) = open_plan_target(source, raw, raw, &Some(report.clone()));
        assert_eq!(sql, source, "o próprio SQL executado volta ao texto com os marcadores");
        assert!(kept.is_none(), "o plano do SQL executado não vai junto");

        let suggestion = "SELECT * FROM t WHERE id = 7;\n";
        let (sql, kept) = open_plan_target(source, raw, suggestion, &Some(report.clone()));
        assert_eq!(sql, suggestion, "a reescrita sugerida abre o texto dela");
        assert!(kept.is_some(), "a reescrita sugerida mantém o plano dela");

        let rewritten = "SELECT t.id FROM t WHERE t.id = 7\n";
        let (sql, kept) = open_plan_target(source, raw, rewritten, &None);
        assert_eq!(sql, rewritten, "o SQL reescrito abre o texto dele");
        assert!(kept.is_none());

        let ai = "SELECT * FROM t WHERE id = 7\n";
        let (sql, kept) = open_plan_target(source, raw, ai, &None);
        assert_eq!(sql, ai, "a reescrita da IA abre o texto dela");
        assert!(kept.is_none());

        let (sql, kept) = open_plan_target("SELECT 1", "SELECT 1", "SELECT 1\n", &Some(report.clone()));
        assert_eq!(sql, "SELECT 1\n", "sem parâmetros nada é trocado");
        assert!(kept.is_some(), "sem parâmetros o plano é preservado");
    }

    #[test]
    fn rotulo_numera_e_corta_o_sql() {
        assert_eq!(label(1, "select 1"), "1 · select 1");
        assert_eq!(label(12, "SELECT\n  a,\n  b\nFROM t"), "12 · SELECT a, b FROM t");
        assert_eq!(label(3, "SELECT a, b, c, d FROM tabela_grande"), "3 · SELECT a, b, c, d…");
        assert_eq!(label(2, "  "), "2 · ");
    }
}
