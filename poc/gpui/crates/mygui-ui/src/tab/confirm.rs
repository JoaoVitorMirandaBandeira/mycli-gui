//! Confirmação antes de executar comando perigoso (`DROP`, `TRUNCATE`, `UPDATE`/`DELETE` sem
//! `WHERE`; `tests/spec/danger.json`). O Enter não confirma: só o clique, para um Enter
//! apertado de reflexo não apagar dados.
use gpui_kit::component::WindowExt as _;
use gpui_kit::{Context, FontWeight, ParentElement, StatefulInteractiveElement as _, Styled, Window, div, px};

use super::Tab;
use crate::theme::Palette;
use crate::widgets::button;

/// Quanto do comando aparece no modal.
const PREVIEW_CHARS: usize = 400;

/// O comando para mostrar: sem espaço nas pontas e cortado, para o modal não crescer sem fim.
pub(super) fn preview(statement: &str) -> String {
    let text = statement.trim();
    match text.char_indices().nth(PREVIEW_CHARS) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_string(),
    }
}

impl Tab {
    /// Abre o modal com o motivo e o comando; `then` roda só se a pessoa clicar em "Executar".
    pub(super) fn confirm_danger(
        &mut self,
        reason: &'static str,
        statement: &str,
        then: impl Fn(&mut Tab, &mut Window, &mut Context<Tab>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = cx.entity().downgrade();
        let then = std::rc::Rc::new(then);
        let shown = preview(statement);
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (tab, then) = (tab.clone(), then.clone());
            dialog
                .title("Executar comando perigoso?")
                .w(px(520.))
                // Enter não faz nada aqui (devolver `false` mantém o modal aberto)
                .on_ok(|_, _, _| false)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(div().text_color(p.warn).font_weight(FontWeight::SEMIBOLD).child(reason))
                        .child(
                            div()
                                .max_h(px(180.))
                                .overflow_hidden()
                                .px(px(10.))
                                .py(px(8.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(p.line)
                                .bg(p.bg2)
                                .font_family(Palette::mono(cx))
                                .text_size(px(12.5))
                                .child(shown.clone()),
                        ),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            button("danger-cancel", &p)
                                .child("Cancelar")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            button("danger-run", &p)
                                .bg(p.err)
                                .border_color(p.err)
                                .text_color(p.bg)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Executar mesmo assim")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    _ = tab.update(cx, |t, cx| then(t, window, cx));
                                }),
                        ),
                )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_corta_comando_longo() {
        assert_eq!(preview("  DROP TABLE t \n"), "DROP TABLE t");
        let long = format!("DELETE FROM t -- {}", "x".repeat(1000));
        let out = preview(&long);
        assert!(out.ends_with('…'));
        assert_eq!(out.chars().count(), PREVIEW_CHARS + 1);
        // não parte no meio de um caractere de vários bytes
        assert!(preview(&"é".repeat(1000)).ends_with('…'));
    }
}
