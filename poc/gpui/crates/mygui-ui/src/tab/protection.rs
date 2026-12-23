//! Proteções de produção: identidade do destino, transação por aba e prévia de escrita.
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement,
    Render, StatefulInteractiveElement as _, Styled, Subscription, Task, WeakEntity, Window, div, px,
};
use mygui_core::plan::{self, Kind};
use mygui_core::sql::{
    danger_reason,
    production::{drop_databases, has_sql_directives, impact_select, verb},
};
use mygui_core::target::use_database;
use mygui_db::state_file::Environment;
use mygui_db::{ConnInfo, Session};

use super::Tab;
use super::confirm::preview;
use super::output::Output;
use super::runner::{Editable, Request, Runner};
use crate::connection::Connection;
use crate::theme::Palette;
use crate::widgets::button;

pub(crate) fn environment_color(environment: Environment, p: &Palette) -> Option<Hsla> {
    match environment {
        Environment::Unspecified => None,
        Environment::Local => Some(p.ok),
        Environment::Staging => Some(p.warn),
        Environment::Production => Some(p.err),
    }
}

impl Tab {
    pub(super) fn is_production(&self, cx: &App) -> bool {
        self.connection.read(cx).environment == Environment::Production
    }

    fn manual(connection: &Connection, preference: Option<bool>) -> bool {
        !connection.read_only && preference.unwrap_or(connection.environment == Environment::Production)
    }

    pub(super) fn runner_for(connection: &Connection, preference: Option<bool>) -> Runner {
        Runner::protected(connection.info.clone(), connection.read_only, Self::manual(connection, preference))
    }

    pub(super) fn sync_runner(&mut self, cx: &mut Context<Self>) -> bool {
        let connection = self.connection.read(cx);
        let policy = (connection.read_only, Self::manual(connection, self.manual_override));
        if self.runner.uses(&connection.info) && self.runner.policy() == policy {
            return true;
        }
        if self.runner.transaction().is_some() {
            self.protection_error("Encerre a transação antes de usar a nova configuração da conexão.", cx);
            return false;
        }
        let runner = Self::runner_for(connection, self.manual_override);
        self.runner.close();
        self.runner = runner;
        true
    }

    pub(crate) fn has_managed_work(&self) -> bool {
        self.runner.transaction().is_some() || (self.runner.policy().1 && self.is_running())
    }

    pub(crate) fn close_runner(&self) {
        self.runner.close();
        if let Some(transfer) = &self.transfer {
            transfer.stop();
        }
    }

    pub(super) fn observe_protection(connection: &Entity<Connection>, cx: &mut Context<Self>) -> Subscription {
        cx.observe(connection, |t, _, cx| {
            let connection = t.connection.read(cx);
            let policy = (connection.read_only, Self::manual(connection, t.manual_override));
            if !t.has_managed_work() && t.runner.policy() != policy {
                t.runner.close();
                t.runner = Self::runner_for(connection, t.manual_override);
            }
            t.revoke_grid_editing(cx);
            cx.notify();
        })
    }

