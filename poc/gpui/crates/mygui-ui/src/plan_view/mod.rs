//! Diagrama do plano de execução, no visual da v1: barra com a consulta e os controles, o
//! diagrama de baixo para cima (zoom com a roda, arrastar, F ajusta), legenda e painel de
//! detalhes do nó selecionado. O modo JSON mostra o EXPLAIN formatado.
mod ai;
mod details;
pub(crate) mod minimap;
mod node;
mod ribbon;
pub use ribbon::{PREF_KEY as RIBBON_PREF_KEY, set_open as set_ribbon_open};
mod scene;
mod sqlcode;
mod suggest;
mod svg;
mod tables;
pub(crate) mod transform;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, ClipboardItem, Context, Div, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, KeyBinding, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement, Pixels, Point, Render, ScrollEvent, SharedString, StatefulInteractiveElement,
    Styled, Task, Window, actions, canvas, div, linear_color_stop, linear_gradient, point, px,
};
use mygui_core::plan::{self, Insight, Kind, Note, Plan, Server};
use mygui_db::PlanReport;

use crate::tab::output::result_bar;
use crate::tab::runner::Runner;
use crate::theme::Palette;
use crate::widgets::{button, segmented, select_box};
use node::{Card, ColorMode};
use scene::{Colors, Scene};
use transform::Transform;

actions!(plan_view, [FitPlan, ZoomIn, ZoomOut, ClearSelection]);

const ZOOM_STEP: f32 = 1.2;
/// Margem do ajuste à tela (`m` do `fit()` da v1).
const FIT_MARGIN: f32 = 32.0;
const DETAILS_W: f32 = 330.0;
/// Largura do balão ao passar o ponteiro num nó.
const TIP_W: f32 = 270.0;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f", FitPlan, Some("PlanView")),
        KeyBinding::new("+", ZoomIn, Some("PlanView")),
        KeyBinding::new("=", ZoomIn, Some("PlanView")),
        KeyBinding::new("-", ZoomOut, Some("PlanView")),
        KeyBinding::new("escape", ClearSelection, Some("PlanView")),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Diagram,
    Tree,
    Table,
    Json,
    Suggestions,
}

impl Mode {
    /// As visões que mostram o painel de detalhes do nó à direita.
    fn has_details(self) -> bool {
        matches!(self, Mode::Diagram | Mode::Tree | Mode::Table)
    }

    /// O painel lateral aparece sempre no diagrama; nas tabelas só com um nó selecionado (elas
    /// precisam da largura).
    fn shows_details(self, selected: bool) -> bool {
        self == Mode::Diagram || (self.has_details() && selected)
    }
}

/// Pedidos do plano à aba que o mostra.
pub enum PlanEvent {
    /// Uma mensagem passageira ("Copiado").
    Toast(SharedString),
    /// "Abrir em nova aba": com `report`, a aba já abre mostrando o plano dessa consulta.
    OpenTab { sql: String, report: Option<Arc<PlanReport>> },
    /// Duplo clique num nó de tabela: seleciona a tabela no texto da consulta, no editor.
    FindTable { table: String, alias: Option<String> },
}

/// Tudo o que o plano precisa para abrir.
pub struct PlanInit {
    pub plan: Plan,
    pub report: Arc<PlanReport>,
    pub aliases: HashMap<String, String>,
    /// A consulta como aparece na barra (espaços colapsados).
    pub sql: SharedString,
    pub meta: SharedString,
    /// A sessão da aba: confere as reescritas com `EXPLAIN` e mede de verdade.
    pub runner: Runner,
    /// O banco da aba, para tirar `` `banco`. `` da consulta reescrita.
    pub db: Option<String>,
}

