//! O que aparece abaixo do editor: mensagem, erro, grade ou plano, com a barra `.bh` da v1.
use std::time::Instant;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::table::{DataTable, TableState};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AnyElement, App, Div, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled, div, px};

use crate::grid::{ROW_HEIGHT, ResultGrid};
use crate::plan_view::PlanView;
use crate::theme::Palette;

pub struct GridOutput {
    pub table: Entity<TableState<ResultGrid>>,
    pub filter: Entity<InputState>,
    pub sql: SharedString,
    pub count: SharedString,
    /// "cortado no máximo de linhas", em destaque.
    pub warn: Option<SharedString>,
}

pub enum Output {
    Empty,
    Running(Instant),
    Error(SharedString),
    Done { sql: SharedString, meta: SharedString },
    Grid(GridOutput),
    Plan(Entity<PlanView>),
}

/// Barra do resultado: o SQL (cortado), a contagem e o que mais vier à direita.
pub fn result_bar(sql: &SharedString, p: &Palette, cx: &App) -> Div {
    div().flex().flex_none().items_center().gap_2().px_3().py(px(6.)).bg(p.bg2).border_b_1().border_color(p.line).child(
        div()
            .max_w(px(420.))
            .min_w_0()
            .truncate()
            .font_family(Palette::mono(cx))
            .text_size(px(13.))
            .text_color(p.mut_)
            .child(sql.clone()),
    )
}

impl Output {
    /// `back`: o botão "← Voltar" depois de seguir uma FK, na barra do resultado.
    pub fn render(&self, back: Option<AnyElement>, p: &Palette, cx: &App) -> AnyElement {
        let message = |text: SharedString| div().p(px(28.)).flex().justify_center().text_color(p.mut_).child(text);
        match self {
            Output::Empty => message(
                "Ctrl+Enter executa a instrução sob o cursor (ou a seleção) · Ctrl+E mostra o plano de execução".into(),
            )
            .into_any_element(),
            Output::Running(t) => {
                message(format!("Executando… {:.1} s (Esc cancela)", t.elapsed().as_secs_f32()).into())
                    .into_any_element()
            }
            Output::Error(e) => div()
                .m_3()
                .px(px(14.))
                .py(px(10.))
                .border_l_4()
                .border_color(p.err)
                .bg(p.bg2)
                .text_color(p.err)
                .font_family(Palette::mono(cx))
                .text_size(px(13.))
                .child(e.clone())
                .into_any_element(),
            Output::Done { sql, meta } => result_bar(sql, p, cx)
                .child(div().text_size(px(12.5)).text_color(p.ok).child(meta.clone()))
                .into_any_element(),
            Output::Grid(g) => div()
                .flex()
                .flex_col()
                .size_full()
                .child(
                    result_bar(&g.sql, p, cx)
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .text_size(px(12.5))
                                .text_color(p.mut_)
                                .child(g.count.clone())
                                .when_some(g.warn.clone(), |d, w| {
                                    d.child(" · ")
                                        .child(div().font_weight(FontWeight::BOLD).text_color(p.warn).child(w))
                                }),
                        )
                        .child(div().w(px(170.)).child(Input::new(&g.filter).small()))
                        .children(back),
                )
                .child(
                    div().flex_1().min_h_0().font_family(Palette::mono(cx)).text_size(px(13.)).child(
                        DataTable::new(&g.table)
                            .stripe(true)
                            .bordered(false)
                            .with_size(Size::Size(px(ROW_HEIGHT)))
                            .header_row_height(px(30.)),
                    ),
                )
                .into_any_element(),
            Output::Plan(view) => view.clone().into_any_element(),
        }
    }
}
