//! As visões Árvore (um nó por linha, com o recuo da hierarquia) e Tabela (o EXPLAIN tradicional,
//! o mesmo do terminal).
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use mygui_core::plan::{self, Kind};

use super::PlanView;
use super::node::names;
use crate::theme::Palette;

/// Largura de cada coluna da árvore: (título, largura; 0 = ocupa o resto, alinhar à direita).
const TREE: [(&str, f32, bool); 7] = [
    ("Nó", 0.0, false),
    ("Acesso", 210.0, false),
    ("Índice", 170.0, false),
    ("Lidas", 80.0, true),
    ("Seguem", 80.0, true),
    ("filtered", 70.0, true),
    ("Custo", 150.0, false),
];

/// Largura mínima da coluna "Nó" da árvore e da última coluna do EXPLAIN tradicional.
const TREE_NAME_MIN: f32 = 260.0;
const LAST_MIN: f32 = 200.0;

/// A tabela com rolagem nos dois sentidos: a largura mínima evita espremer as colunas.
fn scrollable(id: &'static str, min_width: f32, body: Div, p: &Palette) -> AnyElement {
    div()
        .id((id, 0usize))
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_x_scroll()
        .bg(p.bg)
        .text_size(px(12.5))
        .child(div().id((id, 1usize)).min_w(px(min_width)).h_full().overflow_y_scroll().child(body))
        .into_any_element()
}

fn cell(width: f32, right: bool, p: &Palette) -> Div {
    let d = div().px(px(8.)).py(px(5.)).min_w_0().truncate().text_color(p.fg);
    let d = if width > 0.0 { d.w(px(width)).flex_none() } else { d.flex_1() };
    if right { d.flex().justify_end() } else { d }
}

fn header(cols: &[(String, f32, bool)], p: &Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .border_b_1()
        .border_color(p.line)
        .bg(p.bg3)
        .text_size(px(11.5))
        .font_weight(FontWeight::BOLD)
        .children(cols.iter().map(|(t, w, r)| cell(*w, *r, p).text_color(p.mut_).child(t.clone())))
}

/// Largura de uma coluna do EXPLAIN tradicional pelo nome (a última ocupa o resto).
fn tabular_width(name: &str) -> f32 {
    match name {
        "id" => 44.0,
        "select_type" => 120.0,
        "table" => 130.0,
        "partitions" => 90.0,
        "type" => 90.0,
        "possible_keys" => 170.0,
        "key" => 130.0,
        "key_len" => 80.0,
        "ref" => 130.0,
        "rows" | "filtered" => 80.0,
        _ => 130.0,
    }
}