pub struct PlanView {
    plan: Arc<Plan>,
    report: Arc<PlanReport>,
    json: SharedString,
    aliases: HashMap<String, String>,
    sql: SharedString,
    meta: SharedString,
    scene: Rc<Scene>,
    mode: Mode,
    color: ColorMode,
    selected: Option<usize>,
    transform: Transform,
    drag_from: Option<Point<Pixels>>,
    /// Onde o botão desceu: o arrasto conta pelo caminho total, não por evento (devagar são 1–2 px).
    press_at: Point<Pixels>,
    dragged: bool,
    /// Área do diagrama, gravada a cada quadro (o ajuste e o zoom pelo teclado precisam dela).
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Área do minimapa, gravada a cada quadro (clicar nele precisa dela).
    mini_bounds: Rc<Cell<Bounds<Pixels>>>,
    fitted: bool,
    focus: FocusHandle,
    /// EXPLAIN em JSON, somente leitura (selecionar e copiar); criado ao abrir o modo JSON.
    json_editor: Option<Entity<EditorState>>,
    /// Diagnósticos do plano e conselhos da consulta, por gravidade.
    insights: Vec<Insight>,
    /// A consulta reescrita pelo otimizador, pronta para mostrar.
    rewritten: Option<String>,
    /// O JSON bruto do nó selecionado está aberto no painel.
    raw_open: bool,
    /// Nó sob o ponteiro (o balão).
    hover: Option<usize>,
    runner: Runner,
    alts: Vec<suggest::Alt>,
    /// A consulta atual medida de verdade.
    base: Option<suggest::Base>,
    measuring: bool,
    stop_measure: bool,
    _validate: Task<()>,
    _measure: Task<()>,
    ai: Option<ai::PlanAi>,
}

impl EventEmitter<PlanEvent> for PlanView {}