    pub(super) fn grid_protection(&self, cx: &App) -> Option<&'static str> {
        let connection = self.connection.read(cx);
        if connection.read_only {
            Some("Conexão somente leitura.")
        } else if Self::manual(connection, self.manual_override) || self.runner.transaction().is_some() {
            Some("Use o editor SQL para gravar durante o modo transação manual.")
        } else {
            None
        }
    }

    pub(super) fn revoke_grid_editing(&self, cx: &mut Context<Self>) {
        let Some(reason) = self.grid_protection(cx) else { return };
        for output in std::iter::once(&self.output).chain(self.results.iter().map(|r| &r.output)) {
            if let Output::Grid(g) = output {
                g.table.update(cx, |table, cx| {
                    let grid = table.delegate_mut();
                    if grid.edit().editable.reason.as_deref() == Some(reason) {
                        return;
                    }
                    grid.discard();
                    grid.set_editable(Editable { reason: Some(reason.into()), ..Editable::default() });
                    table.refresh(cx);
                    cx.notify();
                });
            }
        }
    }

    pub(super) fn protection_error(&mut self, error: impl Into<gpui_kit::SharedString>, cx: &mut Context<Self>) {
        self.output = Output::Error(error.into());
        cx.notify();
    }

    fn toggle_manual(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() || self.runner.transaction().is_some() || self.connection.read(cx).read_only {
            return;
        }
        if self.has_pending_edits(cx) {
            self.confirm_discard(|t, window, cx| t.toggle_manual(window, cx), window, cx);
            return;
        }
        self.manual_override = Some(!Self::manual(self.connection.read(cx), self.manual_override));
        self.sync_runner(cx);
        self.revoke_grid_editing(cx);
        cx.notify();
    }

    fn finish_transaction(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() || self.runner.transaction().is_none() {
            return;
        }
        if commit && self.connection.read(cx).read_only {
            self.toast("A conexão passou para somente leitura. Use Rollback.", window, cx);
            return;
        }
        self.tx_busy = true;
        cx.notify();
        let runner = self.runner.clone();
        let work = cx.background_spawn(async move { runner.execute(None, Request::FinishTransaction { commit }) });
        self.task = cx.spawn_in(window, async move |tab, cx| {
            let result = work.await;
            _ = tab.update_in(cx, |t, window, cx| {
                t.tx_busy = false;
                match result {
                    Ok(_) => t.toast(if commit { "Transação confirmada" } else { "Transação revertida" }, window, cx),
                    Err(error) => {
                        t.avisa_senha_expirada(&error, cx);
                        t.protection_error(error.to_string(), cx);
                    }
                }
            });
        });
    }

    pub(super) fn protection_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let connection = self.connection.read(cx);
        let manual = Self::manual(connection, self.manual_override);
        let pending = self.runner.transaction();
        if connection.environment == Environment::Unspecified
            && !connection.read_only
            && !manual
            && pending.is_none()
            && self.manual_override.is_none()
        {
            return None;
        }
        let can_toggle = !connection.read_only && !self.is_running() && pending.is_none();
        let can_finish = !self.is_running() && pending.is_some();
        let can_commit = can_finish && !connection.read_only;
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .bg(p.bg2)
                .border_b_1()
                .border_color(p.line)
                .text_size(px(12.))
                .children(
                    environment_color(connection.environment, p)
                        .map(|color| div().text_color(color).child(connection.environment.label())),
                )
                .children(connection.read_only.then(|| div().text_color(p.warn).child("Somente leitura")))
                .children((!connection.read_only || pending.is_some()).then(|| {
                    button("manual-mode", p)
                        .child(if manual { "Transação manual" } else { "Autocommit" })
                        .when(can_toggle, |b| b.on_click(cx.listener(|t, _, w, cx| t.toggle_manual(w, cx))))
                        .when(!can_toggle, |b| b.opacity(0.55))
                }))
                .children(
                    pending.map(|count| div().text_color(p.warn).child(format!("{count} comando(s) pendente(s)"))),
                )
                .children((manual || pending.is_some()).then(|| {
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("tx-commit", p)
                                .child("Commit")
                                .when(can_commit, |b| {
                                    b.on_click(cx.listener(|t, _, w, cx| t.finish_transaction(true, w, cx)))
                                })
                                .when(!can_commit, |b| b.opacity(0.55)),
                        )
                        .child(
                            button("tx-rollback", p)
                                .child("Rollback")
                                .when(can_finish, |b| {
                                    b.on_click(cx.listener(|t, _, w, cx| t.finish_transaction(false, w, cx)))
                                })
                                .when(!can_finish, |b| b.opacity(0.55)),
                        )
                }))
                .into_any_element(),
        )
    }

    /// Devolve true se a proteção barrou a execução ou abriu o diálogo.
    pub(super) fn confirm_production(
        &mut self,
        items: &[String],
        then: impl Fn(&mut Tab, &mut Window, &mut Context<Tab>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if items.iter().any(|sql| has_sql_directives(sql)) {
            self.protection_error("Comentários executáveis e hints não são aceitos em produção.", cx);
            return true;
        }
        let info = self.connection.read(cx).info.clone();
        let checks = match Checks::for_script(items, info.db.as_deref()) {
            Ok(checks) => checks,
            Err(error) => {
                self.protection_error(error, cx);
                return true;
            }
        };
        if checks.commands.is_empty() {
            return false;
        }
        let tab = cx.entity().downgrade();
        let form = cx.new(|cx| Confirmation::new(tab, info, checks, Rc::new(then), window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title("Confirmar execução em produção").w(px(560.)).on_ok(|_, _, _| false).child(form.clone())
        });
        true
    }
}

