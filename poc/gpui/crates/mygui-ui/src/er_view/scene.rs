use crate::plan_view::transform::Transform;
use gpui_kit::{Bounds, Hsla, PathBuilder, Pixels, Point, Window, point, px};
use mygui_core::er::{Card, ErTable, Layout, Origin, Relation};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone)]
pub(super) struct Edge {
    pub points: Vec<(f32, f32)>,
    pub bounds: [f32; 4],
    pub dashed: bool,
}
pub(super) fn rect(c: Card) -> [f32; 4] {
    [c.x as f32, c.y as f32, c.width as f32, c.height as f32]
}
pub(super) fn contains(r: [f32; 4], q: (f32, f32)) -> bool {
    q.0 >= r[0] && q.1 >= r[1] && q.0 <= r[0] + r[2] && q.1 <= r[1] + r[3]
}
pub(super) fn intersects(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[0] + b[2] && b[0] <= a[0] + a[2] && a[1] <= b[1] + b[3] && b[1] <= a[1] + a[3]
}
pub(super) fn to_map(t: Transform, p: Point<Pixels>) -> (f32, f32) {
    (f32::from(p.x - t.offset.x) / t.zoom, f32::from(p.y - t.offset.y) / t.zoom)
}
pub(super) fn viewport(t: Transform, b: Bounds<Pixels>) -> [f32; 4] {
    let (x, y) = to_map(t, point(px(0.), px(0.)));
    [x, y, f32::from(b.size.width) / t.zoom, f32::from(b.size.height) / t.zoom]
}
pub(super) fn select(set: &mut BTreeSet<usize>, i: usize, ctrl: bool) {
    if !ctrl {
        set.clear();
    }
    if !set.insert(i) {
        set.remove(&i);
    }
}
pub(super) fn edges(tables: &[ErTable], relations: &[Relation], layout: &Layout) -> Vec<Edge> {
    let names: HashMap<_, _> = tables.iter().enumerate().map(|(i, t)| (t.name.as_str(), i)).collect();
    relations
        .iter()
        .map(|r| {
            let pair = names.get(r.from.as_str()).zip(names.get(r.to.as_str()));
            let points = if let Some((&a, &b)) = pair {
                let (a, b) = (layout.cards[a], layout.cards[b]);
                let row = |name: &str, columns: &[String], c: Card| {
                    let table = &tables[names[name]];
                    let i =
                        columns.first().and_then(|col| table.columns.iter().position(|c| &c.name == col)).unwrap_or(0);
                    c.y as f32
                        + mygui_core::er::CARD_HEADER_HEIGHT as f32
                        + (i as f32 + 0.5) * mygui_core::er::CARD_ROW_HEIGHT as f32
                };
                let (ya, yb) = (row(&r.from, &r.from_columns, a), row(&r.to, &r.to_columns, b));
                if a.x == b.x {
                    let (xa, xb) = ((a.x + a.width) as f32, (b.x + b.width) as f32);
                    let outside = xa.max(xb) + 36.;
                    let yb = if ya == yb { yb + 8. } else { yb };
                    vec![(xa, ya), (outside, ya), (outside, yb), (xb, yb)]
                } else {
                    let (xa, xb) = if a.x < b.x {
                        ((a.x + a.width) as f32, b.x as f32)
                    } else {
                        (a.x as f32, (b.x + b.width) as f32)
                    };
                    let mid = (xa + xb) / 2.;
                    vec![(xa, ya), (mid, ya), (mid, yb), (xb, yb)]
                }
            } else {
                vec![]
            };
            let bounds =
                points.iter().fold([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], |a, p| {
                    [a[0].min(p.0), a[1].min(p.1), a[2].max(p.0), a[3].max(p.1)]
                });
            Edge {
                points,
                bounds: [bounds[0] - 2., bounds[1] - 2., bounds[2] - bounds[0] + 4., bounds[3] - bounds[1] + 4.],
                dashed: matches!(r.origin, Origin::Inferred(_)),
            }
        })
        .collect()
}
pub(super) fn hit(edge: &Edge, q: (f32, f32), tolerance: f32) -> bool {
    edge.points.windows(2).any(|p| {
        let (a, b) = (p[0], p[1]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx * dx + dy * dy;
        let k = if len == 0. { 0. } else { ((q.0 - a.0) * dx + (q.1 - a.1) * dy) / len }.clamp(0., 1.);
        (q.0 - a.0 - k * dx).hypot(q.1 - a.1 - k * dy) <= tolerance
    })
}
pub(super) fn paint(
    edges: &[(Edge, bool)],
    b: Bounds<Pixels>,
    t: Transform,
    color: Hsla,
    selected: Hsla,
    window: &mut Window,
) {
    for (e, hot) in edges {
        let mut path = PathBuilder::stroke(px(if *hot { 3. } else { 1.5 }));
        if e.dashed {
            path = path.dash_array(&[px(6. * t.zoom), px(4. * t.zoom)]);
        }
        for (i, &(x, y)) in e.points.iter().enumerate() {
            let p = b.origin + t.at(x, y);
            if i == 0 {
                path.move_to(p);
            } else {
                path.line_to(p);
            }
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, if *hot { selected } else { color });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selecao_simples_e_ctrl_alternam() {
        let mut s = BTreeSet::new();
        select(&mut s, 2, false);
        select(&mut s, 3, true);
        assert_eq!(s, BTreeSet::from([2, 3]));
        select(&mut s, 2, true);
        assert_eq!(s, BTreeSet::from([3]));
        select(&mut s, 8, false);
        assert_eq!(s, BTreeSet::from([8]));
    }
    #[test]
    fn recorte_inclui_linha_que_cruza_a_tela_sem_pontas_visiveis() {
        assert!(intersects([-10., 50., 120., 0.], [0., 0., 100., 100.]));
        assert!(!intersects([101., 0., 10., 10.], [0., 0., 100., 100.]));
        assert!(intersects([100., 100., 10., 10.], [0., 0., 100., 100.]));
    }
    #[test]
    fn transformacao_e_zoom_preservam_ancora() {
        let t = Transform { zoom: 2., offset: point(px(-30.), px(50.)) };
        let p = t.at(40., 60.);
        assert_eq!(to_map(t, p), (40., 60.));
        let q = to_map(t.zoomed_at(1.2, p), p);
        assert!((q.0 - 40.).abs() < 1e-4 && (q.1 - 60.).abs() < 1e-4);
    }
    #[test]
    fn clique_respeita_segmento_e_tolerancia() {
        let e = Edge { points: vec![(0., 0.), (20., 0.), (20., 30.)], bounds: [0., 0., 20., 30.], dashed: false };
        assert!(hit(&e, (10., 2.), 3.));
        assert!(hit(&e, (22., 20.), 3.));
        assert!(!hit(&e, (10., 10.), 3.));
        assert!(!hit(&e, (-10., 0.), 3.));
    }
}

#[cfg(test)]
mod map_tests {
    use super::*;
    use mygui_core::er::{Confidence, ErColumn};

    #[test]
    fn cena_grande_recorta_cartoes_e_preserva_indices_das_ligacoes() {
        let tables: Vec<_> = (0..500)
            .map(|i| ErTable {
                name: format!("t{i}"),
                columns: vec![ErColumn { name: "id".into(), ty: "int".into(), primary: true, indexed: true }],
            })
            .collect();
        let mut relations: Vec<_> = (0..1000)
            .map(|i| Relation {
                from: format!("t{}", i % 500),
                to: format!("t{}", (i + 1) % 500),
                from_columns: vec!["id".into()],
                to_columns: vec!["id".into()],
                origin: if i % 2 == 0 { Origin::Declared } else { Origin::Inferred(Confidence::High) },
            })
            .collect();
        relations.push(Relation { from: "t0".into(), to: "t0".into(), ..relations[0].clone() });
        relations.push(Relation { from: "ausente".into(), ..relations[0].clone() });
        let layout = mygui_core::er::layout(&tables, &relations);
        let scene = edges(&tables, &relations, &layout);
        assert_eq!(scene.len(), 1002);
        assert!(!scene[0].dashed);
        assert!(scene[1].dashed);
        assert_eq!(scene[1000].points.len(), 4);
        assert!(scene[1001].points.is_empty());
        let c = layout.cards[0];
        let view = [c.x as f32, c.y as f32, c.width as f32 + 48., 60.];
        let visible = layout.cards.iter().filter(|c| intersects(rect(**c), view)).count();
        assert!((1..500).contains(&visible));
        assert!(scene.iter().any(|e| intersects(e.bounds, view)));
        assert!(!intersects(scene[1001].bounds, view));
    }
}
