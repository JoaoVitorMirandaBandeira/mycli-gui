//! Diagrama do plano de execução, no visual da v1: barra com a consulta e os controles, o
//! diagrama de baixo para cima (zoom com a roda, arrastar, F ajusta), legenda e painel de
//! detalhes do nó selecionado. O modo JSON mostra o EXPLAIN formatado.
mod node;
mod scene;
mod transform;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable,
    FontWeight, InteractiveElement, IntoElement, KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent,
    ParentElement, Pixels, Point, Render, ScrollEvent, SharedString, StatefulInteractiveElement, Styled, Window,
    actions, canvas, div, linear_color_stop, linear_gradient, point, px,
};
use mygui_core::plan::{self, Kind, Plan};

use crate::tab::output::result_bar;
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
    Json,
}

pub struct PlanView {
    plan: Plan,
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
    fitted: bool,
    focus: FocusHandle,
    /// EXPLAIN em JSON, somente leitura (selecionar e copiar); criado ao abrir o modo JSON.
    json_editor: Option<Entity<EditorState>>,
}

impl PlanView {
    pub fn new(
        plan: Plan,
        json: serde_json::Value,
        aliases: HashMap<String, String>,
        sql: SharedString,
        meta: SharedString,
        cx: &mut Context<Self>,
    ) -> Self {
        PlanView {
            scene: Rc::new(Scene::build(&plan)),
            plan,
            json: serde_json::to_string_pretty(&json).unwrap_or_default().into(),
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
            fitted: false,
            focus: cx.focus_handle(),
            json_editor: None,
        }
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
        self.selected = id;
        cx.notify();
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
        let zoom_btn = |id: &'static str, label: &'static str| button(id, p).px(px(8.)).py(px(3.)).child(label);
        result_bar(&self.sql, p, cx)
            .text_size(px(13.))
            .child(div().flex_1().min_w(px(40.)))
            .child(
                div().flex_none().text_size(px(12.5)).text_color(p.mut_).whitespace_nowrap().child(self.meta.clone()),
            )
            .child(segmented("pv-mode", &[(Mode::Diagram, "Diagrama"), (Mode::Json, "JSON")], self.mode, p, pick_mode))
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

    fn details(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let aside = div()
            .id("pv-details")
            .w(px(DETAILS_W))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(p.line)
            .bg(p.bg2)
            .text_size(px(12.5))
            .text_color(p.fg);
        let nodes = self.plan.nodes();
        let Some(n) = self.selected.and_then(|i| nodes.get(i)).map(|(n, _)| *n) else {
            return aside.child(
                div()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .line_height(px(19.))
                    .text_color(p.mut_)
                    .child(
                        div()
                            .child(div().font_weight(FontWeight::BOLD).text_color(p.fg).child("Plano estimado"))
                            .child("Previsão do otimizador (EXPLAIN FORMAT=JSON). A consulta não foi executada."),
                    )
                    .child("Clique num nó para ver os detalhes.")
                    .child("Roda do mouse: zoom · arrastar: mover · F: ajustar."),
            );
        };
        let row = |k: &str, v: Option<String>| {
            v.filter(|v| !v.is_empty()).map(|v| {
                div()
                    .flex()
                    .gap(px(12.))
                    .py(px(2.))
                    .child(div().flex_none().text_color(p.mut_).child(k.to_string()))
                    .child(div().min_w_0().child(v))
            })
        };
        let h4 = |t: &'static str| {
            div().mt(px(12.)).mb(px(4.)).text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(p.mut_).child(t)
        };
        let section = |title: &'static str, rows: Vec<Option<Div>>| {
            div().px(px(14.)).child(h4(title)).children(rows.into_iter().flatten())
        };
        let raw = |k: &str| {
            n.raw.get(k).map(|v| match v {
                serde_json::Value::Array(a) => a
                    .iter()
                    .map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string))
                    .collect::<Vec<_>>()
                    .join(", "),
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
        };
        let (name, alias) = match n.kind {
            Kind::Table => node::names(n, &self.aliases),
            Kind::Nl => ("Junção".into(), None),
            _ => (n.title.clone().unwrap_or_default(), None),
        };
        let mut body = div().pb(px(14.)).child(
            div()
                .relative()
                .px(px(14.))
                .pt(px(12.))
                .pb(px(2.))
                .pr(px(34.))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD)
                .when_some(n.access.clone().filter(|_| n.kind == Kind::Table), |d, a| {
                    d.child(
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(Palette::access(n.access_color(), cx))
                            .text_size(px(11.))
                            .text_color(gpui_kit::white())
                            .child(a),
                    )
                })
                .child(name)
                .when_some(alias, |d, a| d.child(div().font_weight(FontWeight::NORMAL).text_color(p.mut_).child(a)))
                .child(
                    div()
                        .id("pv-close")
                        .absolute()
                        .right(px(8.))
                        .top(px(8.))
                        .px(px(6.))
                        .text_size(px(16.))
                        .text_color(p.mut_)
                        .cursor_pointer()
                        .child("×")
                        .on_click(cx.listener(|v, _, _, cx| v.select(None, cx))),
                ),
        );
        if n.kind == Kind::Table {
            body = body.child(div().px(px(14.)).text_color(p.mut_).child(format!(
                "{} ({})",
                node::access_name(n.access.as_deref()),
                n.access.as_deref().unwrap_or("?")
            )));
        }
        if !n.flags.is_empty() {
            body = body.child(div().px(px(14.)).pt(px(6.)).flex().flex_wrap().gap(px(4.)).children(
                n.flags.iter().map(|f| {
                    let warn = ["temp", "filesort", "buffer"].iter().any(|w| f.contains(w));
                    div()
                        .px(px(7.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(if warn { p.warn } else { p.line })
                        .text_color(if warn { p.warn } else { p.fg })
                        .bg(p.bg)
                        .text_size(px(11.))
                        .child(f.clone())
                }),
            ));
        }
        let e = &n.est;
        let fmt = |v: Option<f64>| v.map(|v| plan::fmt_n(Some(v)));
        match n.kind {
            Kind::Table => {
                body = body
                    .child(section(
                        "ÍNDICE",
                        vec![
                            row("usado", Some(n.key.clone().unwrap_or_else(|| "nenhum".into()))),
                            row("partes usadas", raw("used_key_parts")),
                            row("tamanho da chave", raw("key_length")),
                            row("ref", raw("ref")),
                            row("possíveis", raw("possible_keys")),
                        ],
                    ))
                    .child(section(
                        "LINHAS (ESTIMADAS)",
                        vec![
                            row("lidas por varredura", fmt(e.scan)),
                            row("seguem para o próximo passo", fmt(e.rows)),
                            row("filtered", e.filtered.map(|f| format!("{}%", plan::fmt_n(Some(f))))),
                        ],
                    ))
                    .child(section(
                        "CUSTO",
                        vec![
                            row("leitura", fmt(e.read)),
                            row("avaliação", fmt(e.eval)),
                            row("acumulado (prefix)", fmt(e.prefix)),
                            row("execuções estimadas", (n.mult > 1.0).then(|| plan::fmt_n(Some(n.mult)))),
                            row("% do total", Some(plan::pct_s(Some(n.pct)))),
                        ],
                    ))
                    .child(
                        div().mx(px(14.)).mt(px(3.)).h(px(6.)).rounded(px(3.)).bg(p.bg3).overflow_hidden().child(
                            div()
                                .h_full()
                                .w(px((DETAILS_W - 28.) * n.pct as f32))
                                .bg(Palette::access(plan::heat(n.pct), cx)),
                        ),
                    )
                    .when_some(n.cond.clone(), |d, c| d.child(code_box("CONDIÇÃO APLICADA", c, p, cx)));
            }
            Kind::Nl => {
                body = body.child(
                    div()
                        .px(px(14.))
                        .pt(px(6.))
                        .text_color(p.mut_)
                        .child("A primeira tabela dirige: para cada linha dela, o MySQL busca as correspondentes nas próximas, nesta ordem."),
                );
                let rows = n
                    .children
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let name = if c.kind == Kind::Table {
                            node::names(c, &self.aliases).0
                        } else {
                            c.title.clone().unwrap_or_default()
                        };
                        let join = if i > 0 {
                            format!(" · {}", n.joins.get(i - 1).cloned().unwrap_or_default())
                        } else {
                            String::new()
                        };
                        row(
                            &format!("{}º", i + 1),
                            Some(format!("{name} → {} linhas{join}", plan::fmt_n(plan::out_rows(c)))),
                        )
                    })
                    .collect();
                body = body.child(section("ORDEM DO JOIN", rows));
            }
            _ => {
                body = body.child(section(
                    "DETALHES",
                    vec![
                        row("tipo", Some(if n.kind == Kind::Block { "bloco SELECT" } else { "operação" }.into())),
                        row("detalhe", n.detail.clone()),
                        row("linhas", fmt(plan::out_rows(n))),
                        row(if n.kind == Kind::Block { "custo do bloco" } else { "custo" }, fmt(e.cost)),
                    ],
                ));
            }
        }
        aside.child(body)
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
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.select(Some(i), cx)))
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
    }
}

