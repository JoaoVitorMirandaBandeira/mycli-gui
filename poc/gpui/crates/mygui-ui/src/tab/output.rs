//! O que aparece abaixo do editor: mensagem, erro, grade ou plano, com a barra `.bh` da v1.
//! Os botões de edição vêm da aba (`Extras`).
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::table::{DataTable, TableState};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, Div, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement,
    Pixels, SharedString, StatefulInteractiveElement as _, Styled, Window, div, px, relative,
};

use crate::grid::{GRID_HEADER, ROW_HEIGHT, ResultGrid};
use crate::plan_view::PlanView;
use crate::theme::Palette;

pub struct GridOutput {
    pub table: Entity<TableState<ResultGrid>>,
    pub filter: Entity<InputState>,
    pub sql: SharedString,
    /// O que vem depois da contagem de linhas na barra (` · 12 ms`); a contagem sai da grade.
    pub tail: SharedString,
    /// "cortado no máximo de linhas", em destaque.
    pub warn: Option<SharedString>,
}

/// O que a aba acrescenta ao resultado.
#[derive(Default)]
pub struct Extras {
    /// "← Voltar", depois de seguir uma FK.
    pub back: Option<AnyElement>,
    /// Botões de edição, Vertical e CSV (à direita na barra); no erro, o "Corrigir com IA".
    pub actions: Option<AnyElement>,
    /// Aviso abaixo da barra (erro ao gravar); no erro, a resposta do assistente de IA.
    pub notice: Option<AnyElement>,
    /// No lugar da grade (o modo Vertical).
    pub body: Option<AnyElement>,
    /// Painel lateral à direita da grade (inspeção de célula).
    pub side: Option<AnyElement>,
    /// Duplo clique na área da grade (a aba decide se foi na parte vazia) e onde ela fica.
    pub area: Option<GridArea>,
}

/// Duplo clique na área da grade, com a altura do clique dentro dela.
pub type AreaClick = Rc<dyn Fn(f32, &mut Window, &mut App)>;

/// A área da grade: o `Rc<Cell>` guarda onde ela está na janela; o clique recebe a altura dele.
#[derive(Clone)]
pub struct GridArea {
    pub bounds: Rc<Cell<Bounds<Pixels>>>,
    pub on_double_click: AreaClick,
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
                .flex()
                .flex_col()
                .child(
                    div()
                        .m_3()
                        .px(px(14.))
                        .py(px(10.))
                        .border_l_4()
                        .border_color(p.err)
                        .bg(p.bg2)
                        .text_color(p.err)
                        .font_family(Palette::mono(cx))
                        .text_size(px(13.))
                        .child(e.clone()),
                )
                // "✨ Corrigir com IA" e a resposta do assistente (#40)
                .children(extras.actions.map(|a| div().flex().mx_3().mb_3().child(a)))
                .children(extras.notice)
                .into_any_element(),
            Output::Done { sql, meta } => result_bar(sql, p, cx)
                .child(div().text_size(px(12.5)).text_color(p.ok).child(meta.clone()))
                .into_any_element(),
            Output::Grid(g) => {
                let grid = g.table.read(cx).delegate();
                let value_filters = grid.value_filter_count();
                div()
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
                                    .child(format!(
                                        "{}{}",
                                        g.table.read(cx).delegate().count_label(g.warn.is_some()),
                                        g.tail
                                    ))
                                    .when_some(g.warn.clone(), |d, w| {
                                        d.child(" · ")
                                            .child(div().font_weight(FontWeight::BOLD).text_color(p.warn).child(w))
                                    }),
                            )
                            .when(value_filters > 0, |d| {
                                let table = g.table.clone();
                                d.child(
                                    crate::widgets::button("clear-value-filters", p)
                                        .py(px(2.))
                                        .px(px(8.))
                                        .border_color(p.acc)
                                        .text_color(p.acc)
                                        .text_size(px(12.))
                                        .on_click(move |_, _, cx| {
                                            table.update(cx, |s, cx| {
                                                s.delegate_mut().clear_value_filters();
                                                s.refresh(cx);
                                                cx.notify();
                                            });
                                        })
                                        .child(format!("Limpar filtros ({value_filters}) ×")),
                                )
                            })
                            .child(div().flex_1())
                            .child(div().w(px(170.)).flex_none().child(Input::new(&g.filter).small()))
                            .children(grid.paging_controls(&g.table, p))
                            .children(extras.actions),
                    )
                    .children(extras.notice)
                    .child(match extras.body {
                        Some(body) => body,
                        None => {
                            let mut grid_div = div()
                                .id("grid-area")
                                .size_full()
                                .font_family(Palette::mono(cx))
                                .text_size(px(13.))
                                .child(
                                    DataTable::new(&g.table)
                                        .stripe(true)
                                        .bordered(false)
                                        .with_size(Size::Size(px(ROW_HEIGHT)))
                                        .header_row_height(px(GRID_HEADER)),
                                );
                            if let Some(area) = extras.area {
                                let store = area.bounds.clone();
                                grid_div = grid_div
                                    .on_prepaint(move |bounds, _, _| store.set(bounds))
                                    .on_click(move |e: &ClickEvent, window, cx| {
                                        if e.click_count() >= 2 {
                                            let top = area.bounds.get().origin.y;
                                            (area.on_double_click)(f32::from(e.position().y - top), window, cx);
                                        }
                                    });
                            }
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
                    .into_any_element()
            }
            Output::Plan(view) => view.clone().into_any_element(),
        }
    }
}