impl PlanView {
    pub(super) fn tree_view(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let cols: Vec<(String, f32, bool)> = TREE.iter().map(|(t, w, r)| ((*t).to_string(), *w, *r)).collect();
        let mut rows = Vec::new();
        for (i, (n, depth)) in self.plan.nodes().into_iter().enumerate() {
            let table = n.kind == Kind::Table;
            let name = match n.kind {
                Kind::Nl => format!("junção ({} tabelas)", n.children.len()),
                Kind::Table => {
                    let (name, alias) = names(n, &self.aliases);
                    alias.map_or(name.clone(), |a| format!("{name} {a}"))
                }
                _ => n.title.clone().unwrap_or_default(),
            };
            let access = plan::access(n.access.as_deref().unwrap_or_default()).map_or(String::new(), |a| a.pt.into());
            let dot = Palette::access(n.access_color(), cx);
            let heat = Palette::access(plan::heat(n.pct), cx);
            let fmt = |v: Option<f64>| if table { plan::fmt_n(v) } else { String::new() };
            let est = &n.est;
            let cost = if table {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(plan::fmt_n(est.cost))
                    .child(
                        div()
                            .w(px(40.))
                            .h(px(5.))
                            .rounded(px(3.))
                            .bg(p.bg3)
                            .child(div().h_full().w(px(40. * n.pct as f32)).rounded(px(3.)).bg(heat)),
                    )
                    .child(div().text_color(p.mut_).child(plan::pct_s(Some(n.pct))))
                    .into_any_element()
            } else {
                est.cost.map(|c| plan::fmt_n(Some(c))).unwrap_or_default().into_any_element()
            };
            let selected = self.selected == Some(i);
            rows.push(
                div()
                    .id(("pv-tree-row", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .border_b_1()
                    .border_color(p.line)
                    .cursor_pointer()
                    .when(selected, |d| d.bg(p.sel))
                    .hover(|d| d.bg(p.bg3))
                    .on_click(cx.listener(move |v, _, _, cx| v.select(Some(i), cx)))
                    .child(
                        cell(0.0, false, p).flex().items_center().gap(px(6.)).pl(px(8. + depth as f32 * 18.)).child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .when(depth > 0, |d| d.child(div().text_color(p.mut_).child("└")))
                                .when(table, |d| d.child(div().size(px(9.)).rounded(px(2.)).bg(dot)))
                                .child(div().font_weight(FontWeight::BOLD).child(name))
                                .when(!n.flags.is_empty(), |d| {
                                    d.child(div().text_color(p.warn).text_size(px(11.5)).child(n.flags.join(", ")))
                                }),
                        ),
                    )
                    .child(cell(TREE[1].1, false, p).child(access))
                    .child(
                        cell(TREE[2].1, false, p)
                            .font_family(Palette::mono(cx))
                            .child(n.key.clone().unwrap_or_default()),
                    )
                    .child(cell(TREE[3].1, true, p).child(fmt(est.scan)))
                    .child(cell(TREE[4].1, true, p).child(fmt(est.rows)))
                    .child(cell(TREE[5].1, true, p).child(if table {
                        est.filtered.map(|f| format!("{}%", plan::nf(f))).unwrap_or_default()
                    } else {
                        String::new()
                    }))
                    .child(cell(TREE[6].1, false, p).child(cost)),
            );
        }
        scrollable(
            "pv-tree",
            TREE.iter().map(|c| c.1).sum::<f32>() + TREE_NAME_MIN,
            div().child(header(&cols, p)).children(rows),
            p,
        )
    }

    pub(super) fn tabular_view(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let t = &self.report.tabular;
        let last = t.columns.len().saturating_sub(1);
        let cols: Vec<(String, f32, bool)> = t
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| (c.clone(), if i == last { 0.0 } else { tabular_width(c) }, false))
            .collect();
        let table_col = t.columns.iter().position(|c| c == "table");
        let rows: Vec<AnyElement> = t
            .rows
            .iter()
            .enumerate()
            .map(|(r, row)| {
                let target = table_col.and_then(|c| row.get(c)).and_then(|v| v.as_deref()).map(str::to_string);
                div()
                    .id(("pv-tab-row", r))
                    .flex()
                    .flex_none()
                    .border_b_1()
                    .border_color(p.line)
                    .when(target.is_some(), |d| d.cursor_pointer().hover(|d| d.bg(p.bg3)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(name) = &target {
                            v.select_table(name, cx);
                        }
                    }))
                    .children(row.iter().enumerate().map(|(i, v)| {
                        let (_, w, _) = &cols[i];
                        let c = cell(*w, false, p).font_family(Palette::mono(cx));
                        match v {
                            Some(v) => c.child(v.to_string()),
                            None => c.text_color(p.nul).child("NULL"),
                        }
                    }))
                    .into_any_element()
            })
            .collect();
        let width = cols.iter().map(|c| c.1).sum::<f32>() + LAST_MIN;
        scrollable(
            "pv-tabular",
            width,
            div().child(header(&cols, p)).children(rows).child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .text_size(px(12.5))
                    .text_color(p.mut_)
                    .child("EXPLAIN tradicional, o mesmo do terminal."),
            ),
            p,
        )
    }
}
