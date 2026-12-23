//! Controles da grade (#33): filtro por coluna no cabeçalho, "Aplicar ao SQL", reexecução no
//! servidor para resultados truncados, busca `Ctrl+F`, resumo da seleção e visibilidade/largura de
//! colunas.
use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Focusable as _, FontWeight, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement, StatefulInteractiveElement as _, Styled, Window, div, px,
};
use mygui_core::column_filter::{ColumnFilter, FilterOp};
use mygui_core::sql::apply_grid_clauses;
use mygui_core::value_filter::ValueFilter;
use mygui_db::state_file;

use super::Tab;
use super::TabEvent;
use super::output::{GridOutput, Output};
use super::params::Prepared;
use crate::grid::ResultGrid;
use crate::theme::Palette;
use crate::widgets::{MenuTrigger, button, primary};

/// Estado da grade preservado entre a saída para o servidor e a chegada do novo resultado.
pub(super) struct PendingGridState {
    pub base_sql: String,
    pub base_source: String,
    pub column_filters: Vec<(String, FilterOp, String, String)>,
    pub value_filters: Vec<(String, Option<String>, bool)>,
    pub sort: Option<(String, bool)>,
    pub reason: &'static str,
}

impl Tab {
    /// Abre o editor de filtro no cabeçalho da coluna `col`.
    pub fn open_column_filter(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        let existing = g.table.read(cx).delegate().column_filter(col).cloned();
        let (op, val, end) = match existing {
            Some(f) => (f.op, f.value, f.value_end),
            None => (FilterOp::Eq, String::new(), String::new()),
        };
        g.col_filter_open = Some(col);
        g.col_filter_op = op;
        g.col_filter_val.update(cx, |s, cx| s.set_value(val, window, cx));
        g.col_filter_end.update(cx, |s, cx| s.set_value(end, window, cx));
        if op.needs_value() {
            g.col_filter_val.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn set_column_filter_op(&mut self, op: FilterOp, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        g.col_filter_op = op;
        if op.needs_value() {
            g.col_filter_val.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn close_column_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        g.col_filter_open = None;
        window.focus(&g.table.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn apply_column_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        let Some(col) = g.col_filter_open else { return };
        let op = g.col_filter_op;
        let value = g.col_filter_val.read(cx).value().to_string();
        let value_end = g.col_filter_end.read(cx).value().to_string();
        let filter = ColumnFilter { col, op, value, value_end };
        g.col_filter_open = None;
        if !filter.is_active() {
            g.table.update(cx, |t, cx| {
                t.delegate_mut().remove_column_filter(col);
                t.refresh(cx);
                cx.notify();
            });
        } else {
            g.table.update(cx, |t, cx| {
                t.delegate_mut().set_column_filter(filter);
                t.refresh(cx);
                cx.notify();
            });
        }
        window.focus(&g.table.focus_handle(cx), cx);
        self.sync_grid_after_filter_change("Filtrado no servidor", window, cx);
        cx.notify();
    }

    pub(super) fn remove_column_filter(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        if g.col_filter_open == Some(col) {
            g.col_filter_open = None;
        }
        g.table.update(cx, |t, cx| {
            t.delegate_mut().remove_column_filter(col);
            t.refresh(cx);
            cx.notify();
        });
        self.sync_grid_after_filter_change("Filtro atualizado no servidor", window, cx);
        cx.notify();
    }

    pub(super) fn remove_value_filter(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        g.table.update(cx, |t, cx| {
            t.delegate_mut().remove_value_filter(index);
            t.refresh(cx);
            cx.notify();
        });
        self.sync_grid_after_filter_change("Filtro atualizado no servidor", window, cx);
        cx.notify();
    }

    pub(super) fn clear_grid_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        g.col_filter_open = None;
        g.table.update(cx, |t, cx| {
            t.delegate_mut().clear_all_filters();
            t.refresh(cx);
            cx.notify();
        });
        self.sync_grid_after_filter_change("Filtros limpos no servidor", window, cx);
        cx.notify();
    }

    /// Ordena no servidor quando o resultado está truncado; cai para ordenação local se a consulta
    /// não puder ser reescrita.
    pub(super) fn sort_column_from_header(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &self.output else { return };
        let base_sql = g.base_sql.clone();
        let base_source = g.base_source.clone();
        let (incomplete, predicates, next_sort, col_filters, val_filters) = {
            let grid = g.table.read(cx).delegate();
            let next = grid.next_sort_for(col);
            (
                grid.is_incomplete(),
                grid.active_where_predicates(),
                next,
                snapshot_column_filters(grid),
                snapshot_value_filters(grid),
            )
        };
        if !incomplete {
            g.table.update(cx, |t, cx| {
                t.delegate_mut().toggle_sort(col);
                t.refresh(cx);
                cx.notify();
            });
            return;
        }
        let names = g.table.read(cx).delegate().column_names().to_vec();
        let sort_name = next_sort.and_then(|(c, asc)| names.get(c).map(|n| (n.clone(), asc)));
        let sort_ref = sort_name.as_ref().map(|(n, asc)| (n.as_str(), *asc));
        if let Some(rewritten) = apply_grid_clauses(&base_sql, &predicates, sort_ref)
            && !self.has_pending_edits(cx)
        {
            let reason = if sort_ref.is_some() { "Ordenado no servidor" } else { "Ordem original do servidor" };
            let source = rewrite_source(&base_source, &predicates, sort_ref);
            self.pending_grid_state = Some(PendingGridState {
                base_sql,
                base_source,
                column_filters: col_filters,
                value_filters: val_filters,
                sort: sort_name,
                reason,
            });
            self.rerun_grid_sql(rewritten, source, window, cx);
            return;
        }
        g.table.update(cx, |t, cx| {
            t.delegate_mut().toggle_sort(col);
            t.refresh(cx);
            cx.notify();
        });
        self.toast("Ordenado localmente", window, cx);
    }

    /// Reexecuta no servidor quando filtros mudam em um resultado truncado (ou que já havia sido
    /// reescrito pelo servidor).
    pub(super) fn sync_grid_after_filter_change(
        &mut self,
        reason: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Output::Grid(g) = &self.output else { return };
        let base_sql = g.base_sql.clone();
        let base_source = g.base_source.clone();
        let was_rewritten = self.last_raw != base_sql;
        let grid = g.table.read(cx).delegate();
        if !grid.is_incomplete() && !was_rewritten {
            return;
        }
        if self.has_pending_edits(cx) {
            self.toast("Salve ou descarte as edições antes de reexecutar no servidor", window, cx);
            return;
        }
        let predicates = grid.active_where_predicates();
        let sort_name = grid.active_sort().map(|(n, asc)| (n.to_string(), asc));
        let sort_ref = sort_name.as_ref().map(|(n, asc)| (n.as_str(), *asc));
        let Some(rewritten) = apply_grid_clauses(&base_sql, &predicates, sort_ref) else {
            return;
        };
        if rewritten == self.last_raw {
            return;
        }
        let source = rewrite_source(&base_source, &predicates, sort_ref);
        self.pending_grid_state = Some(PendingGridState {
            base_sql,
            base_source,
            column_filters: snapshot_column_filters(grid),
            value_filters: snapshot_value_filters(grid),
            sort: sort_name,
            reason,
        });
        self.rerun_grid_sql(rewritten, source, window, cx);
    }

    /// Reexecuta a grade com o SQL reescrito. Os valores dos parâmetros são os da execução que
    /// trouxe a grade: o formulário não se abre de novo.
    fn rerun_grid_sql(&mut self, sql: String, source: String, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_rerun = true;
        let prepared = Prepared { sql, source };
        self.start(prepared, false, window, cx);
        self.grid_rerun = false;
    }

    /// Botão "Aplicar ao SQL": escreve os filtros e ordenação da grade na consulta do editor.
    pub(super) fn apply_grid_to_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &self.output else { return };
        // o editor recebe o texto com os marcadores, nunca os valores digitados
        let base_source = g.base_source.clone();
        let grid = g.table.read(cx).delegate();
        let predicates = grid.active_where_predicates();
        let sort_name = grid.active_sort().map(|(n, asc)| (n.to_string(), asc));
        let sort_ref = sort_name.as_ref().map(|(n, asc)| (n.as_str(), *asc));
        if predicates.is_empty() && sort_ref.is_none() {
            return;
        }
        let Some(sql) = apply_grid_clauses(&base_source, &predicates, sort_ref) else {
            self.toast("Esta consulta não aceita WHERE/ORDER BY automático", window, cx);
            return;
        };
        self.editor.update(cx, |e, cx| e.replace_all(sql, window, cx));
        self.update_title(cx);
        cx.emit(TabEvent::Changed);
        self.toast("Filtro aplicado ao SQL", window, cx);
    }

    /// Ctrl+F na grade: abre e foca a barra de busca.
    pub fn open_grid_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        g.find_open = true;
        g.find_input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    pub(super) fn close_grid_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Output::Grid(g) = &mut self.output else { return };
        g.find_open = false;
        g.find_input.update(cx, |s, cx| s.set_value("", window, cx));
        g.table.update(cx, |t, cx| {
            t.delegate_mut().clear_find();
            cx.notify();
        });
        window.focus(&g.table.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn step_grid_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Output::Grid(g) = &self.output else { return };
        g.table.update(cx, |t, cx| {
            if let Some((row, vis_col)) = t.delegate_mut().step_find(forward) {
                t.set_selected_row(row, cx);
                t.scroll_to_row(row, cx);
                t.scroll_to_col(vis_col + 1, cx);
            }
            cx.notify();
        });
    }

    /// Menu "Colunas ▾": mostrar/ocultar colunas, desafixar e redefinir larguras.
    pub(super) fn columns_menu(
        &self,
        base: gpui_kit::Stateful<gpui_kit::Div>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tab = cx.entity().downgrade();
        MenuTrigger::new(base).dropdown_menu(move |menu, _, cx| {
            let Some(table) = tab.read_with(cx, |t, _| t.grid().cloned()).ok().flatten() else {
                return menu;
            };
            let (cols, hidden_count, pinned_count, has_widths) = {
                let grid = table.read(cx).delegate();
                let list: Vec<(usize, String, bool, bool)> = grid
                    .column_names()
                    .iter()
                    .enumerate()
                    .map(|(i, name)| (i, name.clone(), grid.is_hidden(i), grid.is_pinned(i)))
                    .collect();
                (list, grid.hidden_count(), grid.pinned_count(), grid.has_custom_widths())
            };
            let mut menu = cols.into_iter().fold(menu, |menu, (i, name, hidden, pinned)| {
                let tab = tab.clone();
                let check = if hidden { "  " } else { "✓ " };
                let pin = if pinned { " 📌" } else { "" };
                menu.item(PopupMenuItem::new(format!("{check}{name}{pin}")).on_click(move |_, window, cx| {
                    _ = tab.update(cx, |t, cx| t.toggle_column_visibility(i, window, cx));
                }))
            });
            if hidden_count > 0 || pinned_count > 0 || has_widths {
                menu = menu.separator();
            }
            if hidden_count > 0 {
                let tab = tab.clone();
                menu = menu.item(PopupMenuItem::new("Mostrar todas as colunas").on_click(move |_, _, cx| {
                    _ = tab.update(cx, |t, cx| t.show_all_columns(cx));
                }));
            }
            if pinned_count > 0 {
                let tab = tab.clone();
                menu = menu.item(PopupMenuItem::new("Desafixar todas").on_click(move |_, _, cx| {
                    _ = tab.update(cx, |t, cx| t.unpin_all_columns(cx));
                }));
            }
            if has_widths {
                let tab = tab.clone();
                menu = menu.item(PopupMenuItem::new("Redefinir larguras").on_click(move |_, _, cx| {
                    _ = tab.update(cx, |t, cx| t.reset_column_widths(cx));
                }));
            }
            menu
        })
    }

    pub(super) fn toggle_column_visibility(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        let ok = table.update(cx, |t, cx| {
            let ok = t.delegate_mut().toggle_hide_column(col);
            t.refresh(cx);
            cx.notify();
            ok
        });
        if !ok {
            self.toast("Deixe pelo menos uma coluna visível", window, cx);
        }
    }

    pub(super) fn show_all_columns(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        table.update(cx, |t, cx| {
            t.delegate_mut().show_all_columns();
            t.refresh(cx);
            cx.notify();
        });
    }

    pub(super) fn unpin_all_columns(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        table.update(cx, |t, cx| {
            t.delegate_mut().unpin_all_columns();
            t.refresh(cx);
            cx.notify();
        });
    }

    pub(super) fn reset_column_widths(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        let key = table.update(cx, |t, cx| {
            let key = t.delegate_mut().reset_column_widths();
            t.refresh(cx);
            cx.notify();
            key
        });
        if let Some(key) = key {
            self.schedule_save_widths(key, HashMap::new(), cx);
        }
    }

    pub(super) fn schedule_save_widths(&mut self, key: String, widths: HashMap<String, f32>, cx: &mut Context<Self>) {
        self._width_save_task = cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let Some(path) = state_file::path() else { return };
            _ = cx.background_spawn(async move { state_file::set_table_column_widths(&path, &key, &widths) }).await;
        });
    }

