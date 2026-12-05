//! Painel lateral para inspecionar (e editar) células grandes de texto ou JSON.
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, Focusable as _, FontWeight, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px, relative,
};
use mygui_core::cell::{PRETTY_LIMIT, format_bytes, looks_like_json, minify_json, pretty_json, validate_json};

use super::Tab;
use crate::grid::{CellInfo, Target};
use crate::theme::Palette;
use crate::widgets::{button, primary};

pub(super) struct CellInspector {
    target: Target,
    column: SharedString,
    row_label: SharedString,
    raw: Option<String>,
    is_json: bool,
    pretty: bool,
    wrap: bool,
    too_large: bool,
    force_format: bool,
    editable: bool,
    nullable: bool,
    /// Tipo `JSON` no servidor: só então o valor editado precisa ser JSON válido.
    json_column: bool,
    editing: bool,
    error: Option<SharedString>,
    editor: Entity<EditorState>,
}

fn build_editor(
    text: String,
    json_highlight: bool,
    wrap: bool,
    window: &mut Window,
    cx: &mut Context<Tab>,
) -> Entity<EditorState> {
    cx.new(|cx| {
        let state = EditorState::new(window, cx).line_number(true).searchable(true).soft_wrap(wrap).default_value(text);
        if json_highlight { state.language("json").folding(true) } else { state }
    })
}

fn inspector_from_info(
    target: Target,
    info: CellInfo,
    edit: bool,
    force_format: bool,
    window: &mut Window,
    cx: &mut Context<Tab>,
) -> CellInspector {
    let raw = info.value;
    let text = raw.as_deref().unwrap_or("");
    let too_large = text.len() > PRETTY_LIMIT && !force_format;
    let formatted = (!too_large).then(|| pretty_json(text)).flatten();
    let is_json = formatted.is_some() || looks_like_json(text);
    let pretty = formatted.is_some();
    let wrap = !pretty;
    let display = formatted.unwrap_or_else(|| text.to_string());
    let editor = build_editor(display, is_json && pretty && !too_large, wrap, window, cx);
    let editing = edit && info.editable;
    if editing {
        editor.update(cx, |e, cx| e.focus(window, cx));
    }
    CellInspector {
        target,
        column: info.column.into(),
        row_label: info.row_label.into(),
        raw,
        is_json,
        pretty,
        wrap,
        too_large,
        force_format,
        editable: info.editable,
        nullable: info.nullable,
        json_column: info.json,
        editing,
        error: None,
        editor,
    }
}

impl Tab {
    pub fn inspect_cell(&mut self, target: Target, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.grid().cloned() else { return };
        let Some(info) = table.read(cx).delegate().cell_info(target) else { return };
        // O painel segue o cursor da grade (`sync_inspector`): sem mover o cursor, o quadro
        // seguinte devolveria o painel à célula antiga.
        table.update(cx, |t, _| t.delegate_mut().set_current(target));
        self.inspector = Some(inspector_from_info(target, info, edit, false, window, cx));
        cx.notify();
    }

