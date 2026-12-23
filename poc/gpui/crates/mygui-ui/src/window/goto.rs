//! Paletas de objetos, comandos e histórico. O catálogo só é lido ao abrir o Ctrl+P.
use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Task,
    WeakEntity, Window, actions, div, px,
};
use mygui_core::fuzzy;
use mygui_db::{CatalogKind, CatalogObject, ConnInfo, Session};

use super::MainWindow;
use crate::connection::Status;
use crate::theme::Palette;
use crate::widgets::button;

actions!(goto, [GoToPrev, GoToNext, GoToOpen, GoToStructure, GoToInsert]);

const SHOWN: usize = 50;

pub(super) fn bind_keys(cx: &mut App) {
    const CTX: Option<&str> = Some("GoTo > Input");
    cx.bind_keys([
        KeyBinding::new("up", GoToPrev, CTX),
        KeyBinding::new("down", GoToNext, CTX),
        KeyBinding::new("enter", GoToOpen, CTX),
        KeyBinding::new("shift-enter", GoToStructure, CTX),
        KeyBinding::new("alt-enter", GoToInsert, CTX),
    ]);
}

#[derive(Clone, Copy)]
enum Pick {
    Data,
    Structure,
    Insert,
}

#[derive(Clone, Copy)]
enum Mode {
    Objects,
    Databases,
    Connections,
    Commands,
    History,
}

impl Mode {
    fn title(self) -> &'static str {
        match self {
            Self::Objects => "Ir para",
            Self::Databases => "Trocar banco",
            Self::Connections => "Trocar conexão",
            Self::Commands => "Comandos",
            Self::History => "Histórico de consultas",
        }
    }

    fn uses_catalog(self) -> bool {
        matches!(self, Self::Objects | Self::Databases)
    }
}

pub(super) type CommandFn = fn(&mut MainWindow, &mut Window, &mut Context<MainWindow>);

enum Target {
    Connection(Option<String>),
    Object { alias: Option<String>, object: CatalogObject },
    History(String),
    Command(CommandFn),
}

struct Item {
    name: SharedString,
    detail: SharedString,
    search: String,
    target: Target,
}

impl Item {
    fn connection(alias: Option<String>, name: String) -> Self {
        Self { search: name.clone(), name: name.into(), detail: "conexão".into(), target: Target::Connection(alias) }
    }

    fn object(alias: Option<String>, object: CatalogObject) -> Self {
        let kind = match object.kind {
            CatalogKind::Database => "banco",
            CatalogKind::Table => "tabela",
            CatalogKind::View => "view",
            CatalogKind::Column => "coluna",
            CatalogKind::Procedure => "procedure",
            CatalogKind::Function => "função",
            CatalogKind::Trigger => "trigger",
        };
        let server = alias.as_deref().unwrap_or("conexão local");
        let path = if object.table.is_empty() { object.db.clone() } else { format!("{}.{}", object.db, object.table) };
        Self {
            name: object.name.clone().into(),
            detail: format!("{kind} · {server} · {path}").into(),
            search: format!("{server}.{path}.{} {kind}", object.name),
            target: Target::Object { alias, object },
        }
    }
}

type Sources = Vec<(Option<String>, Arc<ConnInfo>)>;

struct GoToView {
    win: WeakEntity<MainWindow>,
    mode: Mode,
    active: (Option<String>, Option<String>),
    items: Vec<Item>,
    query: Entity<InputState>,
    by_name: fuzzy::Index,
    by_path: fuzzy::Index,
    found: Vec<usize>,
    selected: usize,
    scroll: ScrollHandle,
    pending: usize,
    failed: usize,
    _sub: Subscription,
    _load: Task<()>,
}

