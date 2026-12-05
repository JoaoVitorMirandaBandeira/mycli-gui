//! SQL no painel: texto colorido como o editor (palavras reservadas, textos, números, comentários),
//! com Copiar e "Abrir em nova aba".
use std::ops::Range;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, Div, ElementId, HighlightStyle, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledText, div, px,
};
use mygui_core::sql::{TokenKind, is_keyword, lex};

use super::{PlanEvent, PlanView};
use crate::theme::Palette;
use crate::widgets::button;

/// Onde cada trecho colorido começa e termina (em bytes), e a cor dele.
fn highlights(sql: &str, p: &Palette) -> Vec<(Range<usize>, HighlightStyle)> {
    lex(sql)
        .iter()
        .filter_map(|t| {
            let color = match t.kind {
                TokenKind::Comment => p.nul,
                TokenKind::Str => p.ok,
                TokenKind::Num => p.warn,
                TokenKind::Word if is_keyword(t.text) => p.acc,
                _ => return None,
            };
            Some((t.pos..t.pos + t.text.len(), HighlightStyle { color: Some(color), ..Default::default() }))
        })
        .collect()
}

/// Faixa colorida na borda esquerda de um cartão (`border-left: 4px` da v1). O cartão precisa ser
/// `relative` e `overflow_hidden`.
pub(super) fn accent_bar(color: gpui_kit::Hsla) -> Div {
    div().absolute().left_0().top_0().bottom_0().w(px(4.)).bg(color)
}

/// O SQL numa caixa de código (só leitura).
pub(super) fn sql_text(sql: &str, p: &Palette, cx: &App) -> Div {
    div()
        .p(px(8.))
        .rounded(px(6.))
        .border_1()
        .border_color(p.line)
        .bg(p.bg)
        .font_family(Palette::mono(cx))
        .text_size(px(12.))
        .text_color(p.fg)
        .child(StyledText::new(sql.to_string()).with_highlights(highlights(sql, p)))
}

/// Caixa de SQL com "Copiar" e, se `open_tab`, "Abrir em nova aba" (sem plano: só o texto).
pub(super) fn sql_box(
    key: impl Into<SharedString>,
    sql: &str,
    open_tab: bool,
    p: &Palette,
    cx: &mut Context<PlanView>,
) -> Div {
    let key: SharedString = key.into();
    let (copy_sql, open_sql) = (sql.to_string(), sql.to_string());
    let small = |id: ElementId| button(id, p).px(px(8.)).py(px(3.)).text_size(px(12.));
    div().flex().flex_col().gap(px(6.)).child(sql_text(sql, p, cx)).child(
        div()
            .flex()
            .gap(px(6.))
            .child(
                small(ElementId::from(SharedString::from(format!("{key}-copy"))))
                    .child("Copiar")
                    .on_click(cx.listener(move |v, _, _, cx| v.copy_text(copy_sql.clone(), cx))),
            )
            .when(open_tab, |d| {
                d.child(
                    small(ElementId::from(SharedString::from(format!("{key}-open"))))
                        .child("Abrir em nova aba")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(PlanEvent::OpenTab { sql: format!("{open_sql}\n"), report: None });
                        })),
                )
            }),
    )
}
