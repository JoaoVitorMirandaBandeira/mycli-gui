//! Layout: fluxo de baixo para cima, como no Workbench.
//! Um nested loop vira uma fileira de losangos; a tabela i entra pelo losango i.

use super::model::{Kind, Node, Plan};

const HG: f64 = 40.0;
/// Distância vertical entre níveis do diagrama.
pub const VG: f64 = 64.0;

fn measure(n: &mut Node) {
    n.children.iter_mut().for_each(measure);
    let mut x = 0.0;
    n.cx.clear();
    for (i, c) in n.children.iter().enumerate() {
        if i > 0 {
            x += HG;
        }
        n.cx.push(x);
        x += c.lw;
    }
    let tallest = n.children.iter().map(|c| c.lh).fold(f64::NEG_INFINITY, f64::max);
    if n.kind == Kind::Nl {
        n.lw = x;
        n.lh = Kind::Nl.size().1 + VG + tallest;
        n.ax = n.cx.last().unwrap() + n.children.last().unwrap().ax;
        return;
    }
    let (w, h) = n.kind.size();
    if n.children.is_empty() {
        (n.lw, n.lh, n.ax) = (w, h, w / 2.0);
        return;
    }
    let first = n.cx[0] + n.children[0].ax;
    let ax = if n.children.len() == 1 {
        first
    } else {
        (first + n.cx.last().unwrap() + n.children.last().unwrap().ax) / 2.0
    };
    let (pl, pr) = ((w / 2.0 - ax).max(0.0), (ax + w / 2.0 - x).max(0.0));
    n.cx.iter_mut().for_each(|v| *v += pl);
    n.ax = ax + pl;
    n.lw = x + pl + pr;
    n.lh = h + VG + tallest;
}

fn place(n: &mut Node, x: f64, y: f64) {
    if n.kind == Kind::Nl {
        let d = Kind::Nl.size().1;
        n.diamonds.clear();
        for i in 0..n.children.len() {
            let cx = n.cx[i];
            if i > 0 {
                n.diamonds.push((x + cx + n.children[i].ax, y + d / 2.0));
            }
            place(&mut n.children[i], x + cx, y + d + VG);
        }
        n.x = n.diamonds.last().map_or(x, |p| p.0);
        (n.y, n.w, n.h) = (y, d, d);
        return;
    }
    let (w, h) = n.kind.size();
    (n.x, n.y, n.w, n.h) = (x + n.ax, y, w, h);
    for i in 0..n.children.len() {
        let cx = n.cx[i];
        place(&mut n.children[i], x + cx, y + h + VG);
    }
}

pub(super) fn layout(root: &mut Node) -> (f64, f64) {
    measure(root);
    place(root, 0.0, 0.0);
    (root.lw, root.lh)
}

/// Moldura de derivadas e subqueries: (nó com moldura, retângulo esquerda/topo/largura/altura).
pub fn frames(plan: &Plan) -> Vec<(&Node, [f64; 4])> {
    let mut out = vec![];
    for (n, _) in plan.nodes() {
        if n.frame.is_none() {
            continue;
        }
        let mut inner = vec![];
        n.walk(&mut inner, 0);
        let (mut l, mut t, mut r, mut b) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (m, _) in inner {
            for [a, c, d, e] in m.boxes() {
                (l, t, r, b) = (l.min(a), t.min(c), r.max(d), b.max(e));
            }
        }
        out.push((n, [l - 14.0, t - 24.0, r - l + 28.0, b - t + 38.0]));
    }
    out
}
