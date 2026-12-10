//! Barra de abas da v1: título (começo do SQL) com a conexão embaixo; a ativa tem o fundo do
//! editor e um traço azul em cima. ＋ abre uma aba nova.
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, Hsla, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, div, px,
};

use super::MainWindow;
use crate::tab::Tab;
use crate::theme::Palette;

pub(super) fn render(tabs: &[Entity<Tab>], active: usize, p: &Palette, cx: &mut Context<MainWindow>) -> AnyElement {
    let (bg3, err) = (p.bg3, p.err);
    let items = tabs.iter().enumerate().map(|(i, tab)| {
        let on = i == active;
        let title = tab.read(cx).title.clone();
        let tab = tab.read(cx);
        let subtitle = tab.subtitle(cx);
        let color = crate::tab::protection::environment_color(tab.connection().read(cx).environment, p);
        let running = tab.is_running();
        let pending = tab.has_pending_edits(cx) || tab.has_managed_work();
        div()
            .id(("tab", i))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px(px(10.))
            .py(px(5.))
            .rounded_tl(px(6.))
            .rounded_tr(px(6.))
            .max_w(px(240.))
            .cursor_pointer()
            .text_color(if on { p.fg } else { p.mut_ })
            .when(on, |d| d.bg(p.bg).border_t_2().border_color(color.unwrap_or(p.acc)))
            .when(!on, |d| d.hover(move |s| s.bg(bg3)))
            .on_click(cx.listener(move |this, _, window, cx| this.activate(i, window, cx)))
            .children(running.then(|| indicator(("running", i), p.acc, "Executando…")))
            .children(pending.then(|| indicator(("pending", i), p.warn, "Alterações pendentes nesta aba")))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(px(1.))
                    .line_height(px(17.))
                    .child(div().truncate().child(title))
                    .child(
                        div()
                            .text_size(px(10.))
                            .line_height(px(12.))
                            .text_color(color.unwrap_or(p.mut_))
                            .truncate()
                            .child(subtitle.clone()),
                    ),
            )
            .child(
                div()
                    .id(("close", i))
                    .opacity(0.5)
                    .hover(move |s| s.opacity(1.).text_color(err))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(i, window, cx);
                    }))
                    .child("×"),
            )
    });
    // Muitas abas: a faixa rola na horizontal; o ＋ fica sempre à vista.
    div()
        .flex()
        .items_end()
        .px_2()
        .pt(px(6.))
        .bg(p.bg2)
        .flex_none()
        .min_w_0()
        .child(
            div().id("tab-strip").flex().items_end().gap(px(2.)).flex_1().min_w_0().overflow_x_scroll().children(items),
        )
        .child(
            div()
                .id("new-tab")
                .flex_none()
                .px(px(10.))
                .py(px(5.))
                .mb(px(4.))
                .rounded(px(6.))
                .text_color(p.mut_)
                .cursor_pointer()
                .hover(move |s| s.bg(bg3))
                .on_click(cx.listener(|this, _, window, cx| _ = this.new_tab("", window, cx)))
                .child("＋"),
        )
        .into_any_element()
}

/// Bolinha colorida antes do título: azul = consulta rodando, âmbar = edição pendente na grade.
fn indicator(id: (&'static str, usize), color: Hsla, hint: &'static str) -> impl IntoElement {
    div()
        .id(id)
        .size(px(8.))
        .flex_none()
        .rounded_full()
        .bg(color)
        .tooltip(move |window, cx| Tooltip::new(hint).build(window, cx))
}
