//! O que é desenhado no canvas, na ordem da v1: fundo pontilhado, molduras, setas e losangos.
//! Os rótulos (pílulas, nomes das molduras, ⋈) são divs por cima, montados em `labels`.
use gpui_kit::{Bounds, Hsla, PathBuilder, Pixels, Point, Window, fill, point, px, size};
use mygui_core::plan::{self, Kind, Node, Plan, VG};

use super::transform::Transform;

/// Meia diagonal do losango: os vértices ficam a R do centro.
pub(super) const R: f32 = 20.0;
const DOT_STEP: f32 = 22.0;

pub(super) struct Colors {
    pub dots: Hsla,
    pub edge: Hsla,
    pub hot: Hsla,
    pub diamond_fill: Hsla,
    pub diamond_ring: Hsla,
    pub frame: Hsla,
    pub frame_fill: Hsla,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Dir {
    Up,
    Right,
}

pub(super) struct Arrow {
    pub points: Vec<Point<f32>>,
    pub dir: Dir,
    pub width: f32,
    pub hot: bool,
    pub dashed: bool,
}

/// Rótulo sobre uma seta: centro, texto e se é de alerta (subquery dependente).
pub(super) struct Pill {
    pub at: Point<f32>,
    pub text: String,
    pub alert: bool,
}

pub(super) struct Diamond {
    /// Posição (em `Plan::nodes`) do nó de junção a que o losango pertence.
    pub node: usize,
    pub at: Point<f32>,
    pub hash: bool,
    pub label: String,
}

pub(super) struct Frame {
    pub rect: [f32; 4],
    pub label: String,
}

pub(super) struct Scene {
    pub arrows: Vec<Arrow>,
    pub pills: Vec<Pill>,
    pub diamonds: Vec<Diamond>,
    pub frames: Vec<Frame>,
}

/// Espessura da seta pelas linhas que passam (`ew` da v1).
fn edge_width(rows: Option<f64>) -> f32 {
    rows.map_or(1.5, |r| (1.4 + 1.5 * (r + 1.0).log10()).min(8.0) as f32)
}

fn rows_label(n: &Node) -> String {
    match plan::out_rows(n) {
        None => String::new(),
        Some(r) => format!("{} {}", plan::fmt_n(Some(r)), if r == 1.0 { "linha" } else { "linhas" }),
    }
}

fn pt(x: f64, y: f64) -> Point<f32> {
    Point { x: x as f32, y: y as f32 }
}

impl Scene {
    pub fn build(plan: &Plan) -> Self {
        let mut s = Scene { arrows: vec![], pills: vec![], diamonds: vec![], frames: vec![] };
        for (i, (n, _)) in plan.nodes().into_iter().enumerate() {
            s.visit(i, n);
        }
        s.frames = plan::frames(plan)
            .into_iter()
            .map(|(n, f)| Frame { rect: f.map(|v| v as f32), label: n.frame.clone().unwrap_or_default() })
            .collect();
        s
    }

    fn arrow(&mut self, points: Vec<Point<f32>>, dir: Dir, c: &Node, dashed: bool) {
        let width = edge_width(plan::out_rows(c));
        self.arrows.push(Arrow { points, dir, width, hot: c.pct >= 0.25, dashed });
    }

    fn visit(&mut self, index: usize, n: &Node) {
        let vg = VG as f32;
        if n.kind == Kind::Nl {
            let d: Vec<Point<f32>> = n.diamonds.iter().map(|&(x, y)| pt(x, y)).collect();
            for (i, c) in n.children.iter().enumerate() {
                let from = pt(c.x, c.y);
                if i == 0 {
                    self.arrow(
                        vec![from, Point { x: from.x, y: d[0].y }, Point { x: d[0].x - R, y: d[0].y }],
                        Dir::Right,
                        c,
                        false,
                    );
                } else {
                    self.arrow(vec![from, Point { x: from.x, y: d[i - 1].y + R }], Dir::Up, c, false);
                }
                self.pills.push(Pill {
                    at: Point { x: from.x, y: from.y - vg / 2.0 },
                    text: rows_label(c),
                    alert: false,
                });
            }
            for i in 1..d.len() {
                let c = &n.children[i];
                self.arrow(
                    vec![Point { x: d[i - 1].x + R, y: d[i - 1].y }, Point { x: d[i].x - R, y: d[i].y }],
                    Dir::Right,
                    c,
                    false,
                );
                self.pills.push(Pill {
                    at: Point { x: (d[i - 1].x + d[i].x) / 2.0, y: d[i].y + 17.0 },
                    text: rows_label(c),
                    alert: false,
                });
            }
            for (i, at) in d.iter().enumerate() {
                let label = n.joins.get(i).cloned().unwrap_or_default();
                self.diamonds.push(Diamond { node: index, at: *at, hash: label.contains("hash"), label });
            }
            return;
        }
        for c in &n.children {
            let (cx, cy, px_, pb) = (c.x as f32, c.y as f32, n.x as f32, (n.y + n.h) as f32);
            let my = (cy + pb) / 2.0;
            let points = if cx == px_ {
                vec![Point { x: cx, y: cy }, Point { x: px_, y: pb }]
            } else {
                vec![Point { x: cx, y: cy }, Point { x: cx, y: my }, Point { x: px_, y: my }, Point { x: px_, y: pb }]
            };
            self.arrow(points, Dir::Up, c, c.sub);
            let runs = if c.dependent { plan::out_rows(n) } else { None };
            let text = if c.dependent {
                runs.map_or_else(|| "executa por linha".to_string(), |r| format!("executa ×{}", plan::fmt_n(Some(r))))
            } else if c.sub {
                "subquery".into()
            } else {
                rows_label(c)
            };
            let y = if c.frame.is_some() { cy - vg + 14.0 } else { cy - vg / 2.0 + 4.0 };
            self.pills.push(Pill { at: Point { x: cx, y }, text, alert: c.dependent });
        }
    }