    /// Sub-barra da grade: editor de filtro por coluna, chips de filtros ativos e busca `Ctrl+F`.
    pub(super) fn grid_subbar(&self, g: &GridOutput, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let grid = g.table.read(cx).delegate();
        let col_filters = grid.column_filters().to_vec();
        let val_filters = grid.value_filters().to_vec();
        let names = grid.column_names().to_vec();
        let has_sort = grid.active_sort().is_some();
        let find_label = g.find_open.then(|| grid.find_label());
        let has_filters = !col_filters.is_empty() || !val_filters.is_empty();
        let can_apply_sql = (has_filters || has_sort)
            && apply_grid_clauses(&g.base_sql, &grid.active_where_predicates(), grid.active_sort()).is_some();

        if !g.find_open && g.col_filter_open.is_none() && !has_filters {
            return None;
        }

        let mut container = div().flex().flex_col().flex_none().bg(p.bg2).border_b_1().border_color(p.line);

        if let Some(col) = g.col_filter_open {
            let col_name = names.get(col).cloned().unwrap_or_default();
            let op = g.col_filter_op;
            let op_buttons = FilterOp::ALL.iter().map(|&candidate| {
                let active = candidate == op;
                button(("cf-op", candidate as usize), p)
                    .py(px(2.))
                    .px(px(6.))
                    .text_size(px(11.5))
                    .when(active, |b| b.bg(p.acc).border_color(p.acc).text_color(p.accfg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_column_filter_op(candidate, window, cx);
                    }))
                    .child(candidate.label())
            });
            container = container.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .px_3()
                    .py(px(5.))
                    .border_b_1()
                    .border_color(p.line)
                    .capture_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.close_column_filter(window, cx);
                        }
                    }))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.fg)
                            .child(format!("Filtrar `{col_name}`:")),
                    )
                    .children(op_buttons)
                    .when(op.needs_value(), |d| d.child(div().w(px(160.)).child(Input::new(&g.col_filter_val).small())))
                    .when(op.needs_end_value(), |d| {
                        d.child(div().text_size(px(12.)).text_color(p.mut_).child("e"))
                            .child(div().w(px(140.)).child(Input::new(&g.col_filter_end).small()))
                    })
                    .child(
                        primary("cf-apply", p)
                            .py(px(2.))
                            .px(px(8.))
                            .text_size(px(12.))
                            .on_click(cx.listener(|this, _, window, cx| this.apply_column_filter(window, cx)))
                            .child("Aplicar"),
                    )
                    .when(grid.has_column_filter(col), |d| {
                        d.child(
                            button("cf-clear", p)
                                .py(px(2.))
                                .px(px(8.))
                                .text_size(px(12.))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.remove_column_filter(col, window, cx);
                                }))
                                .child("Remover"),
                        )
                    })
                    .child(
                        button("cf-close", p)
                            .py(px(2.))
                            .px(px(6.))
                            .text_size(px(12.))
                            .on_click(cx.listener(|this, _, window, cx| this.close_column_filter(window, cx)))
                            .child("×"),
                    ),
            );
        }

        if has_filters {
            let mut chips = div().flex().flex_wrap().items_center().gap(px(6.)).px_3().py(px(4.));
            for f in &col_filters {
                let col = f.col;
                let col_name = names.get(col).map(String::as_str).unwrap_or("?");
                let label = f.badge(col_name);
                chips = chips.child(
                    button(("chip-cf", col), p)
                        .py(px(1.))
                        .px(px(7.))
                        .text_size(px(11.5))
                        .border_color(p.acc)
                        .text_color(p.acc)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_column_filter(col, window, cx);
                        }))
                        .child(format!("{label} ×")),
                );
            }
            for (idx, f) in val_filters.iter().enumerate() {
                let col_name = names.get(f.col).map(String::as_str).unwrap_or("?");
                let prefix = if f.exclude { "≠" } else { "=" };
                let val = f.value.as_deref().unwrap_or("NULL");
                let label = format!("`{col_name}` {prefix} '{val}'");
                chips = chips.child(
                    button(("chip-vf", idx), p)
                        .py(px(1.))
                        .px(px(7.))
                        .text_size(px(11.5))
                        .border_color(p.acc)
                        .text_color(p.acc)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_value_filter(idx, window, cx);
                        }))
                        .child(format!("{label} ×")),
                );
            }
            if can_apply_sql {
                chips = chips.child(
                    button("apply-to-sql", p)
                        .py(px(1.))
                        .px(px(8.))
                        .text_size(px(11.5))
                        .border_color(p.acc)
                        .text_color(p.acc)
                        .on_click(cx.listener(|this, _, window, cx| this.apply_grid_to_sql(window, cx)))
                        .child("Aplicar ao SQL"),
                );
            }
            chips = chips.child(
                button("clear-all-grid-filters", p)
                    .py(px(1.))
                    .px(px(7.))
                    .text_size(px(11.5))
                    .on_click(cx.listener(|this, _, window, cx| this.clear_grid_filters(window, cx)))
                    .child("Limpar filtros"),
            );
            container = container.child(chips);
        }

        if let Some(find_label) = find_label {
            container = container.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px_3()
                    .py(px(4.))
                    .border_t_1()
                    .border_color(p.line)
                    .capture_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.close_grid_find(window, cx);
                        } else if e.keystroke.key == "enter" && e.keystroke.modifiers.shift {
                            cx.stop_propagation();
                            this.step_grid_find(false, cx);
                        }
                    }))
                    .child(div().text_size(px(12.)).text_color(p.mut_).child("Buscar na grade:"))
                    .child(div().w(px(220.)).child(Input::new(&g.find_input).small()))
                    .child(
                        div()
                            .min_w(px(60.))
                            .font_family(Palette::mono(cx))
                            .text_size(px(12.))
                            .text_color(p.mut_)
                            .child(find_label),
                    )
                    .child(
                        button("find-prev", p)
                            .py(px(2.))
                            .px(px(6.))
                            .text_size(px(12.))
                            .on_click(cx.listener(|this, _, _, cx| this.step_grid_find(false, cx)))
                            .child("↑"),
                    )
                    .child(
                        button("find-next", p)
                            .py(px(2.))
                            .px(px(6.))
                            .text_size(px(12.))
                            .on_click(cx.listener(|this, _, _, cx| this.step_grid_find(true, cx)))
                            .child("↓"),
                    )
                    .child(
                        button("find-close", p)
                            .py(px(2.))
                            .px(px(6.))
                            .text_size(px(12.))
                            .on_click(cx.listener(|this, _, window, cx| this.close_grid_find(window, cx)))
                            .child("×"),
                    ),
            );
        }

        Some(container.into_any_element())
    }

    /// Barra de status na base da grade: colunas ocultas/fixadas e resumo estatístico da seleção.
    pub(super) fn grid_statusbar(&self, g: &GridOutput, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let grid = g.table.read(cx).delegate();
        let hidden = grid.hidden_count();
        let pinned = grid.pinned_count();
        let summary = grid.selection_summary_text();
        if hidden == 0 && pinned == 0 && summary.is_none() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap_3()
                .px_3()
                .py(px(4.))
                .bg(p.bg2)
                .border_t_1()
                .border_color(p.line)
                .text_size(px(12.))
                .text_color(p.mut_)
                .when(hidden > 0, |d| {
                    d.child(
                        button("status-show-cols", p)
                            .py(px(1.))
                            .px(px(6.))
                            .text_size(px(11.5))
                            .on_click(cx.listener(|this, _, _, cx| this.show_all_columns(cx)))
                            .child(format!("{hidden} coluna(s) oculta(s) · Mostrar")),
                    )
                })
                .when(pinned > 0, |d| {
                    d.child(
                        button("status-unpin-cols", p)
                            .py(px(1.))
                            .px(px(6.))
                            .text_size(px(11.5))
                            .on_click(cx.listener(|this, _, _, cx| this.unpin_all_columns(cx)))
                            .child(format!("{pinned} fixada(s) · Desafixar")),
                    )
                })
                .child(div().flex_1())
                .when_some(summary, |d, text| {
                    d.child(div().font_family(Palette::mono(cx)).text_size(px(12.)).text_color(p.fg).child(text))
                })
                .into_any_element(),
        )
    }
}

