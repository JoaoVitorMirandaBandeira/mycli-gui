//! Lateral da v1: filtro, ⟳ (relê o schema), tabelas em mono com ≡ para ver as colunas e a
//! contagem no rodapé. Clique no nome abre `SELECT` numa aba nova e executa.
use std::collections::HashSet;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px, uniform_list,
};
use mygui_db::Schema;

use super::MainWindow;
use crate::theme::Palette;
use crate::widgets::button;

/// Uma linha da lista: tabela ou coluna de uma tabela aberta (todas com a mesma altura).
#[derive(Clone)]
enum Row {
    Table {
        name: SharedString,
        open: bool,
        view: bool,
    },
    Column {
        name: SharedString,
        ty: SharedString,
        primary: bool,
    },
    /// Colunas da tabela aberta ainda sendo lidas (sob demanda).
    Loading,
}

fn rows(schema: &Schema, needle: &str, open: &HashSet<String>) -> (Vec<Row>, usize) {
    let mut out = vec![];
    let mut shown = 0;
    for t in schema.tables.iter().filter(|t| t.name.to_lowercase().contains(needle)) {
        shown += 1;
        let is_open = open.contains(&t.name);
        out.push(Row::Table { name: t.name.clone().into(), open: is_open, view: t.view });
        if is_open && !t.loaded {
            out.push(Row::Loading);
        } else if is_open {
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
    width: f32,
    p: &Palette,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let needle = filter.read(cx).value().trim().to_lowercase();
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
                    Row::Table { name, open, view } => div()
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
                                this.open_table(&name, window, cx);
                            }
                        }))
                        .child(
                            div().flex_1().truncate().font_family(mono.clone()).text_size(px(12.5)).child(name.clone()),
                        )
                        .child(
                            div()
                                .id(("info", i))
                                .px(px(4.))
                                .rounded(px(4.))
                                .text_color(mut_)
                                .hover(|s| s.bg(line).text_color(fg))
                                .tooltip(|window, cx| Tooltip::new("Estrutura (DESCRIBE)").build(window, cx))
                                .on_click(cx.listener({
                                    let name = name.clone();
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_structure(&name, window, cx);
                                    }
                                }))
                                .child("ⓘ"),
                        )
                        .when(!view, |d| {
                            d.child(
                                div()
                                    .id(("idx", i))
                                    .px(px(4.))
                                    .rounded(px(4.))
                                    .text_color(mut_)
                                    .hover(|s| s.bg(line).text_color(fg))
                                    .tooltip(|window, cx| Tooltip::new("Índices (SHOW INDEX)").build(window, cx))
                                    .on_click(cx.listener({
                                        let name = name.clone();
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.open_indexes(&name, window, cx);
                                        }
                                    }))
                                    .child("⌗"),
                            )
                        })
                        .child(
                            div()
                                .id(("cols", i))
                                .px(px(4.))
                                .rounded(px(4.))
                                .text_color(mut_)
                                .when(open, |d| d.text_color(fg))
                                .hover(|s| s.bg(line).text_color(fg))
                                .tooltip(|window, cx| Tooltip::new("Colunas").build(window, cx))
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
                    Row::Loading => div()
                        .id(i)
                        .w_full()
                        .pl(px(24.))
                        .py(px(3.))
                        .text_size(px(12.))
                        .text_color(mut_)
                        .child("carregando colunas…"),
                })
                .collect()
        }),
    )
    .flex_1();
    let accent = p.acc;
    div()
        .relative()
        .flex()
        .flex_col()
        .w(px(width))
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
                .child(
                    button("er-map", p)
                        .tooltip(|window, cx| {
                            Tooltip::new("Copiar o mapa do banco (Mermaid erDiagram, com FKs deduzidas)")
                                .build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, window, cx| this.copy_er_map(window, cx)))
                        .child("◫"),
                )
                .child(button("reload", p).on_click(cx.listener(|this, _, _, cx| this.reload_schema(cx))).child("⟳")),
        )
        .child(list)
        .child(
            div().px(px(10.)).py_1().text_size(px(12.)).text_color(mut_).border_t_1().border_color(p.line).child(count),
        )
        // alça de arrasto na borda direita
        .child(
            div()
                .id("sidebar-resize")
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(-3.))
                .w(px(6.))
                .cursor_col_resize()
                .hover(|s| s.bg(accent.opacity(0.35)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.resizing_sidebar = true;
                        cx.stop_propagation();
                    }),
                ),
        )
        .into_any_element()
}
