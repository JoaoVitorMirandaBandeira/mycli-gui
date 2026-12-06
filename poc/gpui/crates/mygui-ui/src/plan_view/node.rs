//! O cartão de cada nó, com as medidas do SVG da v1 (`nodeSvg`): tabela com faixa da cor do
//! acesso e barra de % do custo, operação em pílula, bloco escuro com o custo.
use std::collections::HashMap;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{App, Div, FontWeight, Hsla, InteractiveElement, ParentElement, SharedString, Styled, div, px, white};
use mygui_core::plan::{self, Kind, Node};

use super::transform::Transform;
use crate::theme::Palette;

/// Colorir pelo tipo de acesso ou pela parte no custo (`cor:` da v1).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Access,
    Heat,
}

/// Nome real da tabela (o plano traz o alias) e o alias, se for diferente.
pub(super) fn names(n: &Node, aliases: &HashMap<String, String>) -> (String, Option<String>) {
    let title = n.title.clone().unwrap_or_default();
    match aliases.get(&title.to_lowercase()) {
        Some(real) if !real.eq_ignore_ascii_case(&title) => (real.clone(), Some(title)),
        _ => (title, None),
    }
}

pub(super) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() > n { format!("{}…", s.chars().take(n - 1).collect::<String>()) } else { s.to_string() }
}

/// Texto posicionado pela linha de base, como `<text y=…>` no SVG.
fn text_at(t: Transform, x: f64, baseline: f64, size: f32) -> Div {
    let top = baseline as f32 - size * 0.92;
    div()
        .absolute()
        .left(px(x as f32 * t.zoom))
        .top(px(top * t.zoom))
        .text_size(px(size * t.zoom))
        .line_height(px(size * 1.2 * t.zoom))
        .whitespace_nowrap()
}

pub(super) struct Card<'a> {
    pub node: &'a Node,
    pub selected: bool,
    pub mode: ColorMode,
    pub aliases: &'a HashMap<String, String>,
}

