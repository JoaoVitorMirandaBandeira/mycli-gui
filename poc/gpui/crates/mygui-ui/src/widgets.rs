//! Peças visuais da v1 reaproveitadas pelas telas: botão, botão principal, caixa de seleção,
//! tecla (`kbd`) e grupo segmentado. Medidas e cores do CSS do `index.html`.
use gpui_kit::component::Selectable;
use gpui_kit::component::menu::DropdownMenu;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Div, ElementId, FontWeight, InteractiveElement, Interactivity, IntoElement, MouseButton, ParentElement,
    RenderOnce, SharedString, Stateful, StatefulInteractiveElement, StyleRefinement, Styled, Window, div, px,
};

use crate::theme::Palette;

/// `button`: fundo bg3, borda `line`, raio 6, 5×9; a borda fica azul no hover.
pub fn button(id: impl Into<ElementId>, p: &Palette) -> Stateful<Div> {
    let acc = p.acc;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap_1()
        .px(px(9.))
        .py(px(5.))
        .rounded(px(6.))
        .border_1()
        .border_color(p.line)
        .bg(p.bg3)
        .text_color(p.fg)
        .cursor_pointer()
        .hover(move |s| s.border_color(acc))
        .on_mouse_down(MouseButton::Left, keep_press)
}

/// O cabeçalho é a barra de título: um clique num controle não pode virar "arrastar a janela".
fn keep_press(_: &gpui_kit::MouseDownEvent, window: &mut Window, _: &mut App) {
    window.prevent_default();
}

/// Qualquer peça clicável que abre um menu (`.dropdown_menu(...)`), como o `<select>` da v1.
#[derive(IntoElement)]
pub struct MenuTrigger {
    base: Stateful<Div>,
    open: bool,
}

impl MenuTrigger {
    pub fn new(base: Stateful<Div>) -> Self {
        MenuTrigger { base, open: false }
    }
}

impl Styled for MenuTrigger {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for MenuTrigger {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl Selectable for MenuTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl DropdownMenu for MenuTrigger {}

impl RenderOnce for MenuTrigger {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.base
    }
}

/// `button.pri`: fundo azul, texto `accfg`, negrito.
pub fn primary(id: impl Into<ElementId>, p: &Palette) -> Stateful<Div> {
    button(id, p).bg(p.acc).border_color(p.acc).text_color(p.accfg).font_weight(FontWeight::SEMIBOLD)
}

/// `kbd`: mono 11, fundo bg3, borda, raio 4. Dentro do botão principal fica transparente.
pub fn kbd(text: impl Into<SharedString>, on_primary: bool, p: &Palette, cx: &App) -> Div {
    div()
        .font_family(Palette::mono(cx))
        .text_size(px(11.))
        .px(px(4.))
        .rounded(px(4.))
        .border_1()
        .when(on_primary, |d| d.border_color(p.accfg).opacity(0.8))
        .when(!on_primary, |d| d.bg(p.bg3).border_color(p.line))
        .child(text.into())
}

/// Caixa com cara de `<select>`: fundo bg, borda, seta ▾ à direita.
pub fn select_box(id: impl Into<ElementId>, text: impl Into<SharedString>, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .px(px(9.))
        .py(px(5.))
        .rounded(px(6.))
        .border_1()
        .border_color(p.line)
        .bg(p.bg)
        .text_color(p.fg)
        .cursor_pointer()
        .hover({
            let acc = p.acc;
            move |s| s.border_color(acc)
        })
        .on_mouse_down(MouseButton::Left, keep_press)
        .child(div().flex_1().min_w_0().truncate().child(text.into()))
        .child(div().text_size(px(10.)).text_color(p.mut_).child("▾"))
}

/// Grupo segmentado (`.pv-seg`): o item ativo fica azul.
pub fn segmented<T: Copy + PartialEq + 'static, L: Clone + Into<SharedString>>(
    id: &'static str,
    items: &[(T, L)],
    active: T,
    p: &Palette,
    on_pick: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    div().flex().flex_none().border_1().border_color(p.line).rounded(px(7.)).overflow_hidden().children(
        items.iter().enumerate().map(|(i, (value, label))| {
            let (value, label): (T, SharedString) = (*value, label.clone().into());
            let on = value == active;
            let pick = on_pick.clone();
            div()
                .id((id, i))
                .px(px(10.))
                .py(px(3.))
                .cursor_pointer()
                .when(i > 0, |d| d.border_l_1().border_color(p.line))
                .when(on, |d| d.bg(p.acc).text_color(p.accfg))
                .when(!on, |d| d.bg(p.bg).text_color(p.fg))
                .on_click(move |_, window, cx| pick(value, window, cx))
                .child(label)
        }),
    )
}
