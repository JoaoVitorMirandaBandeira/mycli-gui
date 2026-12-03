//! Lateral da v1: filtro, ⟳ (relê o schema), tabelas em mono com ≡ para ver as colunas e a
//! contagem no rodapé. Clique no nome abre `SELECT` numa aba nova.
use std::collections::HashSet;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px, uniform_list,
};
use mygui_db::Schema;

use super::MainWindow;
use crate::theme::Palette;
use crate::widgets::button;

/// Uma linha da lista: tabela ou coluna de uma tabela aberta (todas com a mesma altura).
#[derive(Clone)]
enum Row {
    Table { name: SharedString, open: bool },
    Column { name: SharedString, ty: SharedString, primary: bool },
}

fn rows(schema: &Schema, needle: &str, open: &HashSet<String>) -> (Vec<Row>, usize) {
    let mut out = vec![];
    let mut shown = 0;
    for t in schema.tables.iter().filter(|t| t.name.to_lowercase().contains(needle)) {
        shown += 1;
        let is_open = open.contains(&t.name);
        out.push(Row::Table { name: t.name.clone().into(), open: is_open });
        if is_open {
            out.extend(t.columns.iter().map(|c| Row::Column {
                name: c.name.clone().into(),
                ty: c.ty.clone().into(),
                primary: c.primary,
            }));
        }
    }
    (out, shown)
}

pub(super) fn render(
    filter: &Entity<InputState>,
    schema: &Schema,
    open: &HashSet<String>,
    p: &Palette,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let needle = filter.read(cx).value().to_lowercase();
    let (list, shown) = rows(schema, &needle, open);
    let count = format!("{shown}/{} tabelas", schema.tables.len());
    let (hover, mut_, line, fg) = (p.bg3, p.mut_, p.line, p.fg);
    let mono = Palette::mono(cx);
    let list = uniform_list(
        "tables",
        list.len(),
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            range
                .map(|i| match list[i].clone() {
                    Row::Table { name, open } => div()
                        .id(i)
                        .w_full()
                        .flex()
                        .items_center()
                        .px(px(10.))
                        .py(px(3.))
                        .cursor_pointer()
                        .hover(|s| s.bg(hover))
                        .on_click(cx.listener({
                            let name = name.clone();
                            move |this, _, window, cx| {
                                _ = this.new_tab(&format!("SELECT * FROM {name};"), window, cx);
                            }
                        }))
                        .child(
                            div().flex_1().truncate().font_family(mono.clone()).text_size(px(12.5)).child(name.clone()),
                        )
                        .child(
                            div()
                                .id(("cols", i))
                                .px(px(4.))
                                .rounded(px(4.))
                                .text_color(mut_)
                                .when(open, |d| d.text_color(fg))
                                .hover(|s| s.bg(line).text_color(fg))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_columns(&name, cx);
                                }))
                                .child("≡"),
                        ),
                    Row::Column { name, ty, primary } => div()
                        .id(i)
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl(px(24.))
                        .pr(px(10.))
                        .py(px(3.))
                        .font_family(mono.clone())
                        .text_size(px(12.))
                        .child(div().truncate().when(primary, |d| d.underline()).child(name))
                        .child(div().flex_1())
                        .child(div().text_color(mut_).truncate().child(ty)),
                })
                .collect()
        }),
    )
    .flex_1();
    div()
        .flex()
        .flex_col()
        .w(px(250.))
        .flex_none()
        .min_h_0()
        .bg(p.bg2)
        .border_r_1()
        .border_color(p.line)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .p_2()
                .child(div().flex_1().child(Input::new(filter)))
                .child(button("reload", p).on_click(cx.listener(|this, _, _, cx| this.reload_schema(cx))).child("⟳")),
        )
        .child(list)
        .child(
            div().px(px(10.)).py_1().text_size(px(12.)).text_color(mut_).border_t_1().border_color(p.line).child(count),
        )
        .into_any_element()
}
