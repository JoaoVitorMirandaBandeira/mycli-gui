//! A faixa de diagnósticos sob a barra: um cartão por problema, do mais grave ao menos grave,
//! mais os cartões verdes das reescritas que ganham. Recolhida mostra só o título; aberta, os
//! detalhes. Clicar leva ao nó (ou à aba Sugestões).
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use mygui_core::plan::{self, Severity};
use mygui_db::state_file;

use super::sqlcode::accent_bar;
use super::suggest::{self, Real};
use super::{Mode, PlanView};
use crate::theme::Palette;
use crate::widgets::button;

/// A faixa lembra se estava aberta; entre sessões fica em `prefs.pvInsOpen` do `state.json`
/// (a v1 guarda a mesma chave no `localStorage`).
static OPEN: AtomicBool = AtomicBool::new(false);

/// Chave da preferência no `state.json`.
pub const PREF_KEY: &str = "pvInsOpen";

/// Estado inicial, lido do `state.json` ao abrir a janela.
pub fn set_open(open: bool) {
    OPEN.store(open, Ordering::Relaxed);
}

pub(super) fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

pub(super) fn tone(sev: Severity) -> &'static str {
    match sev {
        Severity::High => "red",
        Severity::Medium => "orange",
        Severity::Low => "yellow",
        Severity::Info => "blue",
    }
}

fn icon(sev: Severity) -> &'static str {
    match sev {
        Severity::High => "!",
        Severity::Medium => "▲",
        _ => "i",
    }
}

impl PlanView {
    fn toggle_ribbon(&mut self, cx: &mut Context<Self>) {
        let open = !is_open();
        set_open(open);
        if let Some(path) = state_file::path()
            && let Err(e) = state_file::set_pref_flag(&path, PREF_KEY, open)
        {
            eprintln!("não foi possível gravar a preferência da faixa: {e}");
        }
        cx.notify();
    }

    /// Cartão da faixa: ícone, título e (aberta) o texto e o convite a ver mais.
    fn ribbon_card(color: Hsla, icon: &str, title: String, body: String, go: Option<&'static str>, p: &Palette) -> Div {
        let open = is_open();
        let card = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(if open { 9. } else { 7. }))
            .pl(px(14.))
            .pr(px(10.))
            .py(px(if open { 7. } else { 4. }))
            .relative()
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(p.line)
            .bg(p.bg)
            .text_size(px(12.5))
            .child(accent_bar(color));
        let mut text = div()
            .min_w_0()
            .child(div().font_weight(FontWeight::BOLD).when(!open, |d| d.truncate().whitespace_nowrap()).child(title));
        if open {
            text = text.child(div().mt(px(2.)).text_color(p.mut_).child(body));
            if let Some(go) = go {
                text = text.child(div().mt(px(2.)).text_color(p.acc).child(go));
            }
        }
        let card = if open { card.w(px(300.)).items_start() } else { card.max_w(px(340.)) };
        card.child(div().flex_none().w(px(16.)).text_color(color).font_weight(FontWeight::BOLD).child(icon.to_string()))
            .child(text)
    }

    /// A faixa inteira, ou `None` se não há o que mostrar.
    pub(super) fn ribbon(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let wins: Vec<(usize, &suggest::Alt)> = suggest::highlighted(&self.alts).collect();
        if self.insights.is_empty() && wins.is_empty() {
            return None;
        }
        let open = is_open();
        let green = Palette::access("green", cx);
        let mut cards: Vec<AnyElement> = Vec::new();
        for (k, alt) in wins {
            let body = match &alt.real {
                Some(Real::Done { before, after }) => format!(
                    "Tempo real {} → {} ({}), medido com EXPLAIN ANALYZE.",
                    plan::fmt_ms(*before),
                    plan::fmt_ms(*after),
                    plan::delta_pct(*before, *after)
                ),
                _ => format!(
                    "Custo estimado {} → {} ({}), conferido com EXPLAIN.",
                    plan::fmt_n(Some(alt.before)),
                    plan::fmt_n(Some(alt.after)),
                    plan::delta_pct(alt.before, alt.after)
                ),
            };
            cards.push(
                Self::ribbon_card(green, "✓", alt.rw.title.clone(), body, Some("Ver consulta reescrita →"), p)
                    .id(("pv-win", k))
                    .cursor_pointer()
                    .on_click(cx.listener(|v, _, _, cx| v.set_mode(Mode::Suggestions, cx)))
                    .into_any_element(),
            );
        }
        for (k, ins) in self.insights.iter().enumerate() {
            let color = Palette::access(tone(ins.sev), cx);
            let node = ins.node;
            cards.push(
                Self::ribbon_card(
                    color,
                    icon(ins.sev),
                    ins.title.clone(),
                    ins.text.clone(),
                    ins.fix.as_ref().map(|_| "Ver sugestão →"),
                    p,
                )
                .id(("pv-ins", k))
                .cursor_pointer()
                .on_click(cx.listener(move |v, _, _, cx| v.goto_node(node, cx)))
                .into_any_element(),
            );
        }
        Some(
            div()
                .flex()
                .flex_none()
                .gap(px(8.))
                .px(px(12.))
                .py(px(if open { 8. } else { 6. }))
                .items_start()
                .border_b_1()
                .border_color(p.line)
                .child(
                    button("pv-ins-toggle", p)
                        .px(px(9.))
                        .py(px(3.))
                        .text_size(px(12.))
                        .child(if open { "▴ recolher" } else { "▾ detalhes" })
                        .on_click(cx.listener(|v, _, _, cx| v.toggle_ribbon(cx))),
                )
                .child(div().id("pv-ins").flex().flex_1().min_w_0().gap(px(8.)).overflow_x_scroll().children(cards))
                .into_any_element(),
        )
    }
}
