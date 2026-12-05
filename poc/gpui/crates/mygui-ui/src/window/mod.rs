//! A janela principal: cabeçalho, lateral de tabelas, abas e a aba ativa.
mod header;
mod sidebar;
mod tab_bar;

use std::collections::HashSet;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement, IntoElement, KeyBinding, ParentElement,
    Render, Styled, Subscription, Window, actions, div, px,
};

use gpui_kit::component::WindowExt as _;

use crate::connection::Connection;
use crate::tab::{Tab, TabEvent};
use crate::theme::Palette;
use crate::update::Updater;

actions!(window, [NewTab, CloseTab, NextTab, PrevTab]);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("alt-n", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("alt-w", CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
    ]);
}

pub struct MainWindow {
    tabs: Vec<Entity<Tab>>,
    active: usize,
    filter: Entity<InputState>,
    sidebar: bool,
    open_tables: HashSet<String>,
    updater: Entity<Updater>,
    _subs: Vec<Subscription>,
}

impl MainWindow {
    /// `relaunch` diz como reabrir o app depois de uma atualização (argumentos e DSN).
    pub fn new(
        connection: Entity<Connection>,
        relaunch: mygui_update::Relaunch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::theme::follow_system(window, cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar tabelas…"));
        let updater = cx.new(|cx| Updater::new(relaunch, cx));
        let subs = vec![
            cx.observe(&updater, |_, _, cx| cx.notify()),
            cx.subscribe(&filter, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let mut this = MainWindow {
            tabs: vec![],
            active: 0,
            filter,
            sidebar: true,
            open_tables: HashSet::new(),
            updater,
            _subs: subs,
        };
        this.push_tab(connection, "", window, cx);
        this
    }

    /// Conexão da aba ativa: é ela que o cabeçalho, a lateral e o autocomplete mostram.
    pub fn active_connection(&self, cx: &App) -> Entity<Connection> {
        self.active_tab().read(cx).connection().clone()
    }

    pub fn updater(&self) -> &Entity<Updater> {
        &self.updater
    }

    pub fn tabs(&self) -> &[Entity<Tab>] {
        &self.tabs
    }

    pub fn active_tab(&self) -> &Entity<Tab> {
        &self.tabs[self.active]
    }

    /// Aba nova com a mesma conexão (e banco) da aba ativa; a conexão depois é só dela.
    pub fn new_tab(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) -> Entity<Tab> {
        let source = self.active_connection(cx);
        let connection = Connection::duplicate(&source, cx);
        self.push_tab(connection, sql, window, cx)
    }

    fn push_tab(
        &mut self,
        connection: Entity<Connection>,
        sql: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Tab> {
        let tab = cx.new(|cx| Tab::new(sql, connection, window, cx));
        // a aba mudou (conexão, banco, sessão): a janela redesenha o cabeçalho e a lateral
        self._subs.push(cx.observe(&tab, |_, _, cx| cx.notify()));
        // Ctrl+clique no ↗ de uma FK: o registro abre numa aba nova, já executado
        self._subs.push(cx.subscribe_in(&tab, window, |this, _, e: &TabEvent, window, cx| match e {
            TabEvent::Open { sql } => {
                let tab = this.new_tab(sql, window, cx);
                tab.update(cx, |t, cx| t.run(false, window, cx));
            }
        }));
        self.tabs.push(tab.clone());
        self.activate(self.tabs.len() - 1, window, cx);
        tab
    }

    pub fn activate(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = i.min(self.tabs.len().saturating_sub(1));
        let editor = self.tabs[self.active].read(cx).editor.clone();
        window.focus(&editor.focus_handle(cx), cx);
        cx.notify();
    }

    /// Fechar a última aba abre uma vazia: a janela nunca fica sem editor.
    pub fn close(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if i >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(i);
        if self.tabs.is_empty() {
            let source = removed.read(cx).connection().clone();
            let connection = Connection::duplicate(&source, cx);
            self.push_tab(connection, "", window, cx);
        } else {
            let next = if self.active > i || self.active == self.tabs.len() {
                self.active.saturating_sub(1)
            } else {
                self.active
            };
            self.activate(next, window, cx);
        }
    }

    /// Clique na versão do cabeçalho: checagem manual.
    pub fn check_updates(&mut self, cx: &mut Context<Self>) {
        self.updater.update(cx, |u, cx| u.check(true, cx));
    }

    /// Botão "⬆ Atualizar": se há edições pendentes em alguma aba, pergunta antes. Não descarta
    /// antecipadamente: em sucesso o app encerra (`cx.quit()`); em falha/rollback as edições seguem
    /// preservadas na janela aberta.
    pub fn request_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.updater.read(cx).phase, crate::update::Phase::Available(_)) {
            return;
        }
        let pending = self.tabs.iter().filter(|t| t.read(cx).has_pending_edits(cx)).count();
        if pending == 0 {
            self.updater.update(cx, |u, cx| u.install(cx));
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
                    _ = this.update(cx, |w, cx| {
                        w.updater.update(cx, |u, cx| u.install(cx));
                    });
                    true
                })
        });
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar = !self.sidebar;
        cx.notify();
    }

    /// ≡ na lateral: mostra ou esconde as colunas da tabela.
    pub fn toggle_columns(&mut self, table: &str, cx: &mut Context<Self>) {
        if !self.open_tables.remove(table) {
            self.open_tables.insert(table.to_string());
        }
        cx.notify();
    }

    /// ⟳ na lateral: relê tabelas e colunas (depois de criar ou alterar tabelas).
    pub fn reload_schema(&mut self, cx: &mut Context<Self>) {
        let connection = self.active_connection(cx);
        connection.update(cx, |c, cx| c.reload(cx));
    }

    fn cycle(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len() as isize;
        self.activate((self.active as isize + step).rem_euclid(n) as usize, window, cx);
    }
}

impl Render for MainWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let header = header::render(self, &p, cx);
        let schema = self.active_connection(cx).read(cx).schema.clone();
        let sidebar =
            self.sidebar.then(|| sidebar::render(&self.filter.clone(), &schema, &self.open_tables.clone(), &p, cx));
        let tab_bar = tab_bar::render(&self.tabs.clone(), self.active, &p, cx);
        div()
            .key_context("MainWindow")
            .on_action(cx.listener(|this, _: &NewTab, window, cx| _ = this.new_tab("", window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| this.close(this.active, window, cx)))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| this.cycle(-1, window, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg)
            .text_color(p.fg)
            .font_family(Palette::ui(cx))
            .text_size(px(14.))
            .child(header)
            .child(
                div().flex().flex_1().min_h_0().children(sidebar).child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(tab_bar)
                        .child(div().flex_1().min_h_0().child(self.active_tab().clone())),
                ),
            )
    }
}