impl Card<'_> {
    pub fn render(self, t: Transform, p: &Palette, cx: &App) -> Div {
        let n = self.node;
        let (w, h) = (n.w, n.h);
        let origin = t.at((n.x - w / 2.0) as f32, n.y as f32);
        let heat = self.mode == ColorMode::Heat;
        let ring = if self.selected { p.acc } else { p.line };
        let base = div().absolute().left(origin.x).top(origin.y).w(t.len(w)).h(t.len(h)).cursor_pointer();
        let center = |d: Div| d.left_0().w(t.len(w)).flex().justify_center();
        match n.kind {
            Kind::Table => {
                let color = Palette::access(if heat { plan::heat(n.pct) } else { n.access_color() }, cx);
                let (name, alias) = names(n, self.aliases);
                let parts = n
                    .raw
                    .get("used_key_parts")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "));
                let key = match (&n.key, parts) {
                    (Some(k), Some(parts)) if !parts.is_empty() => clip(&format!("índice {k} ({parts})"), 30),
                    (Some(k), _) => clip(&format!("índice {k}"), 30),
                    (None, _) => "sem índice".into(),
                };
                let mult = if n.mult > 1.0 { format!(" ×{}", plan::fmt_n(Some(n.mult))) } else { String::new() };
                let pct_w = (w * n.pct).max(2.0).min(w);
                base.rounded(t.len(8.0))
                    .bg(p.pv_node)
                    .border(px(if self.selected { 2.5 } else { 1.0 }))
                    .border_color(ring)
                    .hover(|s| s.border_color(p.acc))
                    .shadow_sm()
                    .overflow_hidden()
                    .child(div().absolute().left_0().top_0().w(t.len(w)).h(t.len(22.0)).bg(color))
                    .child(
                        text_at(t, 10.0, 15.0, 11.0)
                            .font_weight(FontWeight::BOLD)
                            .text_color(white())
                            .child(access_name(n.access.as_deref())),
                    )
                    .when(n.flags.iter().any(|f| f == "índice de cobertura"), |d| {
                        d.child(
                            text_at(t, 0.0, 15.0, 11.0)
                                .w(t.len(w - 10.0))
                                .flex()
                                .justify_end()
                                .font_weight(FontWeight::BOLD)
                                .text_color(white())
                                .child("◆ cobertura"),
                        )
                    })
                    .child(
                        text_at(t, 10.0, 41.0, 13.5)
                            .flex()
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.fg)
                            .child(clip(&name, 22))
                            .when_some(alias, |d, a| d.child(muted(format!(" {a}"), p)))
                            .when(n.derived, |d| d.child(muted(" derivada".into(), p))),
                    )
                    .child(text_at(t, 10.0, 58.0, 11.0).font_family(Palette::mono(cx)).text_color(p.mut_).child(key))
                    .child(
                        text_at(t, 10.0, 77.0, 11.5)
                            .flex()
                            .text_color(p.fg)
                            .child(format!("{} lidas", plan::fmt_n(n.est.scan)))
                            .child(muted(
                                format!(" · custo {}{mult} · {}", plan::fmt_n(n.est.cost), plan::pct_s(Some(n.pct))),
                                p,
                            )),
                    )
                    .child(div().absolute().left_0().bottom_0().w(t.len(w)).h(t.len(5.0)).bg(p.bg3))
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .bottom_0()
                            .w(t.len(pct_w))
                            .h(t.len(5.0))
                            .bg(Palette::access(plan::heat(n.pct), cx)),
                    )
            }
            Kind::Op => {
                // amarelo, laranja ou vermelho pelo peso: tabela temporária e filesort
                let temp = n.flags.iter().any(|f| f == "tabela temporária");
                let sort = n.flags.iter().any(|f| f == "filesort");
                let level = usize::from(temp)
                    + if sort { if n.title.as_deref() == Some("GROUP BY") { 1 } else { 2 } } else { 0 };
                let stroke: Hsla =
                    if heat { p.line } else { Palette::access(["yellow", "orange", "red"][level.min(2)], cx) };
                let has_flags = !n.flags.is_empty();
                base.rounded(t.len(h / 2.0))
                    .bg(p.pv_node)
                    .border(px(2.0))
                    .border_color(if self.selected { p.acc } else { stroke })
                    .shadow_sm()
                    .child(
                        center(text_at(t, 0.0, if has_flags { 20.0 } else { 29.0 }, 12.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.fg)
                            .child(clip(n.title.as_deref().unwrap_or_default(), 20)),
                    )
                    .when(has_flags, |d| {
                        d.child(center(text_at(t, 0.0, 36.0, 11.0)).text_color(p.warn).child(n.flags.join(" · ")))
                    })
            }
            Kind::Block => base
                .rounded(t.len(10.0))
                .bg(p.fg)
                .when(self.selected, |d| d.border(px(2.5)).border_color(p.acc))
                .child(
                    center(text_at(t, 0.0, 20.0, 12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.bg)
                        .child(n.title.clone().unwrap_or_default()),
                )
                .when_some(n.est.cost, |d, c| {
                    d.child(
                        center(text_at(t, 0.0, 35.0, 11.0))
                            .text_color(p.bg)
                            .opacity(0.75)
                            .child(format!("custo {}", plan::fmt_n(Some(c)))),
                    )
                }),
            Kind::Msg => base.rounded(t.len(8.0)).bg(p.pv_node).border_1().border_color(ring).child(
                center(text_at(t, 0.0, 24.0, 12.0))
                    .text_color(p.fg)
                    .child(clip(n.title.as_deref().unwrap_or_default(), 28)),
            ),
            Kind::Nl => div(), // losangos: desenhados na cena
        }
    }
}

/// Trecho em cinza na mesma linha (`tspan.pv-al`). O espaço do começo vira espaço sem quebra,
/// porque o layout em flex descarta espaços nas pontas.
fn muted(text: String, p: &Palette) -> Div {
    let text = text.strip_prefix(' ').map_or(text.clone(), |t| format!("\u{a0}{t}"));
    div().font_weight(FontWeight::NORMAL).text_color(p.mut_).child(SharedString::from(text))
}

/// Nome do tipo de acesso como o Workbench mostra.
pub(super) fn access_name(access: Option<&str>) -> &'static str {
    match access {
        Some("system") => "Single Row (system constant)",
        Some("const") => "Single Row (constant)",
        Some("eq_ref") => "Unique Key Lookup",
        Some("ref") => "Non-Unique Key Lookup",
        Some("ref_or_null") => "Key Lookup + Fetch NULL Values",
        Some("fulltext") => "Fulltext Index Search",
        Some("index_merge") => "Index Merge",
        Some("unique_subquery") => "Unique Key Lookup into table of subquery",
        Some("index_subquery") => "Non-Unique Key Lookup into table of subquery",
        Some("range") => "Index Range Scan",
        Some("index") => "Full Index Scan",
        Some("ALL") => "Full Table Scan",
        _ => "?",
    }
}
