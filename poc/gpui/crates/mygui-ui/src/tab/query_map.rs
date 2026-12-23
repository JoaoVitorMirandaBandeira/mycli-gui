use std::ops::Range;

use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, px,
};
use mygui_core::{
    query_map::{self, QueryMap},
    sql::Document,
};

use super::{Tab, output::Output};
use crate::{theme::Palette, widgets::button};

pub(super) struct MapView {
    sql: String,
    start: usize,
    jump_selection: Option<Range<usize>>,
    map: Result<QueryMap, String>,
}

impl Tab {
    fn open_query_map(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let selected = editor.selected_range();
        let text = editor.value().to_string();
        let selected_map = self.query_map.as_ref().filter(|view| view.jump_selection.as_ref() == Some(&selected));
        let range = if let Some(view) = selected_map {
            Ok(Some(view.start..view.start + view.sql.len()))
        } else if selected.is_empty() {
            Document::new(&text)
                .statement_at(editor.cursor())
                .map(|statement| statement.map(|s| s.from..s.body_end))
                .map_err(|e| e.0)
        } else {
            Ok(Some(selected))
        };
        let schema = &self.connection.read(cx).schema;
        let analyze = |sql: &str| {
            query_map::analyze(sql, &|db, table, column| {
                if db.is_some_and(|db| db != schema.db) {
                    return None;
                }
                let table = schema.table(table).filter(|t| t.loaded)?;
                Some(table.columns.iter().any(|col| col.name.eq_ignore_ascii_case(column)))
            })
            .ok_or_else(|| "Selecione uma única consulta SELECT ou coloque o cursor nela".to_owned())
        };
        let jump_selection = selected_map.and_then(|v| v.jump_selection.clone());
        self.query_map = Some(match range {
            Ok(Some(range)) => MapView {
                sql: text[range.clone()].to_owned(),
                start: range.start,
                jump_selection,
                map: analyze(&text[range]),
            },
            Ok(None) => MapView {
                sql: String::new(),
                start: 0,
                jump_selection: None,
                map: Err("Coloque o cursor em uma consulta SELECT".into()),
            },
            Err(error) => MapView { sql: String::new(), start: 0, jump_selection: None, map: Err(error) },
        });
        self.show_query_map = true;
        cx.notify();
    }

    pub(super) fn query_map_controls(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let showing = self.show_query_map;
        let has_map = self.query_map.as_ref().is_some_and(|v| v.map.is_ok());
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(p.line)
            .bg(p.bg2)
            .child(button("query-map", p).child(if showing { "Atualizar mapa" } else { "Mapa da consulta" }).on_click(
                cx.listener(|tab, _, _, cx| {
                    tab.open_query_map(cx);
                }),
            ))
            .children((showing && has_map).then(|| {
                button("query-map-plan", p).child("Plano de execução").on_click(cx.listener(|tab, _, window, cx| {
                    let Some(view) = &tab.query_map else { return };
                    if view.map.is_err() || tab.is_running() {
                        return;
                    }
                    let sql = view.sql.clone();
                    if matches!(tab.output, Output::Plan(_)) && tab.last_source.trim() == sql.trim() {
                        tab.show_query_map = false;
                        cx.notify();
                    } else {
                        tab.execute(sql, true, window, cx);
                    }
                }))
            }))
            .children(showing.then(|| {
                button("query-map-close", p).child("Voltar ao resultado").on_click(cx.listener(|tab, _, _, cx| {
                    tab.show_query_map = false;
                    cx.notify();
                }))
            }))
            .children(super::ai::enabled(cx).then(|| {
                button("explain-ai", p).child("✨ Explicar com IA").on_click(cx.listener(|tab, _, window, cx| {
                    tab.explicar_ai(window, cx);
                }))
            }))
            .into_any_element()
    }

