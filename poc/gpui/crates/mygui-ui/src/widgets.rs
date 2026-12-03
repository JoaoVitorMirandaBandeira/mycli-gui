//! Peças visuais da v1 reaproveitadas pelas telas: botão, botão principal, caixa de seleção,
//! tecla (`kbd`) e grupo segmentado. Medidas e cores do CSS do `index.html`.
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Div, ElementId, FontWeight, InteractiveElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, px,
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
        .child(div().truncate().child(text.into()))
        .child(div().text_size(px(10.)).text_color(p.mut_).child("▾"))
}

/// Grupo segmentado (`.pv-seg`): o item ativo fica azul.
pub fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    items: &[(T, &'static str)],
    active: T,
    p: &Palette,
    on_pick: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    div().flex().flex_none().border_1().border_color(p.line).rounded(px(7.)).overflow_hidden().children(
        items.iter().enumerate().map(|(i, &(value, label))| {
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