impl GoToView {
    fn new(
        win: WeakEntity<MainWindow>,
        mode: Mode,
        active: (Option<String>, Option<String>),
        items: Vec<Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Buscar…"));
        let _sub = cx.subscribe(&query, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.refresh(cx);
            }
        });
        let mut this = Self {
            win,
            mode,
            active,
            items,
            query,
            by_name: fuzzy::Index::default(),
            by_path: fuzzy::Index::default(),
            found: vec![],
            selected: 0,
            scroll: ScrollHandle::new(),
            pending: 0,
            failed: 0,
            _sub,
            _load: Task::ready(()),
        };
        this.reindex(cx);
        this
    }

    fn reload_catalog(&mut self, seed: Vec<Item>, sources: Sources, cx: &mut Context<Self>) {
        self.items = seed;
        self.pending = sources.len();
        self.failed = 0;
        self.reindex(cx);
        self._load = cx.spawn(async move |this, cx| {
            for (alias, info) in sources {
                let result = cx.background_executor().spawn(async move {
                    let info = ConnInfo { db: None, ..(*info).clone() };
                    Session::connect(&info)?.palette_catalog()
                }).await;
                if this.update(cx, |this, cx| {
                    this.pending -= 1;
                    match result {
                        Ok(objects) => {
                            this.items.retain(|item| !matches!(&item.target, Target::Object { alias: source, .. } if source == &alias));
                            this.items.extend(objects.into_iter()
                                .filter(|o| !matches!(this.mode, Mode::Databases) || o.kind == CatalogKind::Database)
                                .map(|o| Item::object(alias.clone(), o)));
                            this.reindex(cx);
                        }
                        Err(_) => { this.failed += 1; cx.notify(); }
                    }
                }).is_err() { break; }
            }
        });
    }

    fn reindex(&mut self, cx: &mut Context<Self>) {
        if matches!(self.mode, Mode::Objects) {
            let (active_alias, active_db) = &self.active;
            // Sem busca, o Ctrl+P continua começando pelas tabelas/views da aba ativa.
            self.items.sort_by_key(|item| match &item.target {
                Target::Object { alias, object }
                    if alias == active_alias
                        && Some(object.db.as_str()) == active_db.as_deref()
                        && matches!(object.kind, CatalogKind::Table | CatalogKind::View) =>
                {
                    0
                }
                Target::Connection(_)
                | Target::Object { object: CatalogObject { kind: CatalogKind::Database, .. }, .. } => 1,
                _ => 2,
            });
        }
        self.by_name = fuzzy::Index::new(self.items.iter().map(|i| i.name.as_ref()));
        self.by_path = fuzzy::Index::new(self.items.iter().map(|i| i.search.as_str()));
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value();
        self.found = self.by_name.rank(&query, SHOWN);
        if !query.trim().is_empty() && self.found.len() < SHOWN {
            let mut seen: HashSet<_> = self.found.iter().copied().collect();
            self.found.extend(
                self.by_path
                    .rank(&query, 2 * SHOWN)
                    .into_iter()
                    .filter(|i| seen.insert(*i))
                    .take(SHOWN - self.found.len()),
            );
        }
        self.selected = 0;
        self.scroll.scroll_to_item(0);
        cx.notify();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.found.len();
        if n > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(n as isize) as usize;
            self.scroll.scroll_to_item(self.selected);
            cx.notify();
        }
    }

    fn pick(&self, row: usize, how: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&k) = self.found.get(row) else { return };
        let target = &self.items[k].target;
        if !matches!(how, Pick::Data) && !matches!(target, Target::Object { .. }) {
            return;
        }
        window.close_dialog(cx);
        _ = self.win.update(cx, |w, cx| match target {
            Target::Object { alias, object } => w.pick_catalog(alias, object, how, window, cx),
            Target::Connection(alias) => {
                let db = alias.as_ref().and_then(|a| w.last_db.get(a)).cloned();
                let conn = w.target(alias.clone(), db, cx);
                if conn.read(cx).is_disconnected() {
                    conn.update(cx, |c, cx| c.reload(cx));
                }
                w.open_tab("", conn, window, cx);
            }
            Target::History(sql) => w.insert_history(sql, window, cx),
            Target::Command(run) => run(w, window, cx),
        });
    }
}

impl Render for GoToView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let rows: Vec<_> = self
            .found
            .iter()
            .enumerate()
            .map(|(row, &k)| {
                let item = &self.items[k];
                div()
                    .id(("goto", row))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px(px(12.))
                    .py(px(5.))
                    .bg(if row == self.selected { p.bg3 } else { p.bg })
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.bg3))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(row, Pick::Data, window, cx)))
                    .child(div().min_w_0().truncate().text_size(px(13.)).child(item.name.clone()))
                    .child(
                        div()
                            .max_w(px(270.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(p.mut_)
                            .child(item.detail.clone()),
                    )
            })
            .collect();
        let empty = rows.is_empty() && self.pending == 0;
        let status = if self.pending > 0 {
            Some("Carregando os objetos das conexões abertas…")
        } else if self.failed > 0 {
            Some("O catálogo de uma ou mais conexões está indisponível.")
        } else {
            None
        };
        let hint = match self.mode {
            Mode::Objects => "Enter abre · Shift+Enter estrutura · Alt+Enter insere",
            Mode::History => "Enter coloca a consulta no editor",
            _ => "Enter seleciona",
        };
        div()
            .key_context("GoTo")
            .on_action(cx.listener(|this, _: &GoToPrev, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &GoToNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &GoToOpen, window, cx| this.pick(this.selected, Pick::Data, window, cx)))
            .on_action(
                cx.listener(|this, _: &GoToStructure, window, cx| {
                    this.pick(this.selected, Pick::Structure, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &GoToInsert, window, cx| this.pick(this.selected, Pick::Insert, window, cx)),
            )
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().flex().gap_2().child(div().flex_1().child(Input::new(&self.query))).children(
                self.mode.uses_catalog().then(|| {
                    button("goto-reload", &p).child("⟳").on_click(cx.listener(|this, _, _, cx| {
                        let data = this.win.upgrade().map(|w| w.read(cx).catalog_seed(this.mode, cx));
                        if let Some((seed, sources)) = data {
                            this.reload_catalog(seed, sources, cx);
                        }
                    }))
                }),
            ))
            .child(
                div()
                    .id("goto-list")
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows)
                    .children(empty.then(|| div().p(px(16.)).text_color(p.mut_).child("Nada por aqui."))),
            )
            .children(status.map(|s| div().text_size(px(12.)).text_color(p.mut_).child(s)))
            .child(div().text_size(px(12.)).text_color(p.mut_).child(hint))
    }
}