impl PlanView {
    pub fn new(init: PlanInit, cx: &mut Context<Self>) -> Self {
        let PlanInit { plan, report, aliases, sql, meta, runner, db } = init;
        let notes: Vec<Note> = report
            .notes
            .iter()
            .map(|w| Note { level: w.level.clone(), code: i64::from(w.code), message: w.message.clone() })
            .collect();
        let server = Server { flavor: report.server.flavor.clone(), version: report.server.version.clone() };
        let insights = plan::diagnostics(&report.sql, &plan, &aliases, &notes);
        let alts = plan::rewrites(&report.sql, &plan, &aliases, &notes, Some(&server))
            .into_iter()
            .map(suggest::Alt::new)
            .collect();
        let rewritten = report.rewritten.as_deref().map(|r| plan::rewritten_for_display(r, db.as_deref()));
        let mut view = PlanView {
            scene: Rc::new(Scene::build(&plan)),
            plan: Arc::new(plan),
            json: serde_json::to_string_pretty(&report.plan).unwrap_or_default().into(),
            report,
            aliases,
            sql: sql.split_whitespace().collect::<Vec<_>>().join(" ").into(),
            meta,
            mode: Mode::Diagram,
            color: ColorMode::Access,
            selected: None,
            transform: Transform { zoom: 1.0, offset: point(px(0.), px(0.)) },
            drag_from: None,
            press_at: point(px(0.), px(0.)),
            dragged: false,
            bounds: Rc::default(),
            mini_bounds: Rc::default(),
            fitted: false,
            focus: cx.focus_handle(),
            json_editor: None,
            insights,
            rewritten,
            raw_open: false,
            hover: None,
            runner,
            alts,
            base: None,
            measuring: false,
            stop_measure: false,
            _validate: Task::ready(()),
            _measure: Task::ready(()),
            ai: None,
        };
        view.start_validation(cx);
        view
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// Ajusta o diagrama à área visível como a v1: até 110%, nunca menos de 20%.
    pub fn fit(&mut self, cx: &mut Context<Self>) {
        if self.mode != Mode::Diagram {
            return;
        }
        let size = self.bounds.get().size;
        let (cw, ch) = (f32::from(size.width), f32::from(size.height));
        if cw <= 0.0 || ch <= 0.0 {
            return;
        }
        let (w, h) = (self.plan.width as f32, self.plan.height as f32);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let m = FIT_MARGIN;
        let k = (1.1f32).min((cw - m * 2.0) / w).min((ch - m * 2.0 - 24.0) / h).max(0.2);
        self.transform = Transform { zoom: k, offset: point(px((cw - w * k) / 2.0), px(m.max((ch - h * k) / 2.0))) };
        self.fitted = true;
        cx.notify();
    }

    fn zoom_at(&mut self, factor: f32, anchor: Point<Pixels>, cx: &mut Context<Self>) {
        self.transform = self.transform.zoomed_at(factor, anchor);
        cx.notify();
    }

    fn zoom_center(&mut self, factor: f32, cx: &mut Context<Self>) {
        if self.mode != Mode::Diagram {
            return;
        }
        let s = self.bounds.get().size;
        self.zoom_at(factor, point(s.width / 2.0, s.height / 2.0), cx);
    }

    fn select(&mut self, id: Option<usize>, cx: &mut Context<Self>) {
        if self.selected != id {
            self.raw_open = false;
        }
        self.selected = id;
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    /// Clique num diagnóstico: volta ao diagrama, seleciona o nó e o centraliza.
    fn goto_node(&mut self, id: usize, cx: &mut Context<Self>) {
        self.mode = Mode::Diagram;
        self.selected = Some(id);
        self.raw_open = false;
        if let Some((n, _)) = self.plan.nodes().get(id) {
            let size = self.bounds.get().size;
            let z = self.transform.zoom;
            self.transform.offset =
                point(size.width / 2.0 - px(n.x as f32 * z), size.height / 2.0 - px((n.y + n.h / 2.0) as f32 * z));
        }
        cx.notify();
    }

    fn copy_text(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.emit(PlanEvent::Toast("Copiado".into()));
    }

    /// Linha da visão Tabela: seleciona o nó da tabela e mostra o diagrama de volta ao nó.
    fn select_table(&mut self, table: &str, cx: &mut Context<Self>) {
        let found =
            self.plan.nodes().iter().position(|(n, _)| n.kind == Kind::Table && n.title.as_deref() == Some(table));
        if let Some(i) = found {
            self.select(Some(i), cx);
        }
    }

    /// Duplo clique num nó de tabela: pede à aba que selecione a tabela no editor.
    fn find_in_editor(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some((n, _)) = self.plan.nodes().get(i).copied() else { return };
        if n.kind != Kind::Table {
            return;
        }
        let (table, alias) = node::names(n, &self.aliases);
        cx.emit(PlanEvent::FindTable { table, alias });
    }

    /// "⤓ Exportar SVG": pergunta onde salvar e grava o diagrama inteiro.
    fn export_svg(&mut self, cx: &mut Context<Self>) {
        let c = |h: gpui_kit::Hsla| svg::hex(h);
        let p = Palette::of(cx);
        let access =
            ["blue", "green", "yellow", "orange", "red"].into_iter().map(|n| (n, c(Palette::access(n, cx)))).collect();
        let colors = svg::SvgColors {
            bg: c(p.bg),
            node: c(p.pv_node),
            line: c(p.line),
            fg: c(p.fg),
            muted: c(p.mut_),
            edge: c(p.pv_edge),
            hot: c(p.pv_hot),
            warn: c(p.warn),
            track: c(p.bg3),
            accent: c(p.acc),
            frame: c(p.mut_),
            access,
        };
        let text = svg::export(&self.plan, &self.scene, &self.aliases, self.color == ColorMode::Heat, &colors);
        let path = cx.prompt_for_new_path(&crate::tab::downloads_dir(), Some("plano.svg"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else { return };
            let r = cx.background_executor().spawn({
                let path = path.clone();
                async move { std::fs::write(&path, text) }
            });
            let message = match r.await {
                Ok(()) => format!("SVG salvo em {}", path.display()),
                Err(e) => format!("Não foi possível salvar o SVG: {e}"),
            };
            _ = this.update(cx, |_, cx| cx.emit(PlanEvent::Toast(message.into())));
        })
        .detach();
    }

    fn on_wheel(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let dy = f32::from(e.delta.pixel_delta(px(20.)).y);
        self.zoom_at((dy / 400.0).exp(), e.position - self.bounds.get().origin, cx);
    }

    fn on_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.drag_from = Some(e.position);
        self.press_at = e.position;
        self.dragged = false;
        self.focus.focus(window, cx);
    }

    fn on_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.drag_from else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag_from = None;
            return;
        }
        let d = e.position - from;
        let total = e.position - self.press_at;
        if f32::from(total.x).abs() + f32::from(total.y).abs() > 3.0 {
            self.dragged = true;
        }
        self.transform.offset += d;
        self.drag_from = Some(e.position);
        cx.notify();
    }

    fn toolbar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let view = cx.entity().downgrade();
        let pick_mode = {
            let view = view.clone();
            move |m: Mode, window: &mut Window, cx: &mut App| {
                _ = view.update(cx, |v, cx| {
                    v.mode = m;
                    if m == Mode::Json && v.json_editor.is_none() {
                        let text = v.json.to_string();
                        let editor = cx.new(|cx| {
                            EditorState::new(window, cx)
                                .language("json")
                                .line_number(true)
                                .searchable(true)
                                .default_value(text)
                        });
                        editor.update(cx, |e, cx| e.set_readonly(true, cx));
                        v.json_editor = Some(editor);
                    }
                    cx.notify();
                })
            }
        };
        let color_label = match self.color {
            ColorMode::Access => "cor: tipo de acesso",
            ColorMode::Heat => "cor: % do custo",
        };
        let suggestions = match self.suggestion_count() {
            0 => "Sugestões".to_string(),
            n => format!("Sugestões ({n})"),
        };
        let modes = [
            (Mode::Diagram, "Diagrama".to_string()),
            (Mode::Tree, "Árvore".to_string()),
            (Mode::Table, "Tabela".to_string()),
            (Mode::Json, "JSON".to_string()),
            (Mode::Suggestions, suggestions),
        ];
        let zoom_btn = |id: &'static str, label: &'static str| button(id, p).px(px(8.)).py(px(3.)).child(label);
        result_bar(&self.sql, p, cx)
            .text_size(px(13.))
            .child(div().flex_1().min_w_0())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .text_color(p.mut_)
                    .whitespace_nowrap()
                    .child(self.meta.clone()),
            )
            .child(segmented("pv-mode", &modes, self.mode, p, pick_mode))
            .children(self.plan_ai_button(p, cx))
            .when(self.mode == Mode::Json, |d| {
                d.child(button("pv-copy-json", p).px(px(8.)).py(px(3.)).child("Copiar JSON").on_click(
                    cx.listener(|v, _, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(v.json.to_string()))),
                ))
            })
            .when(self.mode == Mode::Diagram, |d| {
                d.child(select_box("pv-color", color_label, p).text_size(px(12.5)).on_click(cx.listener(
                    |v, _, _, cx| {
                        v.color = if v.color == ColorMode::Access { ColorMode::Heat } else { ColorMode::Access };
                        cx.notify();
                    },
                )))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            zoom_btn("pv-zoom-out", "−")
                                .on_click(cx.listener(|v, _, _, cx| v.zoom_center(1.0 / ZOOM_STEP, cx))),
                        )
                        .child(
                            div()
                                .w(px(42.))
                                .flex()
                                .justify_center()
                                .text_size(px(12.))
                                .text_color(p.mut_)
                                .child(format!("{:.0}%", self.transform.zoom * 100.0)),
                        )
                        .child(
                            zoom_btn("pv-zoom-in", "+")
                                .on_click(cx.listener(|v, _, _, cx| v.zoom_center(ZOOM_STEP, cx))),
                        )
                        .child(zoom_btn("pv-fit", "⤢").on_click(cx.listener(|v, _, _, cx| v.fit(cx)))),
                )
                .child(
                    zoom_btn("pv-svg", "⤓ Exportar SVG")
                        .text_size(px(12.5))
                        .on_click(cx.listener(|v, _, _, cx| v.export_svg(cx))),
                )
            })
    }

    fn legend(&self, p: &Palette, cx: &App) -> Div {
        let boxed = div()
            .absolute()
            .left(px(10.))
            .top(px(10.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.line)
            .bg(p.bg2.opacity(0.92))
            .text_size(px(11.5))
            .text_color(p.fg);
        match self.color {
            ColorMode::Heat => {
                let c = |n| Palette::access(n, cx);
                boxed
                    .child(div().font_weight(FontWeight::BOLD).child("% do custo estimado"))
                    .child(div().w(px(140.)).h(px(8.)).rounded(px(4.)).bg(linear_gradient(
                        90.,
                        linear_color_stop(c("green"), 0.),
                        linear_color_stop(c("red"), 1.),
                    )))
                    .child(div().flex().justify_between().text_color(p.mut_).child("baixo").child("alto"))
            }
            ColorMode::Access => boxed.children(
                [
                    ("blue", "Linha única (const)"),
                    ("green", "Busca por chave"),
                    ("yellow", "Full-text"),
                    ("orange", "Faixa de índice"),
                    ("red", "Varredura completa"),
                ]
                .map(|(c, t)| {
                    div()
                        .flex()
                        .items_center()
                        .child(div().size(px(10.)).rounded(px(3.)).mr(px(6.)).bg(Palette::access(c, cx)))
                        .child(t)
                }),
            ),
        }
    }

    /// Rótulos por cima do canvas: pílulas das setas, ⋈/# dos losangos e nomes das molduras.
    fn labels(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = self.transform;
        let mut out = Vec::new();
        for f in &self.scene.frames {
            let at = t.at(f.rect[0] + 12.0, f.rect[1] + 4.0);
            out.push(
                div()
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .text_size(px(11. * t.zoom))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.mut_)
                    .whitespace_nowrap()
                    .child(f.label.clone())
                    .into_any_element(),
            );
        }
        for pill in self.scene.pills.iter().filter(|p| !p.text.is_empty()) {
            let w = pill.text.chars().count() as f32 * 6.0 + 12.0;
            let at = t.at(pill.at.x - w / 2.0, pill.at.y - 9.0);
            out.push(
                div()
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .w(px(w * t.zoom))
                    .h(px(18. * t.zoom))
                    .rounded(px(9. * t.zoom))
                    .bg(p.bg2)
                    .border_1()
                    .border_color(if pill.alert { p.err } else { p.line })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.5 * t.zoom))
                    .text_color(p.mut_)
                    .whitespace_nowrap()
                    .child(pill.text.clone())
                    .into_any_element(),
            );
        }
        for (k, d) in self.scene.diamonds.iter().enumerate() {
            let r = scene::R;
            let at = t.at(d.at.x - r, d.at.y - r);
            let node = d.node;
            out.push(
                div()
                    .id(("plan-diamond", k))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, window, cx| {
                            v.focus.focus(window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.select(Some(node), cx)))
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .size(px(2. * r * t.zoom))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(15. * t.zoom))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.fg)
                    .child(if d.hash { "#" } else { "⋈" })
                    .into_any_element(),
            );
            let at = t.at(d.at.x + r - 6.0, d.at.y - r + 2.0 - 11.0);
            out.push(
                div()
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .text_size(px(11. * t.zoom))
                    .text_color(p.mut_)
                    .whitespace_nowrap()
                    .child(d.label.clone())
                    .into_any_element(),
            );
        }
        out
    }

    fn diagram(&mut self, p: &Palette, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.transform;
        let colors = Colors {
            dots: p.line,
            edge: p.pv_edge,
            hot: p.pv_hot,
            diamond_fill: p.pv_node,
            diamond_ring: if self
                .selected
                .is_some_and(|i| self.plan.nodes().get(i).is_some_and(|(n, _)| n.kind == Kind::Nl))
            {
                p.acc
            } else {
                p.mut_
            },
            frame: p.mut_,
            frame_fill: p.acc.opacity(0.04),
        };
        let cards: Vec<AnyElement> = self
            .plan
            .nodes()
            .into_iter()
            .enumerate()
            .filter(|(_, (n, _))| n.kind != Kind::Nl)
            .map(|(i, (n, _))| {
                Card { node: n, selected: self.selected == Some(i), mode: self.color, aliases: &self.aliases }
                    .render(t, p, cx)
                    .id(("plan-node", i))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _, window, cx| {
                            v.focus.focus(window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                        v.select(Some(i), cx);
                        if is_double_click(e) {
                            v.find_in_editor(i, cx);
                        }
                    }))
                    .on_hover(cx.listener(move |v, hovered: &bool, _, cx| {
                        if *hovered {
                            v.hover = Some(i);
                        } else if v.hover == Some(i) {
                            v.hover = None;
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let labels = self.labels(p, cx);
        let legend = self.legend(p, cx);
        let (scene, bounds, needs_fit, view) =
            (self.scene.clone(), self.bounds.clone(), !self.fitted, cx.entity().downgrade());
        let _ = window;
        div()
            .id("plan-canvas")
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .bg(p.bg)
            .cursor_grab()
            .on_scroll(cx.listener(Self::on_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_down))
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, _, _, cx| {
                    if v.drag_from.take().is_some() && !v.dragged && v.selected.is_some() {
                        v.select(None, cx);
                    }
                }),
            )
            .child(
                canvas(
                    move |b, window, cx| {
                        bounds.set(b);
                        if needs_fit {
                            window.defer(cx, move |_, cx| _ = view.update(cx, |v, cx| v.fit(cx)));
                        }
                    },
                    move |b, _, window, _| scene.paint(b, t, &colors, window),
                )
                .absolute()
                .size_full(),
            )
            .children(labels)
            .children(cards)
            .child(legend)
            .children(self.minimap(p, cx))
            .children(self.tooltip(p))
    }

    /// O balão ao passar o ponteiro num nó (como o `tip` da v1).
    fn tooltip(&self, p: &Palette) -> Option<Div> {
        if self.dragged && self.drag_from.is_some() {
            return None;
        }
        let nodes = self.plan.nodes();
        let (n, _) = *nodes.get(self.hover?)?;
        let t = self.transform;
        let width = f32::from(self.bounds.get().size.width);
        let right = t.at((n.x + n.w / 2.0) as f32 + 10.0, n.y as f32);
        // sem espaço à direita do nó, o balão abre à esquerda dele
        let at = if f32::from(right.x) + TIP_W + 8.0 > width {
            t.at((n.x - n.w / 2.0) as f32 - 10.0, n.y as f32) - point(px(TIP_W), px(0.))
        } else {
            right
        };
        let line = |k: &str, v: String| {
            div().flex().gap(px(10.)).justify_between().child(div().text_color(p.mut_).child(k.to_string())).child(v)
        };
        let title = match n.kind {
            Kind::Nl => "Junção".to_string(),
            Kind::Table => node::names(n, &self.aliases).0,
            _ => n.title.clone().unwrap_or_default(),
        };
        let hint = if n.kind == Kind::Nl {
            Some(
                "Para cada linha que chega da esquerda, o MySQL busca as correspondentes na tabela de baixo."
                    .to_string(),
            )
        } else {
            plan::access(n.access.as_deref().unwrap_or_default()).map(|a| format!("{}: {}", a.pt, a.hint))
        };
        let tip = div()
            .absolute()
            .left(at.x)
            .top(at.y)
            .w(px(TIP_W))
            .p(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.line)
            .bg(p.bg2)
            .shadow_md()
            .text_size(px(12.))
            .text_color(p.fg)
            .child(div().font_weight(FontWeight::BOLD).child(title))
            .children(hint.map(|h| div().text_color(p.mut_).child(h)))
            .when(n.kind == Kind::Table, |d| {
                d.child(line("linhas lidas", plan::fmt_n(n.est.scan)))
                    .child(line("linhas que seguem", plan::fmt_n(n.est.rows)))
                    .child(line("custo", format!("{} · {}", plan::fmt_n(n.est.cost), plan::pct_s(Some(n.pct)))))
            })
            .child(
                div()
                    .mt(px(4.))
                    .text_size(px(11.5))
                    .text_color(p.mut_)
                    .child("clique: detalhes · duplo clique: achar no editor"),
            );
        Some(tip)
    }
}

/// Segundo clique seguido no mesmo lugar.
fn is_double_click(e: &ClickEvent) -> bool {
    matches!(e, ClickEvent::Mouse(m) if m.down.click_count >= 2)
}

impl Focusable for PlanView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PlanView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let ribbon = self.ribbon(&p, cx);
        let main: AnyElement = match self.mode {
            Mode::Diagram => self.diagram(&p, window, cx).into_any_element(),
            Mode::Tree => self.tree_view(&p, cx),
            Mode::Table => self.tabular_view(&p, cx),
            Mode::Json => div()
                .id("pv-json")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .bg(p.bg)
                .font_family(Palette::mono(cx))
                .text_size(px(12.5))
                .text_color(p.fg)
                .children(self.json_editor.as_ref().map(|e| Editor::new(e).h_full().bordered(false).into_any_element()))
                .into_any_element(),
            Mode::Suggestions => div()
                .id("pv-suggestions")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .overflow_y_scroll()
                .bg(p.bg)
                .text_size(px(12.5))
                .text_color(p.fg)
                .child(self.suggestions(&p, cx))
                .into_any_element(),
        };
        let body = if let Some(analysis) = self.plan_ai_panel(&p, cx) {
            h_resizable("pv-analysis-split")
                .child(resizable_panel().size_range(px(240.)..px(4000.)).child(main))
                .child(resizable_panel().size(px(460.)).size_range(px(280.)..px(1600.)).child(analysis))
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .child(main)
                .when(self.mode.shows_details(self.selected.is_some()), |d| d.child(self.details(&p, cx)))
                .into_any_element()
        };
        div()
            .key_context("PlanView")
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &FitPlan, _, cx| v.fit(cx)))
            .on_action(cx.listener(|v, _: &ZoomIn, _, cx| v.zoom_center(ZOOM_STEP, cx)))
            .on_action(cx.listener(|v, _: &ZoomOut, _, cx| v.zoom_center(1.0 / ZOOM_STEP, cx)))
            .on_action(cx.listener(|v, _: &ClearSelection, _, cx| {
                if v.mode.has_details() {
                    v.select(None, cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(self.toolbar(&p, cx))
            .children(ribbon)
            .child(div().flex_1().min_w_0().min_h_0().child(body))
    }
}