#[derive(Default)]
struct Checks {
    commands: Vec<(String, Option<&'static str>)>,
    databases: Vec<String>,
    estimates: Vec<(usize, String, Option<String>)>,
}

impl Checks {
    fn for_script(items: &[String], initial_db: Option<&str>) -> Result<Self, &'static str> {
        let mut result = Self::default();
        let mut db = initial_db.map(str::to_owned);
        let mut changed_session = false;
        for sql in items {
            let dbs = drop_databases(sql, db.as_deref())?;
            let op = verb(sql);
            let impact = matches!(op.as_deref(), Some("UPDATE" | "DELETE"));
            let danger = danger_reason(sql);
            if impact || !dbs.is_empty() || danger.is_some() {
                if impact {
                    if changed_session {
                        return Err(
                            "Execute o UPDATE ou DELETE separadamente após alterar a sessão ou a estrutura, para conferir a prévia no destino correto.",
                        );
                    }
                    result.estimates.push((result.commands.len(), sql.clone(), db.clone()));
                }
                for name in dbs {
                    if !result.databases.contains(&name) {
                        result.databases.push(name);
                    }
                }
                result.commands.push((preview(sql), danger));
            }
            if let Some(use_db) = use_database(sql) {
                db = Some(use_db);
            } else if matches!(
                op.as_deref(),
                Some("CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "SET" | "CALL")
            ) {
                changed_session = true;
            }
        }
        Ok(result)
    }
}

type Resume = Rc<dyn Fn(&mut Tab, &mut Window, &mut Context<Tab>)>;

struct Confirmation {
    tab: WeakEntity<Tab>,
    info: Arc<ConnInfo>,
    checks: Checks,
    typed: Option<Entity<InputState>>,
    results: Option<Vec<(usize, String)>>,
    then: Resume,
    _sub: Option<Subscription>,
    _work: Task<()>,
}

impl Confirmation {
    fn new(
        tab: WeakEntity<Tab>,
        info: Arc<ConnInfo>,
        mut checks: Checks,
        then: Resume,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let typed = (!checks.databases.is_empty())
            .then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Nome do banco")));
        let sub = typed.as_ref().map(|input| cx.observe(input, |_, _, cx| cx.notify()));
        let estimates = std::mem::take(&mut checks.estimates);
        let (results, work) = if estimates.is_empty() {
            (Some(Vec::new()), Task::ready(()))
        } else {
            let info = info.clone();
            let work = cx.background_spawn(async move {
                estimates
                    .into_iter()
                    .map(|(index, sql, db)| {
                        let mut info = (*info).clone();
                        info.db = db;
                        (index, estimate(&info, &sql))
                    })
                    .collect()
            });
            (
                None,
                cx.spawn(async move |this, cx| {
                    let results = work.await;
                    _ = this.update(cx, |this, cx| {
                        this.results = Some(results);
                        cx.notify();
                    });
                }),
            )
        };
        Self { tab, info, checks, typed, results, then, _sub: sub, _work: work }
    }

    fn ready(&self, cx: &App) -> bool {
        self.results.is_some()
            && self
                .typed
                .as_ref()
                .is_none_or(|input| input.read(cx).value().as_str() == self.checks.databases.join(", "))
    }