    pub(super) fn render_query_map(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.query_map.as_ref().filter(|_| self.show_query_map)?;
        let map = match &view.map {
            Ok(map) => map,
            Err(error) => return Some(div().p_4().text_color(p.warn).child(error.clone()).into_any_element()),
        };
        let cursor = self.editor.read(cx).cursor().checked_sub(view.start);
        let scope_cards = map.scopes.iter().enumerate().rev().map(|(scope_id, scope)| {
            let selected = cursor.is_some_and(|cursor| {
                scope.span.contains(&cursor) && !map.scopes[..scope_id].iter().any(|s| s.span.contains(&cursor))
            });
            let sources = scope
                .sources
                .iter()
                .enumerate()
                .map(|(i, source)| {
                    let label = if source.alias == source.name {
                        source.name.clone()
                    } else {
                        format!("{} · {}", source.name, source.alias)
                    };
                    let upstream = source.upstream.map(|id| SharedString::from(map.scopes[id].name.clone()));
                    let relation = source.join.as_ref().map(|join| {
                        let label: SharedString =
                            source.condition.as_ref().map_or_else(|| join.clone(), |c| format!("{join} · {c}")).into();
                        let range = source.condition_span.clone().unwrap_or_else(|| source.span.clone());
                        jump(("map-join", scope_id, i), label, range, cursor, p, cx).text_color(p.mut_)
                    });
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .children(relation)
                        .child(jump(("map-source", scope_id, i), label.into(), source.span.clone(), cursor, p, cx))
                        .children(upstream.map(|label| div().text_color(p.mut_).child(format!("← {label}"))))
                })
                .collect::<Vec<_>>();
            let filters = scope
                .filters
                .iter()
                .enumerate()
                .map(|(i, filter)| {
                    let sources = (!filter.sources.is_empty()).then(|| SharedString::from(filter.sources.join(", ")));
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(jump(
                            ("map-filter", scope_id, i),
                            filter.text.clone().into(),
                            filter.span.clone(),
                            cursor,
                            p,
                            cx,
                        ))
                        .children(sources.map(|sources| div().text_color(p.mut_).child(sources)))
                })
                .collect::<Vec<_>>();
            let columns = scope
                .columns
                .iter()
                .enumerate()
                .map(|(i, column)| {
                    let mut origins = column.origins.join(", ");
                    if column.unresolved {
                        if !origins.is_empty() {
                            origins.push_str(" · ");
                        }
                        origins.push_str("Origem parcial ou indeterminada");
                    }
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(jump(
                            ("map-column", scope_id, i),
                            column.name.clone().into(),
                            column.span.clone(),
                            cursor,
                            p,
                            cx,
                        ))
                        .child(div().text_color(p.mut_).child(origins))
                })
                .collect::<Vec<_>>();
            div()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded(px(6.))
                .bg(p.bg2)
                .border_1()
                .border_color(if selected { p.acc } else { p.line })
                .child(div().font_weight(FontWeight::BOLD).child(scope.name.clone()))
                .children(sources)
                .children(filters)
                .children((!scope.columns.is_empty()).then(|| div().text_color(p.mut_).child("Colunas do resultado")))
                .children(columns)
                .children(scope.hints.iter().map(|hint| div().text_color(p.warn).child(hint.clone())))
        });
        Some(
            div()
                .id("query-map-scroll")
                .size_full()
                .overflow_scroll()
                .p_3()
                .flex()
                .flex_col()
                .gap_3()
                .children(map.partial.then(|| {
                    div().text_color(p.warn).child("Mapa parcial. Alguns trechos do SQL não puderam ser interpretados.")
                }))
                .children(scope_cards)
                .into_any_element(),
        )
    }

    fn select_query_map_range(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &mut self.query_map else { return };
        let range = view.start + range.start..view.start + range.end;
        view.jump_selection = Some(range.clone());
        self.editor.update(cx, |state, cx| {
            state.set_selected_range(range, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }
}

fn jump(
    id: (&'static str, usize, usize),
    label: SharedString,
    span: Range<usize>,
    cursor: Option<usize>,
    p: &Palette,
    cx: &mut Context<Tab>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let selected = cursor.is_some_and(|cursor| span.contains(&cursor));
    button(SharedString::from(format!("{}-{}-{}", id.0, id.1, id.2)), p)
        .border_color(if selected { p.acc } else { p.line })
        .child(label)
        .on_click(cx.listener(move |tab, _, window, cx| tab.select_query_map_range(span.clone(), window, cx)))
}