impl MainWindow {
    pub fn open_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(Mode::Objects, window, cx);
    }

    pub(super) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(Mode::Commands, window, cx);
    }

    pub(super) fn open_fuzzy_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(Mode::History, window, cx);
    }

    pub(super) fn open_database_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(Mode::Databases, window, cx);
    }

    pub(super) fn open_connection_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(Mode::Connections, window, cx);
    }

    fn open_palette(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let win = cx.entity().downgrade();
        let items = match mode {
            Mode::Objects | Mode::Databases => vec![],
            Mode::Connections => self.connection_items(cx),
            Mode::Commands => {
                let perguntar = self.active_tab().read(cx).can_perguntar(cx);
                super::commands::COMMANDS
                    .iter()
                    .filter(|c| comando_visivel(c.0, perguntar))
                    .map(|&(name, keys, run)| Item {
                        name: name.into(),
                        detail: keys.into(),
                        search: format!("{name} {keys}"),
                        target: Target::Command(run),
                    })
                    .collect()
            }
            Mode::History => self
                .hist
                .iter()
                .map(|h| {
                    let sql = h.sql.split_whitespace().collect::<Vec<_>>().join(" ");
                    Item {
                        name: sql.clone().into(),
                        detail: format!("{} · {}", h.alias, h.db).into(),
                        search: format!("{sql} {} {}", h.alias, h.db),
                        target: Target::History(h.sql.clone()),
                    }
                })
                .collect(),
        };
        let active = self.active_connection(cx);
        let active = active.read(cx);
        let active = (active.alias.clone(), active.info.db.clone());
        let view = cx.new(|cx| GoToView::new(win, mode, active, items, window, cx));
        if mode.uses_catalog() {
            let (seed, sources) = self.catalog_seed(mode, cx);
            view.update(cx, |v, cx| v.reload_catalog(seed, sources, cx));
        }
        let input = view.read(cx).query.read(cx).focus_handle(cx);
        window.open_dialog(cx, move |dialog, _, _| dialog.title(mode.title()).w(px(620.)).child(view.clone()));
        window.focus(&input, cx);
    }

    fn connection_items(&self, cx: &App) -> Vec<Item> {
        let active = self.active_connection(cx);
        let active = active.read(cx);
        let mut items: Vec<_> =
            self.saved.iter().map(|s| Item::connection(Some(s.alias.clone()), s.alias.clone())).collect();
        if active.alias.is_none() {
            items.insert(0, Item::connection(None, active.label()));
        }
        items
    }

    fn catalog_seed(&self, mode: Mode, cx: &App) -> (Vec<Item>, Sources) {
        let mut items = Vec::new();
        let mut sources = Vec::new();
        let mut aliases = HashSet::new();
        let mut seeded = HashSet::new();
        let mut listed = HashSet::new();
        let active = self.active_connection(cx);
        let connections =
            std::iter::once(active).chain(self.tabs().iter().map(|tab| tab.read(cx).connection().clone()));
        for conn in connections {
            let c = conn.read(cx);
            if matches!(c.status, Status::Connected { .. }) && aliases.insert(c.alias.clone()) {
                sources.push((c.alias.clone(), c.info.clone()));
            }
            if !seeded.insert((c.alias.clone(), c.schema.db.clone())) {
                continue;
            }
            if matches!(mode, Mode::Objects) {
                for t in &c.schema.tables {
                    items.push(Item::object(
                        c.alias.clone(),
                        CatalogObject {
                            kind: if t.view { CatalogKind::View } else { CatalogKind::Table },
                            db: c.schema.db.clone(),
                            table: String::new(),
                            name: t.name.clone(),
                        },
                    ));
                }
            }
            if listed.insert(c.alias.clone()) {
                for name in c.databases.iter() {
                    items.push(Item::object(
                        c.alias.clone(),
                        CatalogObject {
                            kind: CatalogKind::Database,
                            db: name.clone(),
                            table: String::new(),
                            name: name.clone(),
                        },
                    ));
                }
            }
        }
        if matches!(mode, Mode::Objects) {
            items.extend(self.connection_items(cx));
        }
        (items, sources)
    }

    fn pick_catalog(
        &mut self,
        alias: &Option<String>,
        object: &CatalogObject,
        how: Pick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(how, Pick::Insert) {
            self.revelar_aba(window, cx);
            let active = self.active_connection(cx);
            let same_server = &active.read(cx).alias == alias;
            let current_db = active.read(cx).info.db.as_deref();
            let sql = insertion(object, !same_server || current_db != Some(&object.db));
            let tab = if same_server {
                self.active_tab().clone()
            } else {
                let conn = self.target(alias.clone(), Some(object.db.clone()), cx);
                self.open_tab("", conn, window, cx)
            };
            let editor = tab.read(cx).editor.clone();
            editor.update(cx, |e, cx| e.insert(sql, window, cx));
            window.focus(&editor.focus_handle(cx), cx);
            return;
        }
        let conn = self.target(alias.clone(), Some(object.db.clone()), cx);
        let sql = object_sql(object, how);
        let tab = self.open_tab(sql.as_deref().unwrap_or_default(), conn, window, cx);
        if sql.is_some() {
            tab.update(cx, |t, cx| t.run(false, window, cx));
        }
    }
}