    fn run(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        window.close_dialog(cx);
        _ = self.tab.update(cx, |tab, cx| {
            if !tab.is_production(cx) || !Arc::ptr_eq(&self.info, &tab.connection.read(cx).info) {
                tab.protection_error("O destino mudou. Execute novamente para revisar a operação.", cx);
                return;
            }
            (self.then)(tab, window, cx);
        });
    }
}

impl Render for Confirmation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let ready = self.ready(cx);
        let commands = self.checks.commands.iter().enumerate().map(|(index, (sql, danger))| {
            let result = self.results.as_ref().and_then(|r| r.iter().find(|(i, _)| *i == index));
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded(px(6.))
                .bg(p.bg2)
                .child(div().font_family(Palette::mono(cx)).text_size(px(12.)).child(sql.clone()))
                .children(danger.map(|reason| div().text_color(p.warn).child(reason)))
                .children(result.map(|(_, estimate)| div().child(estimate.clone())))
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("production-commands")
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(commands),
            )
            .children(self.results.is_none().then(|| div().child("Calculando estimativa com EXPLAIN…")))
            .children(self.typed.as_ref().map(|input| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(format!("Digite exatamente {} para confirmar o DROP.", self.checks.databases.join(", ")))
                    .child(Input::new(input))
            }))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        button("production-cancel", &p)
                            .child("Cancelar")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        button("production-run", &p)
                            .child("Executar")
                            .when(ready, |b| {
                                b.border_color(p.err)
                                    .text_color(p.err)
                                    .on_click(cx.listener(|this, _, window, cx| this.run(window, cx)))
                            })
                            .when(!ready, |b| b.opacity(0.55)),
                    ),
            )
    }
}

fn estimate(info: &ConnInfo, sql: &str) -> String {
    let estimate = impact_select(sql).and_then(|select| {
        let mut session = Session::connect(info).ok()?;
        session.set_transaction_read_only().ok()?;
        let report = session.explain(&select).ok()?;
        let plan = plan::parse(&report.plan).ok()?;
        let nodes = plan.nodes();
        let mut tables = nodes.iter().filter(|(node, _)| node.kind == Kind::Table && !node.sub);
        let (node, _) = tables.next()?;
        if tables.next().is_some() {
            return None;
        }
        node.est
            .rows
            .or_else(|| {
                let (scan, filtered) = (node.est.scan?, node.est.filtered?);
                Some(scan * filtered / 100.0)
            })
            .filter(|rows| rows.is_finite() && *rows >= 0.)
    });
    match estimate {
        Some(rows) => format!(
            "Estimativa do EXPLAIN do filtro: cerca de {rows:.0} linha(s) candidatas. A prévia não inclui alterações pendentes desta aba."
        ),
        None => "O EXPLAIN não forneceu uma estimativa de linhas afetadas. Revise o comando antes de executar.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explain_prod_mostra_estimativa_sem_alterar_o_banco() {
        let Ok(url) = std::env::var("MYGUI_TEST_DSN") else { return };
        let info = ConnInfo::from_url(&url).expect("DSN");
        let mut session = Session::connect(&info).unwrap();
        session.query("DROP TABLE IF EXISTS mygui_175_explain", 1).unwrap();
        session.query("CREATE TABLE mygui_175_explain (id INT PRIMARY KEY) ENGINE=InnoDB", 1).unwrap();
        session.query("INSERT INTO mygui_175_explain VALUES (1)", 1).unwrap();
        for sql in ["UPDATE mygui_175_explain SET id = 2 WHERE id = 1", "DELETE FROM mygui_175_explain WHERE id = 1"] {
            let impact = estimate(&info, sql);
            assert!(impact.contains("cerca de 1 linha"), "{sql}: {impact}");
            let before = session.query("SELECT id FROM mygui_175_explain", 1).unwrap();
            assert_eq!(before[0].rows[0][0].as_deref(), Some("1"));
        }
        session.query("DROP TABLE mygui_175_explain", 1).unwrap();
    }

    #[test]
    fn verifica_o_destino_de_cada_drop_e_prepara_a_previa() {
        let sql = ["USE stage", "UPDATE t SET a=1 WHERE id=2", "DROP TABLE other.t, t"].map(String::from);
        let checks = Checks::for_script(&sql, Some("first")).unwrap();
        assert_eq!(checks.databases, ["other", "stage"]);
        assert_eq!(checks.estimates[0].2.as_deref(), Some("stage"));
        assert_eq!(checks.commands.len(), 2);
    }

    #[test]
    fn pede_previa_separada_quando_o_script_muda_a_estrutura() {
        let sql = ["CREATE TABLE t (i INT)", "DELETE FROM t WHERE i = 1"].map(String::from);
        assert!(Checks::for_script(&sql, Some("demo")).is_err());
    }
}
