//! Minimapa interativo: aparece quando o plano não cabe inteiro na área do diagrama (como a v1);
//! clicar ou arrastar centraliza a vista no ponto.
use gpui_kit::{
    AnyElement, Bounds, Context, Hsla, InteractiveElement as _, IntoElement as _, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement as _, Pixels, Point, Styled as _, canvas, div, fill, outline, point, px, size,
};
use mygui_core::plan::Kind;

use super::{PlanView, transform::Transform};
use crate::theme::Palette;

pub(super) const W: f32 = 190.0;
pub(super) const H: f32 = 120.0;
/// O diagrama só ganha minimapa numa área com pelo menos esta largura (a v1 usa 560).
const MIN_CANVAS_W: f32 = 560.0;
/// Margem do `viewBox` da v1 em volta do plano.
const PAD: f32 = 20.0;

/// Escala e deslocamento que encaixam o plano (com a margem) no minimapa, centralizado.
pub(super) fn fit(plan_w: f32, plan_h: f32) -> (f32, f32, f32) {
    let (vw, vh) = (plan_w + PAD * 2.0, plan_h + PAD * 2.0);
    let s = (W / vw).min(H / vh);
    (s, (W - vw * s) / 2.0, (H - vh * s) / 2.0)
}

/// O plano cabe inteiro na área? Então não há o que navegar.
pub(super) fn plan_fits(t: Transform, plan_w: f32, plan_h: f32, area: (f32, f32)) -> bool {
    let (x, y) = (f32::from(t.offset.x), f32::from(t.offset.y));
    x >= 0.0 && y >= 0.0 && x + plan_w * t.zoom <= area.0 && y + plan_h * t.zoom <= area.1
}

/// Mostra o minimapa nesta área e vista?
pub(super) fn visible(t: Transform, plan_w: f32, plan_h: f32, area: (f32, f32)) -> bool {
    area.0 >= MIN_CANVAS_W && !plan_fits(t, plan_w, plan_h, area)
}

/// Ponto do plano sob o ponto `local` do minimapa.
pub(super) fn to_plan(local: (f32, f32), plan_w: f32, plan_h: f32) -> (f32, f32) {
    let (s, ox, oy) = fit(plan_w, plan_h);
    ((local.0 - ox) / s - PAD, (local.1 - oy) / s - PAD)
}

/// A vista que põe o ponto do plano no centro da área.
pub(super) fn center_on(plan_pt: (f32, f32), zoom: f32, area: (f32, f32)) -> Point<Pixels> {
    point(px(area.0 / 2.0 - plan_pt.0 * zoom), px(area.1 / 2.0 - plan_pt.1 * zoom))
}

impl PlanView {
    fn mini_jump(&mut self, e: Point<Pixels>, cx: &mut Context<Self>) {
        let b = self.mini_bounds.get();
        let area = self.bounds.get().size;
        let local = (f32::from(e.x - b.origin.x), f32::from(e.y - b.origin.y));
        let target = to_plan(local, self.plan.width as f32, self.plan.height as f32);
        self.transform.offset = center_on(target, self.transform.zoom, (f32::from(area.width), f32::from(area.height)));
        cx.notify();
    }

    /// O minimapa, se couber mostrar.
    pub(super) fn minimap(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let area = self.bounds.get().size;
        let area = (f32::from(area.width), f32::from(area.height));
        let (pw, ph) = (self.plan.width as f32, self.plan.height as f32);
        if !visible(self.transform, pw, ph, area) {
            return None;
        }
        let (s, ox, oy) = fit(pw, ph);
        let rects: Vec<([f32; 4], Hsla)> = self
            .plan
            .nodes()
            .into_iter()
            .map(|(n, _)| {
                let color = if n.kind == Kind::Table {
                    Palette::access(
                        if self.color == super::node::ColorMode::Heat {
                            mygui_core::plan::heat(n.pct)
                        } else {
                            n.access_color()
                        },
                        cx,
                    )
                } else {
                    p.mut_
                };
                let (x, y, w, h) =
                    if n.kind == Kind::Nl { (n.x - 14.0, n.y, 28.0, 28.0) } else { (n.x - n.w / 2.0, n.y, n.w, n.h) };
                ([x as f32, y as f32, w as f32, h as f32], color.opacity(0.8))
            })
            .collect();
        // a janela visível, em coordenadas do plano
        let t = self.transform;
        let view = [-f32::from(t.offset.x) / t.zoom, -f32::from(t.offset.y) / t.zoom, area.0 / t.zoom, area.1 / t.zoom];
        let (frame, mini_bounds) = (p.acc, self.mini_bounds.clone());
        let mapped = move |origin: Point<Pixels>, r: [f32; 4]| {
            Bounds::new(
                origin + point(px(ox + (r[0] + PAD) * s), px(oy + (r[1] + PAD) * s)),
                size(px((r[2] * s).max(1.5)), px((r[3] * s).max(1.5))),
            )
        };
        Some(
            div()
                .id("pv-mini")
                .absolute()
                .right(px(10.))
                .bottom(px(10.))
                .w(px(W))
                .h(px(H))
                .rounded(px(8.))
                .border_1()
                .border_color(p.line)
                .bg(p.bg2.opacity(0.92))
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, e: &MouseDownEvent, _, cx| {
                        v.mini_jump(e.position, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                    if e.pressed_button == Some(MouseButton::Left) {
                        v.mini_jump(e.position, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    canvas(
                        move |b, _, _| mini_bounds.set(b),
                        move |b, _, window, _| {
                            for (r, color) in &rects {
                                window.paint_quad(fill(mapped(b.origin, *r), *color).corner_radii(px(2.)));
                            }
                            // só o que está dentro do minimapa (a janela pode passar do plano)
                            window.paint_quad(
                                outline(mapped(b.origin, view), frame, Default::default()).corner_radii(px(3.)),
                            );
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(zoom: f32, x: f32, y: f32) -> Transform {
        Transform { zoom, offset: point(px(x), px(y)) }
    }

    #[test]
    fn plano_que_cabe_na_area_nao_tem_minimapa() {
        assert!(plan_fits(t(1.0, 10.0, 10.0), 400.0, 300.0, (800.0, 600.0)));
        assert!(!visible(t(1.0, 10.0, 10.0), 400.0, 300.0, (800.0, 600.0)));
        // maior que a área, ou deslocado para fora
        assert!(visible(t(1.0, 10.0, 10.0), 900.0, 300.0, (800.0, 600.0)));
        assert!(visible(t(1.0, -5.0, 10.0), 400.0, 300.0, (800.0, 600.0)));
        // área estreita demais: nunca aparece
        assert!(!visible(t(1.0, -5.0, 10.0), 900.0, 300.0, (500.0, 600.0)));
    }

    #[test]
    fn clicar_no_minimapa_centraliza_o_ponto() {
        let (s, ox, oy) = fit(400.0, 300.0);
        // o ponto (100, 50) do plano, visto no minimapa
        let local = (ox + (100.0 + PAD) * s, oy + (50.0 + PAD) * s);
        let back = to_plan(local, 400.0, 300.0);
        assert!((back.0 - 100.0).abs() < 1e-3 && (back.1 - 50.0).abs() < 1e-3);
        let off = center_on((100.0, 50.0), 2.0, (800.0, 600.0));
        assert_eq!((f32::from(off.x), f32::from(off.y)), (200.0, 200.0));
    }
}
