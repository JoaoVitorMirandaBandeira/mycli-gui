//! O registro inteiro (#73): o painel que abre ao clicar no número da linha ("Registro (clique no
//! valor para copiar)" da v1) e as linhas campo → valor que ele divide com a visão Vertical,
//! cada uma com o ↗ das colunas de FK.
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, ClipboardItem, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement,
    StatefulInteractiveElement as _, Styled, div, px,
};

use super::Tab;
use crate::grid::{RecordField, hover_chip};
use crate::theme::Palette;
use crate::widgets::button;

impl Tab {
    /// Clique no número da linha: o painel mostra o registro dessa linha (e fecha o da célula).
    pub fn open_record(&mut self, source_row: usize, cx: &mut Context<Self>) {
        self.inspector = None;
        self.record = Some(source_row);
        cx.notify();
    }

    pub fn close_record(&mut self, cx: &mut Context<Self>) {
        if self.record.take().is_some() {
            cx.notify();
        }
    }

    /// O registro aberto saiu da grade (filtro, exclusão, outra consulta): fecha o painel.
    pub(super) fn sync_record(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.record else { return };
        let shown = self.grid().is_some_and(|t| {
            let grid = t.read(cx).delegate();
            !grid.vertical && grid.record(row).is_some()
        });
        if !shown {
            self.record = None;
        }
    }

    /// Uma linha "campo → valor": clique copia o valor; o ↗ abre o registro apontado pela FK
    /// (Ctrl+clique, em aba nova). `name_w` é a largura da coluna dos nomes.
    pub(super) fn kv_row(
        &self,
        id: (&'static str, usize),
        field: RecordField,
        name_w: f32,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RecordField { name, value, fk } = field;
        let text = value.clone().unwrap_or_default();
        let group = "kv-row";
        div()
            .id(id)
            .group(group)
            .flex()
            .font_family(Palette::mono(cx))
            .text_size(px(13.))
            .hover(|s| s.bg(p.bg3))
            .cursor(gpui_kit::CursorStyle::DragCopy)
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                this.toast("Copiado", window, cx);
            }))
            .child(
                div()
                    .w(px(name_w))
                    .flex_none()
                    .px_3()
                    .py(px(2.))
                    .flex()
                    .justify_end()
                    .text_color(p.acc)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
            .child(match value {
                Some(v) => div().flex_1().min_w_0().px_3().py(px(2.)).child(v),
                None => div().flex_1().px_3().py(px(2.)).text_color(p.nul).italic().child("NULL"),
            })
            .when_some(fk, |row, (sql, _title)| {
                row.child(hover_chip((id.0, id.1 + 1_000_000), group, "↗", p).on_click(cx.listener(
                    move |this, e: &gpui_kit::ClickEvent, window, cx| {
                        cx.stop_propagation();
                        let new_tab = e.modifiers().control || e.modifiers().platform;
                        this.follow(sql.clone(), new_tab, window, cx);
                    },
                )))
            })
            .into_any_element()
    }

    /// O painel do registro, no lugar do painel da célula.
    pub(super) fn render_record(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.record?;
        let table = self.grid()?;
        let grid = table.read(cx).delegate();
        let fields = grid.record(row)?;
        let label = grid.display_index(row).map_or(0, |d| d + 1);
        let rows: Vec<AnyElement> =
            fields.into_iter().enumerate().map(|(j, field)| self.kv_row(("rec-kv", j), field, 130., p, cx)).collect();
        Some(
            div()
                .size_full()
                .flex()
                .flex_col()
                .bg(p.bg)
                .border_l_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py(px(6.))
                        .bg(p.bg2)
                        .border_b_1()
                        .border_color(p.line)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("Registro · linha {label}")),
                        )
                        .child(div().text_size(px(12.)).text_color(p.mut_).child("clique no valor para copiar"))
                        .child(
                            button("rec-close", p)
                                .px(px(8.))
                                .py(px(1.))
                                .on_click(cx.listener(|this, _, _, cx| this.close_record(cx)))
                                .child("×"),
                        ),
                )
                .child(div().id("rec-body").flex_1().min_h_0().overflow_y_scroll().children(rows))
                .into_any_element(),
        )
    }
}