fn snapshot_column_filters(grid: &ResultGrid) -> Vec<(String, FilterOp, String, String)> {
    let names = grid.column_names();
    grid.column_filters()
        .iter()
        .filter_map(|f| Some((names.get(f.col)?.clone(), f.op, f.value.clone(), f.value_end.clone())))
        .collect()
}

fn snapshot_value_filters(grid: &ResultGrid) -> Vec<(String, Option<String>, bool)> {
    let names = grid.column_names();
    grid.value_filters().iter().filter_map(|f| Some((names.get(f.col)?.clone(), f.value.clone(), f.exclude))).collect()
}

pub(super) fn restore_pending_grid_state(
    grid: &mut ResultGrid,
    pending: PendingGridState,
) -> (String, String, &'static str) {
    let names = grid.column_names().to_vec();
    let col_idx = |name: &str| names.iter().position(|n| n == name);
    let col_filters: Vec<ColumnFilter> = pending
        .column_filters
        .into_iter()
        .filter_map(|(name, op, value, value_end)| Some(ColumnFilter { col: col_idx(&name)?, op, value, value_end }))
        .collect();
    let val_filters: Vec<ValueFilter> = pending
        .value_filters
        .into_iter()
        .filter_map(|(name, value, exclude)| Some(ValueFilter { col: col_idx(&name)?, value, exclude }))
        .collect();
    let sort = pending.sort.and_then(|(name, asc)| Some((col_idx(&name)?, asc)));
    grid.restore_server_state(col_filters, val_filters, sort);
    (pending.base_sql, pending.base_source, pending.reason)
}

/// O SQL com os marcadores reescrito com os mesmos filtros e ordenação do servidor (o que vai ao
/// histórico e ao editor). Se a reescrita não couber no texto, fica o texto de antes.
fn rewrite_source(base_source: &str, predicates: &[String], sort: Option<(&str, bool)>) -> String {
    apply_grid_clauses(base_source, predicates, sort).unwrap_or_else(|| base_source.to_string())
}

pub(super) fn load_table_widths(grid: &mut ResultGrid, editable: Option<(&str, &str)>) {
    let target = editable.map(|(d, t)| (d.to_string(), t.to_string())).or_else(|| {
        let tables = grid.source_tables();
        (tables.len() == 1).then(|| tables.into_iter().next()).flatten()
    });
    let Some((db, table)) = target else { return };
    let key = state_file::grid_table_key(&db, &table);
    let widths =
        state_file::path().map(|p| state_file::table_column_widths(&state_file::load(&p), &key)).unwrap_or_default();
    grid.set_table_widths(Some(key), widths);
}