/// Um comando da paleta aparece? "Perguntar ao resultado" só quando o botão "✨ Perguntar…" aparece
/// (`perguntar`, de `Tab::can_perguntar`), para a paleta e o botão seguirem a mesma regra.
pub(super) fn comando_visivel(nome: &str, perguntar: bool) -> bool {
    nome != super::commands::PERGUNTAR_RESULTADO || perguntar
}

fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn insertion(object: &CatalogObject, qualify: bool) -> String {
    let name = ident(&object.name);
    if object.kind == CatalogKind::Database {
        return name;
    }
    let name = if object.kind == CatalogKind::Column { format!("{}.{}", ident(&object.table), name) } else { name };
    if qualify { format!("{}.{}", ident(&object.db), name) } else { name }
}

fn object_sql(object: &CatalogObject, how: Pick) -> Option<String> {
    let name = ident(&object.name);
    let sql = match object.kind {
        CatalogKind::Database => return None,
        CatalogKind::Table | CatalogKind::View if matches!(how, Pick::Data) => {
            format!("SELECT * FROM {name} LIMIT 200;")
        }
        CatalogKind::Table | CatalogKind::View => format!("DESCRIBE {name};"),
        CatalogKind::Column if matches!(how, Pick::Data) => {
            format!("SELECT {name} FROM {} LIMIT 200;", ident(&object.table))
        }
        CatalogKind::Column => format!("DESCRIBE {};", ident(&object.table)),
        CatalogKind::Procedure => format!("SHOW CREATE PROCEDURE {name};"),
        CatalogKind::Function => format!("SHOW CREATE FUNCTION {name};"),
        CatalogKind::Trigger => format!("SHOW CREATE TRIGGER {name};"),
    };
    Some(sql)
}

#[cfg(test)]
mod tests {
    #[test]
    fn perguntar_ao_resultado_so_na_paleta_quando_o_botao_aparece() {
        use super::super::commands::PERGUNTAR_RESULTADO;
        assert!(!comando_visivel(PERGUNTAR_RESULTADO, false), "sem IA ou sem grade: fora da paleta");
        assert!(comando_visivel(PERGUNTAR_RESULTADO, true));
        // os outros comandos não dependem disso
        assert!(comando_visivel("Copiar resultados como JSON", false));
    }

    use super::*;

    #[test]
    fn insere_identificadores_reservados_escapados_e_qualificados() {
        let t =
            CatalogObject { kind: CatalogKind::Column, db: "outro".into(), table: "order".into(), name: "a`b".into() };
        assert_eq!(insertion(&t, true), "`outro`.`order`.`a``b`");
        assert_eq!(insertion(&t, false), "`order`.`a``b`");
        assert_eq!(object_sql(&t, Pick::Data).as_deref(), Some("SELECT `a``b` FROM `order` LIMIT 200;"));
        assert_eq!(object_sql(&t, Pick::Structure).as_deref(), Some("DESCRIBE `order`;"));
    }
}
