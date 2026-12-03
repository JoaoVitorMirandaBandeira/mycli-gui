//! Cabeçalho no visual da v1: ☰, logo, conexão, banco, estado, versão, limite e Executar.
use gpui_kit::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    px,
};

use super::MainWindow;
use crate::connection::Status;
use crate::tab::{LIMIT, RunStatement};
use crate::theme::Palette;
use crate::widgets::{button, kbd, primary, select_box};

pub(super) fn render(this: &MainWindow, p: &Palette, cx: &mut Context<MainWindow>) -> AnyElement {
    let connection = this.connection.read(cx);
    let info = &connection.info;
    let (dot, status, color): (_, SharedString, _) = match &connection.status {
        Status::Connecting => (p.mut_, "conectando…".into(), p.mut_),
        Status::Connected { .. } => (p.ok, "conectado".into(), p.mut_),
        Status::Failed(e) => (p.err, e.clone(), p.err),
    };
    let server = match &connection.status {
        Status::Connected { version } => format!("MySQL {version}"),
        _ => String::new(),
    };
    let mono = Palette::mono(cx);
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .bg(p.bg2)
        .border_b_1()
        .border_color(p.line)
        .child(button("toggle-side", p).on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))).child("☰"))
        .child(div().text_size(px(15.)).font_weight(FontWeight::BOLD).mr_1().child("my"))
        .child(select_box("conn", format!("{}@{}:{}", info.user, info.host, info.port), p))
        .child(
            div()
                .w(px(200.))
                .px(px(9.))
                .py(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(p.line)
                .bg(p.bg)
                .truncate()
                .child(SharedString::from(info.db.clone().unwrap_or_default())),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .text_size(px(12.5))
                .text_color(color)
                .child(div().size(px(8.)).rounded_full().bg(dot).flex_none())
                .child(div().truncate().child(status)),
        )
        .child(div().flex_1())
        .child(
            div()
                .font_family(mono.clone())
                .text_size(px(12.5))
                .text_color(p.mut_)
                .child(format!("v{} · {server}", env!("CARGO_PKG_VERSION"))),
        )
        .child(div().font_family(mono.clone()).text_size(px(12.5)).text_color(p.mut_).child("linhas máx."))
        .child(select_box("limit", LIMIT.to_string(), p).font_family(mono).text_size(px(12.5)))
        .child(
            primary("run", p)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(RunStatement), cx))
                .child("▶ Executar")
                .child(kbd("Ctrl+↵", true, p, cx)),
        )
        .into_any_element()
}
