//! Edição pela grade na aba: os botões da barra do resultado (como o `editActions` da v1),
//! gravar em segundo plano, Vertical, exportação e o aviso rápido no rodapé.
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::table::TableState;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use mygui_core::export;
use mygui_db::edit;

use super::GridView;
use super::Tab;
use super::output::{GridOutput, Output};
use crate::grid::{GRID_HEADER, ROW_HEIGHT, ResultGrid, Step, Target};
use crate::theme::Palette;
use crate::widgets::{MenuTrigger, button, primary};

/// Quanto tempo o aviso fica na tela (o `toast` da v1).
const TOAST: Duration = Duration::from_millis(1100);

impl Tab {
    pub fn grid(&self) -> Option<&Entity<TableState<ResultGrid>>> {
        match &self.output {
            Output::Grid(g) => Some(&g.table),
            _ => None,
        }
    }

    /// Há alterações que se perderiam ao trocar o resultado?
    pub fn has_pending_edits(&self, cx: &App) -> bool {
        self.grid().is_some_and(|t| t.read(cx).delegate().edit().pending())
    }

    pub fn toast(&mut self, text: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        self.toast = Some(text.into());
        cx.notify();
        self._toast_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(TOAST).await;
            _ = this.update(cx, |this, cx| {
                this.toast = None;
                cx.notify();
            });
        });
    }

    /// Pergunta antes de jogar fora alterações pendentes (o `confirm` da v1).
    pub(super) fn confirm_discard(
        &mut self,
        then: impl Fn(&mut Tab, &mut Window, &mut Context<Tab>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.grid().is_some_and(|t| t.read(cx).delegate().edit().saving) {
            self.toast("Aguarde a gravação terminar", window, cx);
            return;
        }
        let tab = cx.entity().downgrade();
        let then = std::rc::Rc::new(then);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (tab, then) = (tab.clone(), then.clone());
            alert
                .title("Descartar as alterações pendentes nesta aba?")
                .description(
                    "As células alteradas, as linhas marcadas para excluir e a linha nova ainda não foram gravadas.",
                )
                .ok_text("Descartar")
                .cancel_text("Voltar")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    _ = tab.update(cx, |t, cx| {
                        t.discard_edits(cx);
                        then(t, window, cx);
                    });
                    true
                })
        });
    }

    fn update_grid<R>(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut ResultGrid) -> R) -> Option<R> {
        let table = self.grid()?.clone();
        Some(table.update(cx, |t, cx| {
            let r = f(t.delegate_mut());
            t.refresh(cx);
            cx.notify();
            r
        }))
    }

    pub fn discard_edits(&mut self, cx: &mut Context<Self>) {
        self.update_grid(cx, ResultGrid::discard);
    }

    pub fn begin_edits(&mut self, cx: &mut Context<Self>) {
        if self.grid_protection(cx).is_some() {
            return;
        }
        self.update_grid(cx, ResultGrid::begin_edits);
    }

    /// "＋ Linha" (Alt+Insert): abre a linha nova e busca as colunas da tabela.
    pub fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // abaixo da linha com o cursor, como o `after = r.sel` da v1
        let after = self.grid().and_then(|t| match t.read(cx).delegate().current_target() {
            Some(Target::Row(row, _)) => Some(row),
            _ => None,
        });
        self.add_row_after(after, window, cx);
    }

    /// Onde a grade está agora, para o "← Voltar" devolvê-la depois de uma navegação por FK.
    pub(super) fn grid_view(&self, cx: &App) -> Option<GridView> {
        let table = self.grid()?.read(cx);
        let delegate = table.delegate();
        let top = delegate.source_row_at(table.visible_range().rows().start);
        Some(GridView { top, current: delegate.current_target() })
    }

    /// Devolve à grade nova a rolagem e a célula ativa guardadas (quando as linhas ainda existem).
    pub(super) fn restore_grid_view(&mut self, view: GridView, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        table.update(cx, |t, cx| {
            let grid = t.delegate_mut();
            let current = view.current.and_then(|c| grid.restore_current(c));
            let top = view.top.and_then(|row| grid.reveal_row(row));
            if let Some((row, col)) = current {
                t.set_selected_row(row, cx);
                t.scroll_to_col(col + 1, cx);
            }
            // a rolagem vai para a linha do topo de antes; sem ela, para a célula ativa
            if let Some(row) = top.or(current.map(|(row, _)| row)) {
                t.scroll_to_row(row, cx);
            }
            cx.notify();
        });
    }

    /// Setas, Home/End e PageUp/PageDown com a grade em foco: movem a célula ativa e a tabela
    /// rola até ela (Ctrl+C, Delete e Espaço agem na célula ativa).
    pub(super) fn move_grid_cursor(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        table.update(cx, |t, cx| {
            if let Some((row, col)) = t.delegate_mut().move_current(step) {
                t.set_selected_row(row, cx);
                t.scroll_to_row(row, cx);
                t.scroll_to_col(col + 1, cx);
            }
            cx.notify();
        });
    }

    /// Tab e Shift+Tab na linha nova: próxima célula editável. `false` se a linha nova não tem o
    /// cursor (a tecla segue o caminho normal).
    pub(super) fn tab_in_new_row(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(table) = self.grid().cloned() else { return false };
        if !table.read(cx).delegate().in_new_row() {
            return false;
        }
        table.update(cx, |t, cx| {
            if let Some(col) = t.delegate_mut().tab_new_row(forward, window, cx) {
                t.scroll_to_col(col + 1, cx);
            }
            cx.notify();
        });
        true
    }

    /// Duplo clique na área vazia embaixo das linhas: linha nova no fim. `y` é a altura do clique
    /// dentro da grade.
    pub(super) fn double_click_empty_area(&mut self, y: f32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        let grid = table.read(cx).delegate();
        let rows = grid.rows() + usize::from(grid.edit().new_row.is_some());
        if !grid.can_insert_now() || y <= GRID_HEADER + rows as f32 * ROW_HEIGHT + 2. {
            return;
        }
        let last = grid.last_source_row();
        self.add_row_after(last, window, cx);
    }

    /// Abre a linha nova abaixo de `after` (linha da fonte; `None` = no fim).
    pub fn add_row_after(&mut self, after: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid_protection(cx).is_some() {
            return;
        }
        let Some(table) = self.grid().cloned() else { return };
        let target = table.update(cx, |t, cx| {
            let opened = t.delegate_mut().open_new_row(after);
            t.refresh(cx);
            opened.then(|| t.delegate().edit().editable.insert.clone()).flatten()
        });
        let Some((db, name)) = target else { return };
        let info = self.runner.info().clone();
        let work = cx.background_spawn(async move { edit::insert_fields(&info, &db, &name) });
        self._edit_task = cx.spawn_in(window, async move |_, cx| {
            let fields = work.await;
            _ = table.update_in(cx, |t, window, cx| {
                match fields {
                    Ok(fields) => {
                        let first = t.delegate_mut().set_new_fields(fields);
                        t.refresh(cx);
                        let at = t.delegate().new_pos().unwrap_or_else(|| t.delegate().rows());
                        t.scroll_to_row(at, cx);
                        if let Some(col) = first {
                            t.delegate_mut().start_editor(Target::New(col), window, cx);
                        }
                    }
                    Err(e) => t.delegate_mut().new_row_failed(e.to_string()),
                }
                cx.notify();
            });
        });
    }

    /// "Salvar" (Ctrl+S): a linha nova, ou as alterações e exclusões numa transação.
    pub fn save_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        if let Some(reason) = self.grid_protection(cx) {
            self.edit_failed(&table, reason.into(), cx);
            return;
        }
        let info = self.runner.info().clone();
        let grid = table.read(cx).delegate();
        let state = grid.edit();
        if state.saving {
            return;
        }
        if let Some(new_row) = &state.new_row {
            let (Some(_), Some((db, name))) = (&new_row.fields, state.editable.insert.clone()) else { return };
            let values = grid.new_values();
            self.set_saving(&table, true, cx);
            let work = cx.background_spawn(async move { edit::insert_row(&info, &db, &name, &values) });
            self._edit_task = cx.spawn_in(window, async move |this, cx| {
                let r = work.await;
                _ = this.update_in(cx, |this, window, cx| {
                    this.set_saving(&table, false, cx);
                    match r {
                        Ok(()) => {
                            table.update(cx, |t, _| t.delegate_mut().finish_insert());
                            this.toast("Linha inserida", window, cx);
                            // como a v1 faz ao abrir a tabela: o resultado volta atualizado
                            let sql = this.last_raw.clone();
                            this.execute(sql, false, window, cx);
                        }
                        Err(e) => this.edit_failed(&table, e.to_string(), cx),
                    }
                });
            });
            return;
        }
        let (Some(edit_table), changes) = (state.editable.table.clone(), grid.changes()) else { return };
        if changes.is_empty() {
            return;
        }
        let columns = grid.column_names().to_vec();
        let (rows, changes): (Vec<usize>, Vec<_>) = changes.into_iter().unzip();
        self.set_saving(&table, true, cx);
        let work = cx.background_spawn(async move { edit::apply_changes(&info, &edit_table, &columns, &changes) });
        self._edit_task = cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.set_saving(&table, false, cx);
                match r {
                    Ok(saved) => {
                        let count = (rows.len(), saved.iter().filter(|r| r.is_none()).count());
                        let gone = table.update(cx, |t, cx| {
                            let gone = t.delegate_mut().apply_saved(&rows, saved);
                            t.refresh(cx);
                            gone
                        });
                        if !gone.is_empty() {
                            this.adjust_inspector_after_delete(&gone, &table, window, cx);
                        }
                        let text = match count {
                            (_, 0) => "Alterações salvas".to_string(),
                            (n, d) if n == d => format!("{d} linha(s) excluída(s)"),
                            (_, d) => format!("Alterações salvas · {d} linha(s) excluída(s)"),
                        };
                        this.toast(text, window, cx);
                    }
                    Err(e) => this.edit_failed(&table, e.to_string(), cx),
                }
            });
        });
    }

    fn set_saving(&mut self, table: &Entity<TableState<ResultGrid>>, saving: bool, cx: &mut Context<Self>) {
        table.update(cx, |t, cx| {
            let state = &mut t.delegate_mut().edit_mut();
            state.saving = saving;
            if saving {
                // o editor fecha antes: o texto digitado já está no rascunho
                state.close_editor();
                state.error = None;
            }
            cx.notify();
        });
    }

    fn edit_failed(&mut self, table: &Entity<TableState<ResultGrid>>, error: String, cx: &mut Context<Self>) {
        table.update(cx, |t, cx| {
            t.delegate_mut().edit_mut().error = Some(error.into());
            cx.notify();
        });
    }

    /// "Copiar SQL": os UPDATE e DELETE que o Salvar vai rodar.
    pub fn copy_edit_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.grid() else { return };
        let grid = table.read(cx).delegate();
        let Some(edit_table) = &grid.edit().editable.table else { return };
        let changes: Vec<_> = grid.changes().into_iter().map(|(_, c)| c).collect();
        match edit_table.preview(grid.column_names(), &changes) {
            Ok(sql) if !sql.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(sql));
                self.toast("Copiado", window, cx);
            }
            Ok(_) => {}
            Err(e) => self.toast(e.to_string(), window, cx),
        }
    }

    pub fn toggle_vertical(&mut self, cx: &mut Context<Self>) {
        self.update_grid(cx, |g| {
            if g.edit().new_row.is_none() {
                g.vertical = !g.vertical;
            }
        });
    }

    pub fn export_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.export_as(export::Format::Csv, window, cx);
    }

    fn export_as(&mut self, format: export::Format, window: &mut Window, cx: &mut Context<Self>) {
        if self.export_task.is_some() {
            self.toast("Aguarde a exportação terminar", window, cx);
            return;
        }
        let Some(table) = self.grid() else { return };
        let snapshot = table.read(cx).delegate().export_snapshot();
        let dir = downloads_dir();
        let filename = format!("resultado.{}", format.extension());
        let path = cx.prompt_for_new_path(&dir, Some(&filename));
        self.export_task = Some(cx.spawn_in(window, async move |this, cx| {
            let message = match path.await {
                Ok(Ok(Some(path))) => {
                    cx.background_spawn(async move {
                        let result = (|| -> std::io::Result<()> {
                            let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(".".as_ref());
                            let mut file = tempfile::NamedTempFile::new_in(dir)?;
                            file.write_all(snapshot.render(format).as_bytes())?;
                            file.persist(&path)?;
                            Ok(())
                        })();
                        Some(match result {
                            Ok(()) => format!("Resultado salvo em {}", path.display()),
                            Err(e) => format!("Não foi possível salvar o resultado: {e}"),
                        })
                    })
                    .await
                }
                Ok(Ok(None)) => None,
                Ok(Err(e)) => Some(format!("Não foi possível escolher o destino: {e}")),
                Err(_) => None,
            };
            _ = this.update_in(cx, |this, window, cx| {
                this.export_task = None;
                if let Some(message) = message {
                    this.toast(message, window, cx);
                }
            });
        }));
    }

    /// "Copiar como" (#32): as linhas mostradas em `format` para a área de transferência. O
    /// `INSERT` usa a tabela do resultado quando se sabe qual é (senão `tabela`).
    pub fn copy_as(&mut self, format: export::Format, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.grid() else { return };
        let text = table.read(cx).delegate().export_snapshot().render(format);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast(format!("Copiado como {}", format.label()), window, cx);
    }

    pub fn copy_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.grid().and_then(|t| t.read(cx).delegate().current_text());
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.toast("Copiado", window, cx);
        }
    }

    pub fn delete_row(&mut self, cx: &mut Context<Self>) {
        if self.grid_protection(cx).is_some() {
            return;
        }
        self.update_grid(cx, ResultGrid::delete_current);
    }

    /// Botões à direita na barra do resultado, como o `editActions` da v1.
    pub(super) fn edit_actions(&self, g: &GridOutput, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        // os botões de índice usam `cx.listener`: montam-se antes de emprestar a grade
        let index_buttons = self.active_index_target().cloned().map(|t| self.index_buttons(&t, p, cx));
        let grid = g.table.read(cx).delegate();
        let state = grid.edit();
        let compact = |b: gpui_kit::Stateful<gpui_kit::Div>| b.py(px(3.)).px(px(10.)).text_size(px(13.));
        let disabled = |b: gpui_kit::Stateful<gpui_kit::Div>, off: bool| {
            if off { b.opacity(0.5).cursor_default() } else { b }
        };
        let mut row = div().flex().flex_none().items_center().gap(px(4.));
        if let Some(new_row) = &state.new_row {
            let loading = new_row.fields.is_none();
            let label = if loading {
                "Carregando…"
            } else if state.saving {
                "Salvando…"
            } else {
                "Salvar"
            };
            row = row
                .child(
                    disabled(compact(primary("save", p)), loading || state.saving)
                        .child(label)
                        .when(!loading && !state.saving, |b| {
                            b.on_click(cx.listener(|this, _, window, cx| this.save_edits(window, cx)))
                        }),
                )
                .child(
                    compact(button("discard", p))
                        .when(!state.saving, |b| b.on_click(cx.listener(|this, _, _, cx| this.discard_edits(cx))))
                        .child("Descartar"),
                );
        } else if let Some(drafts) = &state.drafts {
            let count = state.change_count();
            let off = count == 0 || state.saving;
            let label = if state.saving {
                "Salvando…".to_string()
            } else if count > 0 {
                format!("Salvar ({count})")
            } else {
                "Salvar".into()
            };
            let has_changes = !drafts.is_empty() || !state.deleted.is_empty();
            row = row
                .child(
                    disabled(compact(primary("save", p)), off)
                        .child(label)
                        .when(!off, |b| b.on_click(cx.listener(|this, _, window, cx| this.save_edits(window, cx)))),
                )
                .child(
                    disabled(compact(button("copy-sql", p)), off)
                        .child("Copiar SQL")
                        .when(!off, |b| b.on_click(cx.listener(|this, _, window, cx| this.copy_edit_sql(window, cx)))),
                )
                .child(
                    compact(button("discard", p))
                        .when(!state.saving, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                if has_changes {
                                    this.confirm_discard(|_, _, _| {}, window, cx);
                                } else {
                                    this.discard_edits(cx);
                                }
                            }))
                        })
                        .child(if has_changes { "Descartar" } else { "Sair da edição" }),
                );
        } else if let Some(buttons) = index_buttons {
            row = row.children(buttons);
        } else {
            if state.editable.insert.is_some() {
                row = row.child(
                    compact(button("insert", p))
                        .on_click(cx.listener(|this, _, window, cx| this.add_row(window, cx)))
                        .child("＋ Linha"),
                );
            }
            if state.editable.table.is_some() {
                row = row.child(
                    disabled(compact(button("edit", p)), grid.vertical)
                        .when(!grid.vertical, |b| b.on_click(cx.listener(|this, _, _, cx| this.begin_edits(cx))))
                        .child("Editar dados"),
                );
            } else if let Some(reason) = state.editable.reason.clone() {
                let label = if state.editable.insert.is_some() { "Edição indisponível" } else { "Somente leitura" };
                row = row.child(
                    compact(button("edit-info", p))
                        .text_color(p.mut_)
                        .on_click(cx.listener(move |this, _, window, cx| this.toast(reason.clone(), window, cx)))
                        .child(label),
                );
            }
        }
        let vertical = grid.vertical;
        let (acc, accfg) = (p.acc, p.accfg);
        row.child(
            disabled(compact(button("vert", p)), state.new_row.is_some())
                .when(vertical, |b| b.bg(acc).text_color(accfg).border_color(acc))
                .when(state.new_row.is_none(), |b| b.on_click(cx.listener(|this, _, _, cx| this.toggle_vertical(cx))))
                .child("Vertical"),
        )
        .child(self.format_menu(compact(button("export-as", p)).child("Exportar ▾"), Self::export_as, cx))
        .child(self.format_menu(compact(button("copy-as", p)).child("Copiar como ▾"), Self::copy_as, cx))
        .into_any_element()
    }

    fn format_menu(
        &self,
        base: gpui_kit::Stateful<gpui_kit::Div>,
        action: fn(&mut Self, export::Format, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab = cx.entity().downgrade();
        MenuTrigger::new(base).dropdown_menu(move |menu, _, _| {
            export::Format::ALL.iter().fold(menu, |menu, &format| {
                let tab = tab.clone();
                menu.item(PopupMenuItem::new(format.label()).on_click(move |_, window: &mut Window, cx: &mut App| {
                    _ = tab.update(cx, |t, cx| action(t, format, window, cx));
                }))
            })
        })
    }

    /// Erro ao gravar, abaixo da barra (o `.err` da v1).
    pub(super) fn edit_notice(&self, g: &GridOutput, p: &Palette, cx: &App) -> Option<AnyElement> {
        let error = g.table.read(cx).delegate().edit().error.clone()?;
        Some(
            div()
                .mx_3()
                .my_2()
                .px(px(14.))
                .py(px(8.))
                .border_l_4()
                .border_color(p.err)
                .bg(p.bg2)
                .text_color(p.err)
                .font_family(Palette::mono(cx))
                .text_size(px(13.))
                .child(error)
                .into_any_element(),
        )
    }

    /// Modo Vertical: um bloco por registro, nome à esquerda; clique no valor copia (até 100,
    /// como a v1).
    pub(super) fn vertical_view(&self, g: &GridOutput, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let grid = g.table.read(cx).delegate();
        if !grid.vertical {
            return None;
        }
        let total = grid.matching();
        let records = grid.records(100);
        let list: Vec<AnyElement> = records
            .into_iter()
            .enumerate()
            .map(|(i, (_, fields))| {
                let rows: Vec<AnyElement> = fields
                    .into_iter()
                    .enumerate()
                    .map(|(j, field)| self.kv_row(("kv", i * 4096 + j), field, 200., p, cx))
                    .collect();
                div()
                    .m_3()
                    .border_1()
                    .border_color(p.line)
                    .rounded(px(8.))
                    .overflow_hidden()
                    .child(
                        div()
                            .px_3()
                            .py(px(5.))
                            .bg(p.bg3)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(format!("Linha {}", i + 1)),
                    )
                    .children(rows)
                    .into_any_element()
            })
            .collect();
        let more = (total > 100).then(|| {
            div()
                .p(px(28.))
                .flex()
                .justify_center()
                .text_color(p.mut_)
                .child(format!("Mostrando 100 de {total} registros (use o filtro para reduzir)."))
        });
        Some(
            div()
                .id("vertical")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(list)
                .children(more)
                .into_any_element(),
        )
    }

    /// O aviso no rodapé: pílula com as cores invertidas.
    pub(super) fn render_toast(&self, p: &Palette) -> Option<AnyElement> {
        let text = self.toast.clone()?;
        Some(
            div()
                .absolute()
                .bottom(px(18.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(14.))
                        .py(px(6.))
                        .rounded(px(20.))
                        .bg(p.fg.opacity(0.92))
                        .text_color(p.bg)
                        .text_size(px(13.))
                        .child(text),
                )
                .into_any_element(),
        )
    }
}

/// Pasta sugerida para exportações: Downloads, se existir; senão a pasta pessoal.
pub(crate) fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let home = home.unwrap_or_else(|| PathBuf::from("."));
    ["Downloads", "Transferências"].iter().map(|d| home.join(d)).find(|d| d.is_dir()).unwrap_or(home)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Connection;
    use gpui_kit::{TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn export_can_be_retried_after_cancelling_the_save_dialog(cx: &mut TestAppContext) {
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@localhost").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| {
                    let mut tab = Tab::new("SELECT 1", &connection, window, cx);
                    tab.show_synthetic(2, 2, window, cx);
                    tab
                })
            })
            .unwrap()
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resultado.json");
        std::fs::write(&path, "arquivo anterior").unwrap();

        let export = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                tab.update(cx, |tab, cx| tab.export_as(export::Format::Json, window, cx));
            })
            .unwrap();
        };
        export(cx);
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "arquivo anterior");

        export(cx);
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        let text = std::fs::read_to_string(&path).unwrap();
        let rows: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(text.contains("nome_0_1"));
    }
}