fn code_box(title: &'static str, text: String, p: &Palette, cx: &App) -> Div {
    div()
        .px(px(14.))
        .child(
            div()
                .mt(px(12.))
                .mb(px(4.))
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(p.mut_)
                .child(title),
        )
        .child(
            div()
                .p(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(p.line)
                .bg(p.bg)
                .font_family(Palette::mono(cx))
                .text_size(px(12.))
                .child(text),
        )
}

impl Focusable for PlanView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PlanView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let body: AnyElement = match self.mode {
            Mode::Diagram => div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.diagram(&p, window, cx))
                .child(self.details(&p, cx))
                .into_any_element(),
            Mode::Json => div()
                .id("pv-json")
                .flex_1()
                .min_h_0()
                .bg(p.bg)
                .font_family(Palette::mono(cx))
                .text_size(px(12.5))
                .text_color(p.fg)
                .children(self.json_editor.as_ref().map(|e| Editor::new(e).h_full().bordered(false).into_any_element()))
                .into_any_element(),
        };
        div()
            .key_context("PlanView")
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &FitPlan, _, cx| v.fit(cx)))
            .on_action(cx.listener(|v, _: &ZoomIn, _, cx| v.zoom_center(ZOOM_STEP, cx)))
            .on_action(cx.listener(|v, _: &ZoomOut, _, cx| v.zoom_center(1.0 / ZOOM_STEP, cx)))
            .on_action(cx.listener(|v, _: &ClearSelection, _, cx| {
                if v.mode == Mode::Diagram {
                    v.select(None, cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(self.toolbar(&p, cx))
            .child(body)
    }
}
