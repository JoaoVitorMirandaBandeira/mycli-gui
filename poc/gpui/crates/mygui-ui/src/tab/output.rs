//! O que aparece abaixo do editor: mensagem, erro, grade ou plano, com a barra `.bh` da v1.
//! Os botões de edição vêm da aba (`Extras`).
use std::time::Instant;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::table::{DataTable, TableState};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Div, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled, div, px, relative,
};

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

/// O que a aba acrescenta ao resultado.
#[derive(Default)]
pub struct Extras {
    /// "← Voltar", depois de seguir uma FK.
    pub back: Option<AnyElement>,
    /// Botões de edição, Vertical e CSV (à direita na barra).
    pub actions: Option<AnyElement>,
    /// Aviso abaixo da barra (erro ao gravar).
    pub notice: Option<AnyElement>,
    /// No lugar da grade (o modo Vertical).
    pub body: Option<AnyElement>,
    /// Painel lateral à direita da grade (inspeção de célula).
    pub side: Option<AnyElement>,
}

pub enum Output {
    Empty,
    /// `step`: (instrução atual, total) quando é um script.
    Running {
        started: Instant,
        cancelling: bool,
        step: Option<(usize, usize)>,
    },
    Cancelled {
        sql: SharedString,
        meta: SharedString,
    },
    Error(SharedString),
    Done {
        sql: SharedString,
        meta: SharedString,
    },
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
    pub fn render(&self, extras: Extras, p: &Palette, cx: &App) -> AnyElement {
        let message = |text: SharedString| div().p(px(28.)).text_center().text_color(p.mut_).child(text);
        match self {
            Output::Empty => message(
                "Ctrl+Enter executa a instrução sob o cursor (ou a seleção) · Ctrl+Shift+Enter executa o script · Ctrl+E mostra o plano de execução".into(),
            )
            .into_any_element(),
            Output::Running { started, cancelling, step } => {
                let secs = started.elapsed().as_secs_f32();
                let of = step.map(|(n, total)| format!(" comando {n} de {total}")).unwrap_or_default();
                let text = if *cancelling {
                    format!("Cancelando{of}… {secs:.1} s")
                } else {
                    format!("Executando{of}… {secs:.1} s (Esc cancela)")
                };
                message(text.into()).into_any_element()
            }
            Output::Cancelled { sql, meta } => result_bar(sql, p, cx)
                .child(div().text_size(px(12.5)).text_color(p.warn).child(meta.clone()))
                .into_any_element(),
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
                    div()
                        .flex()
                        .flex_none()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py(px(6.))
                        .bg(p.bg2)
                        .border_b_1()
                        .border_color(p.line)
                        .children(extras.back)
                        .child(
                            div()
                                .max_w(relative(0.45))
                                .min_w_0()
                                .truncate()
                                .font_family(Palette::mono(cx))
                                .text_size(px(13.))
                                .text_color(p.mut_)
                                .child(g.sql.clone()),
                        )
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
                        .child(div().flex_1())
                        .child(div().w(px(170.)).flex_none().child(Input::new(&g.filter).small()))
                        .children(extras.actions),
                )
                .children(extras.notice)
                .child(match extras.body {
                    Some(body) => body,
                    None => {
                        let grid_div = div().size_full().font_family(Palette::mono(cx)).text_size(px(13.)).child(
                            DataTable::new(&g.table)
                                .stripe(true)
                                .bordered(false)
                                .with_size(Size::Size(px(ROW_HEIGHT)))
                                .header_row_height(px(30.)),
                        );
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(match extras.side {
                                Some(side) => h_resizable("grid-split")
                                    .child(resizable_panel().size_range(px(280.)..px(4000.)).child(grid_div))
                                    .child(resizable_panel().size(px(460.)).size_range(px(260.)..px(1200.)).child(side))
                                    .into_any_element(),
                                None => grid_div.into_any_element(),
                            })
                            .into_any_element()
                    }
                })
                .into_any_element(),
            Output::Plan(view) => view.clone().into_any_element(),
        }
    }
}
