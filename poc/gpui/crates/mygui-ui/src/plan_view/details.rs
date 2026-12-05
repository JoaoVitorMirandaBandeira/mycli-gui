//! O painel à direita: o nó selecionado (índice, linhas, custo, diagnósticos, JSON bruto) ou, sem
//! seleção, a consulta como o otimizador a reescreveu e os avisos do servidor.
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use mygui_core::plan::{self, Kind};
use serde_json::Value;

use super::node;
use super::sqlcode::{accent_bar, sql_box};
use super::{DETAILS_W, PlanView};
use crate::theme::Palette;

/// Chaves que o JSON bruto do nó mostra como `…` (já aparecem como filhos no diagrama).
const COLLAPSED: [&str; 6] = [
    "materialized_from_subquery",
    "materialized",
    "attached_subqueries",
    "nested_loop",
    "query_specifications",
    "table",
];

/// O JSON do nó sem os ramos que viram outros nós (a v1 troca por `…`).
pub(super) fn trim_raw(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    (k.clone(), if COLLAPSED.contains(&k.as_str()) { Value::String("…".into()) } else { trim_raw(v) })
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(trim_raw).collect()),
        other => other.clone(),
    }
}

fn heading(t: &'static str, p: &Palette) -> Div {
    div().mt(px(12.)).mb(px(4.)).text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(p.mut_).child(t)
}