    pub fn toggle_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.grid() else { return };
        if !table.focus_handle(cx).is_focused(window) {
            return;
        }
        let Some(current) = table.read(cx).delegate().current_target() else { return };
        if self.inspector.as_ref().is_some_and(|ins| ins.target == current) {
            self.inspector = None;
            cx.notify();
        } else {
            self.inspect_cell(current, false, window, cx);
        }
    }

    pub fn close_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(ins) = &self.inspector else { return false };
        if ins.editing {
            let target = ins.target;
            if self.grid().and_then(|t| t.read(cx).delegate().cell_info(target)).is_some() {
                self.inspect_cell(target, false, window, cx);
            } else {
                self.inspector = None;
                cx.notify();
            }
        } else {
            self.inspector = None;
            if let Some(table) = self.grid() {
                window.focus(&table.focus_handle(cx), cx);
            }
            cx.notify();
        }
        true
    }

    /// Atualiza ou fecha o painel quando linhas são excluídas da grade ao salvar.
    pub(super) fn adjust_inspector_after_delete(
        &mut self,
        gone: &std::collections::BTreeSet<usize>,
        table: &Entity<gpui_kit::component::table::TableState<crate::grid::ResultGrid>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ins) = &mut self.inspector else { return };
        let delegate = table.read(cx).delegate();
        let Some(next) = crate::grid::remap_target(ins.target, gone, delegate.total_rows()) else {
            self.inspector = None;
            return;
        };
        if next != ins.target {
            if ins.editing {
                ins.target = next;
                if let Target::Row(row, _) = next {
                    ins.row_label = format!("Linha {}", row + 1).into();
                }
            } else if let Some(info) = delegate.cell_info(next) {
                self.inspector = Some(inspector_from_info(next, info, false, false, window, cx));
            } else {
                self.inspector = None;
            }
        }
    }

    /// Mantém o painel sincronizado ao navegar por outras células da grade (quando não está editando).
    pub(super) fn sync_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ins) = &self.inspector else { return };
        let Some(table) = self.grid() else {
            self.inspector = None;
            return;
        };
        let delegate = table.read(cx).delegate();
        if delegate.cell_info(ins.target).is_none() {
            self.inspector = None;
            return;
        }
        if ins.editing {
            return;
        }
        let Some(current) = delegate.current_target() else { return };
        let Some(info) = delegate.cell_info(current) else {
            self.inspector = None;
            return;
        };
        if current != ins.target || info.value != ins.raw || info.editable != ins.editable {
            self.inspector = Some(inspector_from_info(current, info, false, false, window, cx));
        }
    }

    fn toggle_pretty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ins) = self.inspector.as_mut() else { return };
        if ins.editing || !ins.is_json {
            return;
        }
        let raw_text = ins.raw.as_deref().unwrap_or("");
        let mut next_pretty = !ins.pretty;
        let mut display = raw_text.to_string();
        if next_pretty {
            // acima do limite só formata se a pessoa pediu ("Formatar mesmo assim"); JSON
            // inválido continua como veio e o botão não vira "Formatado"
            let allowed = raw_text.len() <= PRETTY_LIMIT || ins.force_format;
            match pretty_json(raw_text).filter(|_| allowed) {
                Some(text) => display = text,
                None => next_pretty = false,
            }
        }
        let highlight = next_pretty && (!ins.too_large || ins.force_format);
        ins.pretty = next_pretty;
        ins.wrap = !next_pretty;
        ins.editor = build_editor(display, highlight, ins.wrap, window, cx);
        cx.notify();
    }

    fn force_format_large(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ins) = self.inspector.as_ref() else { return };
        let target = ins.target;
        let Some(info) = self.grid().and_then(|t| t.read(cx).delegate().cell_info(target)) else { return };
        self.inspector = Some(inspector_from_info(target, info, false, true, window, cx));
        cx.notify();
    }

    fn toggle_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ins) = self.inspector.as_mut() else { return };
        ins.wrap = !ins.wrap;
        let wrap = ins.wrap;
        ins.editor.update(cx, |e, cx| e.set_soft_wrap(wrap, window, cx));
        cx.notify();
    }

    fn copy_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ins) = &self.inspector else { return };
        let text =
            if ins.raw.is_none() && !ins.editing { String::new() } else { ins.editor.read(cx).value().to_string() };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.toast("Copiado", window, cx);
    }

    fn start_inspector_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ins) = self.inspector.as_mut() else { return };
        if !ins.editable {
            return;
        }
        ins.editing = true;
        ins.error = None;
        ins.editor.update(cx, |e, cx| e.focus(window, cx));
        cx.notify();
    }

    fn format_editing_json(&mut self, minify: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ins) = self.inspector.as_mut() else { return };
        let current = ins.editor.read(cx).value().to_string();
        let next = if minify {
            minify_json(&current)
        } else {
            serde_json::from_str::<serde_json::Value>(&current)
                .and_then(|v| serde_json::to_string_pretty(&v))
                .map_err(|e| e.to_string())
        };
        match next {
            Ok(text) => {
                ins.error = None;
                ins.editor.update(cx, |e, cx| e.set_value(text, window, cx));
            }
            Err(e) => ins.error = Some(format!("JSON inválido: {e}").into()),
        }
        cx.notify();
    }

    fn apply_inspector_edit(&mut self, value: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ins) = self.inspector.as_mut() else { return };
        let target = ins.target;
        let next = match value {
            Some(_) => {
                let text = ins.editor.read(cx).value().to_string();
                if ins.json_column
                    && let Err(e) = validate_json(&text)
                {
                    ins.error = Some(format!("JSON inválido: {e}").into());
                    cx.notify();
                    return;
                }
                Some(text)
            }
            None => None,
        };
        let Some(table) = self.grid().cloned() else { return };
        let applied = table.update(cx, |t, cx| {
            let applied = t.delegate_mut().apply_panel_value(target, next.clone());
            t.refresh(cx);
            cx.notify();
            applied
        });
        if applied {
            self.inspect_cell(target, false, window, cx);
            self.toast("Alteração aplicada ao rascunho", window, cx);
        } else {
            self.toast("Não foi possível aplicar: a célula não aceita edição agora", window, cx);
        }
    }

    pub(super) fn render_inspector(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ins = self.inspector.as_ref()?;
        let compact = |b: gpui_kit::Stateful<gpui_kit::Div>| b.py(px(2.)).px(px(8.)).text_size(px(12.));
        let active_style = |b: gpui_kit::Stateful<gpui_kit::Div>, on: bool| {
            if on { b.bg(p.acc).text_color(p.accfg).border_color(p.acc) } else { b }
        };
        let summary: SharedString = match &ins.raw {
            Some(s) => format!("{} · {} linha(s)", format_bytes(s.len()), s.lines().count().max(1)).into(),
            None => "NULL".into(),
        };
        let mut actions = div().flex().flex_wrap().items_center().gap(px(4.));
        if !ins.editing {
            if ins.is_json {
                actions = actions.child(
                    active_style(compact(button("ins-pretty", p)), ins.pretty)
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_pretty(window, cx)))
                        .child(if ins.pretty { "Formatado" } else { "Original" }),
                );
            }
            actions = actions
                .child(
                    active_style(compact(button("ins-wrap", p)), ins.wrap)
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_wrap(window, cx)))
                        .child("Quebrar linha"),
                )
                .child(
                    compact(button("ins-copy", p))
                        .on_click(cx.listener(|this, _, window, cx| this.copy_inspector(window, cx)))
                        .child("Copiar"),
                );
            if ins.editable {
                actions = actions.child(
                    compact(button("ins-edit", p))
                        .on_click(cx.listener(|this, _, window, cx| this.start_inspector_edit(window, cx)))
                        .child("Editar"),
                );
            }
        } else {
            if ins.is_json {
                actions = actions
                    .child(
                        compact(button("ins-fmt", p))
                            .on_click(cx.listener(|this, _, window, cx| this.format_editing_json(false, window, cx)))
                            .child("Formatar"),
                    )
                    .child(
                        compact(button("ins-min", p))
                            .on_click(cx.listener(|this, _, window, cx| this.format_editing_json(true, window, cx)))
                            .child("Minificar"),
                    );
            }
            actions = actions
                .child(
                    compact(primary("ins-apply", p))
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.apply_inspector_edit(Some(String::new()), window, cx)
                            }),
                        )
                        .child("Aplicar"),
                )
                .when(ins.nullable, |d| {
                    d.child(
                        compact(button("ins-null", p))
                            .on_click(cx.listener(|this, _, window, cx| this.apply_inspector_edit(None, window, cx)))
                            .child("NULL"),
                    )
                })
                .child(
                    compact(button("ins-cancel", p))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_inspector(window, cx);
                        }))
                        .child("Cancelar"),
                );
        }

        let header = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px_3()
            .py(px(8.))
            .bg(p.bg2)
            .border_b_1()
            .border_color(p.line)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .font_family(Palette::mono(cx))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(13.))
                            .child(ins.column.clone()),
                    )
                    .child(div().text_size(px(12.)).text_color(p.mut_).child(ins.row_label.clone()))
                    .when(ins.is_json, |d| {
                        d.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(p.acc)
                                .text_color(p.acc)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .child("JSON"),
                        )
                    })
                    .child(div().text_size(px(11.5)).text_color(p.mut_).child(summary))
                    .child(div().flex_1())
                    .child(
                        button("ins-close", p)
                            .py(px(1.))
                            .px(px(7.))
                            .text_size(px(13.))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.inspector = None;
                                if let Some(table) = this.grid() {
                                    window.focus(&table.focus_handle(cx), cx);
                                }
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            )
            .child(actions);

        let large_banner = ins.too_large.then(|| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py(px(6.))
                .bg(p.bg3)
                .border_b_1()
                .border_color(p.line)
                .text_size(px(12.))
                .text_color(p.mut_)
                .child("Valor grande (> 512 KB): formatação automática desativada.")
                .when(ins.is_json, |d| {
                    d.child(
                        compact(button("ins-force-fmt", p))
                            .on_click(cx.listener(|this, _, window, cx| this.force_format_large(window, cx)))
                            .child("Formatar mesmo assim"),
                    )
                })
        });

        let error_banner = ins.error.clone().map(|err| {
            div()
                .px_3()
                .py(px(6.))
                .border_l_4()
                .border_color(p.err)
                .bg(p.bg2)
                .text_color(p.err)
                .font_family(Palette::mono(cx))
                .text_size(px(12.))
                .child(err)
        });

        let body = if ins.raw.is_none() && !ins.editing {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.nul)
                .italic()
                .child("NULL")
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .font_family(Palette::mono(cx))
                .text_size(px(13.))
                .line_height(px(19.5))
                .child(Editor::new(&ins.editor).readonly(!ins.editing).h(relative(1.)).bordered(false))
                .into_any_element()
        };

        Some(
            div()
                .flex()
                .flex_col()
                .size_full()
                .bg(p.bg)
                .border_l_1()
                .border_color(p.line)
                .child(header)
                .children(large_banner)
                .children(error_banner)
                .child(body)
                .into_any_element(),
        )
    }
}