    pub fn paint(&self, b: Bounds<Pixels>, t: Transform, c: &Colors, window: &mut Window) {
        paint_dots(b, c.dots, window);
        let t = Transform { offset: b.origin + t.offset, ..t };
        let at = |q: Point<f32>| t.at(q.x, q.y);
        for f in &self.frames {
            let [x, y, w, h] = f.rect;
            let corners = [Point { x, y }, Point { x: x + w, y }, Point { x: x + w, y: y + h }, Point { x, y: y + h }];
            let mut fill_path = PathBuilder::fill();
            fill_path.add_polygon(&corners.map(at), true);
            if let Ok(p) = fill_path.build() {
                window.paint_path(p, c.frame_fill);
            }
            let mut ring = PathBuilder::stroke(px(1.0)).dash_array(&[px(5.0 * t.zoom), px(5.0 * t.zoom)]);
            ring.add_polygon(&corners.map(at), true);
            if let Ok(p) = ring.build() {
                window.paint_path(p, c.frame);
            }
        }
        for a in &self.arrows {
            let color = if a.hot { c.hot } else { c.edge };
            let w = a.width;
            let (len, half) = (6.0 + w * 1.3, 3.5 + w * 0.9);
            let tip = *a.points.last().expect("seta com pontos");
            // a linha para na base da ponta
            let end = match a.dir {
                Dir::Up => Point { x: tip.x, y: tip.y + len },
                Dir::Right => Point { x: tip.x - len, y: tip.y },
            };
            let mut line = PathBuilder::stroke(px(w * t.zoom));
            if a.dashed {
                line = line.dash_array(&[px(6.0 * t.zoom), px(5.0 * t.zoom)]);
            }
            line.move_to(at(a.points[0]));
            match a.points.len() {
                2 => line.line_to(at(end)),
                3 => {
                    line.line_to(at(a.points[1]));
                    line.line_to(at(end));
                }
                _ => line.cubic_bezier_to(at(end), at(a.points[1]), at(a.points[2])),
            }
            if let Ok(p) = line.build() {
                window.paint_path(p, color);
            }
            let head = match a.dir {
                Dir::Up => [tip, Point { x: tip.x - half, y: tip.y + len }, Point { x: tip.x + half, y: tip.y + len }],
                Dir::Right => {
                    [tip, Point { x: tip.x - len, y: tip.y - half }, Point { x: tip.x - len, y: tip.y + half }]
                }
            };
            let mut p = PathBuilder::fill();
            p.add_polygon(&head.map(at), true);
            if let Ok(p) = p.build() {
                window.paint_path(p, color);
            }
        }
        for d in &self.diamonds {
            let corners =
                [(0.0, -R), (R, 0.0), (0.0, R), (-R, 0.0)].map(|(x, y)| at(Point { x: d.at.x + x, y: d.at.y + y }));
            let mut body = PathBuilder::fill();
            body.add_polygon(&corners, true);
            if let Ok(p) = body.build() {
                window.paint_path(p, c.diamond_fill);
            }
            let mut ring = PathBuilder::stroke(px(1.5 * t.zoom.max(0.5)));
            ring.add_polygon(&corners, true);
            if let Ok(p) = ring.build() {
                window.paint_path(p, c.diamond_ring);
            }
        }
    }
}

/// Teto de pontos por quadro: em tela grande o passo cresce em vez de pintar milhares de quads.
const MAX_DOTS: f32 = 1500.0;

fn paint_dots(b: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    let count = (w / DOT_STEP) * (h / DOT_STEP);
    let step = if count > MAX_DOTS { DOT_STEP * (count / MAX_DOTS).sqrt().ceil() } else { DOT_STEP };
    let mut y = step / 2.0;
    while y < h {
        let mut x = step / 2.0;
        while x < w {
            window.paint_quad(
                fill(Bounds::new(b.origin + point(px(x), px(y)), size(px(1.5), px(1.5))), color).corner_radii(px(0.75)),
            );
            x += step;
        }
        y += step;
    }
}
