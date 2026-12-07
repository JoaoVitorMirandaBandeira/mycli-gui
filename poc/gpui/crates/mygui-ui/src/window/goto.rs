//! "Ir para" (Ctrl+P): busca difusa nas tabelas e views do banco da aba ativa (o schema que a
//! lateral já carregou; nada vai ao servidor). Enter abre os dados, Shift+Enter a estrutura e
//! Alt+Enter insere o nome no editor. ↑/↓ escolhem; clicar também abre os dados.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription, WeakEntity, Window,
    actions, div, px,
};
use mygui_core::fuzzy;

use super::MainWindow;
use crate::theme::Palette;

actions!(goto, [GoToPrev, GoToNext, GoToOpen, GoToStructure, GoToInsert]);

/// Quantos resultados aparecem.
const SHOWN: usize = 50;

/// Dentro do campo de busca da paleta: as teclas de lista vencem as do campo ("up", "enter").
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

struct GoToView {
    win: WeakEntity<MainWindow>,
    /// (nome, é view)
    items: Vec<(SharedString, bool)>,
    query: Entity<InputState>,
    /// Resultado da busca atual (índices em `items`) e a linha escolhida nele.
    found: Vec<usize>,
    selected: usize,
    _sub: Subscription,
}

impl GoToView {
    fn new(
        win: WeakEntity<MainWindow>,
        items: Vec<(SharedString, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("ir para tabela ou view…"));
        let _sub = cx.subscribe(&query, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.refresh(cx);
            }
        });
        let mut this = GoToView { win, items, query, found: vec![], selected: 0, _sub };
        this.refresh(cx);
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let names: Vec<&str> = self.items.iter().map(|(n, _)| n.as_ref()).collect();
        self.found = fuzzy::rank(&names, &self.query.read(cx).value(), SHOWN);
        self.selected = 0;
        cx.notify();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.found.len();
        if n > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(n as isize) as usize;
            cx.notify();
        }
    }

    fn pick(&self, row: usize, how: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&k) = self.found.get(row) else { return };
        let name = self.items[k].0.to_string();
        window.close_dialog(cx);
        _ = self.win.update(cx, |w, cx| match how {
            Pick::Data => w.open_table(&name, window, cx),
            Pick::Structure => w.open_structure(&name, window, cx),
            Pick::Insert => w.insert_name(&name, window, cx),
        });
    }
}

impl Render for GoToView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let mono = Palette::mono(cx);
        let rows: Vec<_> = self
            .found
            .iter()
            .enumerate()
            .map(|(row, &k)| {
                let (name, view) = &self.items[k];
                let hover = p.bg3;
                let bg = if row == self.selected { p.bg3 } else { p.bg };
                div()
                    .id(("goto", row))
                    .flex()
                    .justify_between()
                    .gap_3()
                    .px(px(12.))
                    .py(px(4.))
                    .bg(bg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(row, Pick::Data, window, cx)))
                    .child(div().font_family(mono.clone()).text_size(px(13.)).child(name.clone()))
                    .child(div().text_size(px(12.)).text_color(p.mut_).child(if *view { "view" } else { "tabela" }))
            })
            .collect();
        let empty = rows.is_empty();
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
            .child(Input::new(&self.query))
            .child(
                div()
                    .id("goto-list")
                    .max_h(px(420.))
                    .overflow_y_scroll()
                    .children(rows)
                    .children(empty.then(|| div().p(px(16.)).text_color(p.mut_).child("Nada por aqui."))),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(p.mut_)
                    .child("Enter abre os dados · Shift+Enter a estrutura · Alt+Enter insere o nome no editor"),
            )
    }
}

impl MainWindow {
    /// Ctrl+P: "Ir para" nas tabelas e views do banco da aba ativa.
    pub fn open_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let win = cx.entity().downgrade();
        let schema = self.active_connection(cx).read(cx).schema.clone();
        let items = schema.tables.iter().map(|t| (SharedString::from(t.name.clone()), t.view)).collect();
        let view = cx.new(|cx| GoToView::new(win, items, window, cx));
        let input = view.read(cx).query.read(cx).focus_handle(cx);
        window.open_dialog(cx, move |dialog, _, _| dialog.title("Ir para").w(px(560.)).child(view.clone()));
        window.focus(&input, cx);
    }

    /// Alt+Enter no "Ir para": o nome entra no editor da aba ativa, na posição do cursor.
    fn insert_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.active_tab().read(cx).editor.clone();
        editor.update(cx, |e, cx| e.insert(ident(name), window, cx));
        window.focus(&editor.focus_handle(cx), cx);
    }
}

/// Nome pronto para o SQL: sem crases quando é um identificador simples, com elas no resto.
fn ident(name: &str) -> String {
    let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        && name.chars().next().is_some_and(|c| !c.is_ascii_digit());
    if plain { name.to_string() } else { format!("`{}`", name.replace('`', "``")) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn crases_so_quando_precisa() {
        assert_eq!(super::ident("pedidos_2024"), "pedidos_2024");
        assert_eq!(super::ident("itens-pedido"), "`itens-pedido`");
        assert_eq!(super::ident("1tab"), "`1tab`");
        assert_eq!(super::ident("a`b"), "`a``b`");
    }
}