impl PlanView {
    pub(super) fn details(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let aside = div()
            .id("pv-details")
            .w(px(DETAILS_W))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(p.line)
            .bg(p.bg2)
            .text_size(px(12.5))
            .text_color(p.fg);
        let nodes = self.plan.nodes();
        let Some((idx, n)) = self.selected.and_then(|i| nodes.get(i).map(|(n, _)| (i, *n))) else {
            return aside.child(self.overview(p, cx));
        };
        let row = |k: &str, v: Option<String>| {
            v.filter(|v| !v.is_empty()).map(|v| {
                div()
                    .flex()
                    .gap(px(12.))
                    .py(px(2.))
                    .child(div().flex_none().text_color(p.mut_).child(k.to_string()))
                    .child(div().min_w_0().child(v))
            })
        };
        let h4 = |t: &'static str| {
            div().mt(px(12.)).mb(px(4.)).text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(p.mut_).child(t)
        };
        let section = |title: &'static str, rows: Vec<Option<Div>>| {
            div().px(px(14.)).child(h4(title)).children(rows.into_iter().flatten())
        };
        let raw = |k: &str| {
            n.raw.get(k).map(|v| match v {
                Value::Array(a) => a
                    .iter()
                    .map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string))
                    .collect::<Vec<_>>()
                    .join(", "),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
        };
        let (name, alias) = match n.kind {
            Kind::Table => node::names(n, &self.aliases),
            Kind::Nl => ("Junção".into(), None),
            _ => (n.title.clone().unwrap_or_default(), None),
        };
        let mut body = div().pb(px(14.)).child(
            div()
                .relative()
                .px(px(14.))
                .pt(px(12.))
                .pb(px(2.))
                .pr(px(34.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD)
                .when_some(n.access.clone().filter(|_| n.kind == Kind::Table), |d, a| {
                    d.child(
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(Palette::access(n.access_color(), cx))
                            .text_size(px(11.))
                            .text_color(gpui_kit::white())
                            .child(a),
                    )
                })
                .child(name)
                .when_some(alias, |d, a| d.child(div().font_weight(FontWeight::NORMAL).text_color(p.mut_).child(a)))
                .child(
                    div()
                        .id("pv-close")
                        .absolute()
                        .right(px(8.))
                        .top(px(8.))
                        .px(px(6.))
                        .text_size(px(16.))
                        .text_color(p.mut_)
                        .cursor_pointer()
                        .child("×")
                        .on_click(cx.listener(|v, _, _, cx| v.select(None, cx))),
                ),
        );
        if n.kind == Kind::Table {
            body = body.child(div().px(px(14.)).text_color(p.mut_).child(format!(
                "{} ({})",
                node::access_name(n.access.as_deref()),
                n.access.as_deref().unwrap_or("?")
            )));
        }
        if !n.flags.is_empty() {
            body = body.child(div().px(px(14.)).pt(px(6.)).flex().flex_wrap().gap(px(4.)).children(
                n.flags.iter().map(|f| {
                    let warn = ["temp", "filesort", "buffer"].iter().any(|w| f.contains(w));
                    div()
                        .px(px(7.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(if warn { p.warn } else { p.line })
                        .text_color(if warn { p.warn } else { p.fg })
                        .bg(p.bg)
                        .text_size(px(11.))
                        .child(f.clone())
                }),
            ));
        }
        // diagnósticos deste nó
        let mine: Vec<_> = self.insights.iter().enumerate().filter(|(_, i)| i.node == idx).collect();
        if !mine.is_empty() {
            body = body.child(div().px(px(14.)).child(heading("DIAGNÓSTICO", p)).children(mine.into_iter().map(
                |(k, ins)| {
                    let color = Palette::access(super::ribbon::tone(ins.sev), cx);
                    div()
                        .mb(px(6.))
                        .p(px(8.))
                        .relative()
                        .overflow_hidden()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(p.line)
                        .bg(p.bg)
                        .child(accent_bar(color))
                        .child(div().font_weight(FontWeight::BOLD).child(ins.title.clone()))
                        .child(div().mt(px(2.)).text_color(p.mut_).child(ins.text.clone()))
                        .children(ins.fix.as_ref().map(|f| {
                            div()
                                .mt(px(6.))
                                .child(sql_box(format!("pv-fix-{k}"), &f.sql, true, p, cx))
                                .child(div().mt(px(4.)).text_color(p.mut_).child(f.why.clone()))
                        }))
                },
            )));
        }
        let e = &n.est;
        let fmt = |v: Option<f64>| v.map(|v| plan::fmt_n(Some(v)));
        match n.kind {
            Kind::Table => {
                body = body
                    .child(section(
                        "ÍNDICE",
                        vec![
                            row("usado", Some(n.key.clone().unwrap_or_else(|| "nenhum".into()))),
                            row("partes usadas", raw("used_key_parts")),
                            row("tamanho da chave", raw("key_length")),
                            row("ref", raw("ref")),
                            row("possíveis", raw("possible_keys")),
                        ],
                    ))
                    .child(section(
                        "LINHAS (ESTIMADAS)",
                        vec![
                            row("lidas por varredura", fmt(e.scan)),
                            row("seguem para o próximo passo", fmt(e.rows)),
                            row("filtered", e.filtered.map(|f| format!("{}%", plan::fmt_n(Some(f))))),
                        ],
                    ))
                    .child(section(
                        "CUSTO",
                        vec![
                            row("leitura", fmt(e.read)),
                            row("avaliação", fmt(e.eval)),
                            row("acumulado (prefix)", fmt(e.prefix)),
                            row("execuções estimadas", (n.mult > 1.0).then(|| plan::fmt_n(Some(n.mult)))),
                            row("% do total", Some(plan::pct_s(Some(n.pct)))),
                        ],
                    ))
                    .child(
                        div().mx(px(14.)).mt(px(3.)).h(px(6.)).rounded(px(3.)).bg(p.bg3).overflow_hidden().child(
                            div()
                                .h_full()
                                .w(px((DETAILS_W - 28.) * n.pct as f32))
                                .bg(Palette::access(plan::heat(n.pct), cx)),
                        ),
                    )
                    .when_some(n.cond.clone(), |d, c| d.child(code_box("CONDIÇÃO APLICADA", c, p, cx)));
            }
            Kind::Nl => {
                body = body.child(
                    div()
                        .px(px(14.))
                        .pt(px(6.))
                        .text_color(p.mut_)
                        .child("A primeira tabela dirige: para cada linha dela, o MySQL busca as correspondentes nas próximas, nesta ordem."),
                );
                let rows = n
                    .children
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let name = if c.kind == Kind::Table {
                            node::names(c, &self.aliases).0
                        } else {
                            c.title.clone().unwrap_or_default()
                        };
                        let join = if i > 0 {
                            format!(" · {}", n.joins.get(i - 1).cloned().unwrap_or_default())
                        } else {
                            String::new()
                        };
                        row(
                            &format!("{}º", i + 1),
                            Some(format!("{name} → {} linhas{join}", plan::fmt_n(plan::out_rows(c)))),
                        )
                    })
                    .collect();
                body = body.child(section("ORDEM DO JOIN", rows));
            }
            _ => {
                body = body.child(section(
                    "DETALHES",
                    vec![
                        row("tipo", Some(if n.kind == Kind::Block { "bloco SELECT" } else { "operação" }.into())),
                        row("detalhe", n.detail.clone()),
                        row("linhas", fmt(plan::out_rows(n))),
                        row(if n.kind == Kind::Block { "custo do bloco" } else { "custo" }, fmt(e.cost)),
                    ],
                ));
            }
        }
        // JSON bruto do nó, recolhível
        let open = self.raw_open;
        body = body.child(
            div()
                .px(px(14.))
                .child(
                    div()
                        .id("pv-raw-toggle")
                        .mt(px(12.))
                        .cursor_pointer()
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.mut_)
                        .child(format!("{} DADOS BRUTOS (JSON DO NÓ)", if open { "▾" } else { "▸" }))
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.raw_open = !v.raw_open;
                            cx.notify();
                        })),
                )
                .when(open, |d| {
                    d.child(
                        div()
                            .mt(px(4.))
                            .p(px(8.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(p.line)
                            .bg(p.bg)
                            .font_family(Palette::mono(cx))
                            .text_size(px(11.5))
                            .child(serde_json::to_string_pretty(&trim_raw(&n.raw)).unwrap_or_default()),
                    )
                }),
        );
        aside.child(body)
    }

    /// Sem nó selecionado: a consulta como o MySQL a interpretou e os avisos do servidor.
    fn overview(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let intro = div()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .line_height(px(19.))
            .text_color(p.mut_)
            .child(
                div()
                    .child(div().font_weight(FontWeight::BOLD).text_color(p.fg).child("Plano estimado"))
                    .child("Previsão do otimizador (EXPLAIN FORMAT=JSON). A consulta não foi executada."),
            )
            .child("Clique num nó para ver os detalhes; duplo clique acha a tabela no editor.")
            .child("Roda do mouse: zoom · arrastar: mover · F: ajustar.");
        let rewritten = self.rewritten.clone().map(|sql| {
            div()
                .px(px(14.))
                .child(heading("COMO O MYSQL INTERPRETOU A CONSULTA", p))
                .child(sql_box("pv-rewritten", &sql, true, p, cx))
                .child(div().mt(px(6.)).text_color(p.mut_).line_height(px(18.)).child("Não é uma versão mais rápida: é a mesma consulta depois das transformações internas do otimizador (SELECT * expandido, JOINs normalizados, condições movidas e propagadas). Executá-la gera o mesmo plano. Vem do SHOW WARNINGS logo após o EXPLAIN."))
        });
        let notes = (!self.report.notes.is_empty()).then(|| {
            div().px(px(14.)).pb(px(14.)).child(heading("AVISOS DO SERVIDOR", p)).children(
                self.report.notes.iter().map(|w| {
                    div()
                        .mb(px(6.))
                        .p(px(8.))
                        .relative()
                        .overflow_hidden()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(p.line)
                        .bg(p.bg)
                        .child(accent_bar(p.warn))
                        .child(format!("{} {}: {}", w.level, w.code, w.message))
                }),
            )
        });
        div().child(intro).children(rewritten).children(notes)
    }
}

pub(super) fn code_box(title: &'static str, text: String, p: &Palette, cx: &App) -> Div {
    div().px(px(14.)).child(heading(title, p)).child(
        div()
            .p(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(p.line)
            .bg(p.bg)
            .font_family(Palette::mono(cx))
            .text_size(px(12.))
            .child(text),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_bruto_troca_os_ramos_que_viram_nos() {
        let raw: Value = serde_json::from_str(
            r#"{"table_name":"t","access_type":"ALL","attached_subqueries":[{"a":1}],"nested_loop":[{"table":{"x":1}}],"cost_info":{"read_cost":"1.0"}}"#,
        )
        .unwrap();
        let out = trim_raw(&raw);
        assert_eq!(out["attached_subqueries"], "…");
        assert_eq!(out["nested_loop"], "…");
        assert_eq!(out["table_name"], "t");
        assert_eq!(out["cost_info"]["read_cost"], "1.0");
    }
}
