//! Parte de cada nó no custo total.

use super::model::{Kind, Node};

/// Linhas que saem do nó para quem o consome (a espessura e o rótulo da seta).
pub fn out_rows(n: &Node) -> Option<f64> {
    match n.kind {
        Kind::Table => n.est.rows,
        Kind::Nl => n.children.last().and_then(out_rows),
        _ => n.est.rows.or_else(|| n.children.iter().find(|c| !c.sub).and_then(out_rows)),
    }
}

/// Parte de cada nó no custo. Uma subquery dependente roda uma vez por linha de fora:
/// o custo dela conta multiplicado.
pub(super) fn analyze(root: &mut Node) -> f64 {
    fn visit(n: &mut Node, mut m: f64, parent_rows: Option<Option<f64>>, total: &mut f64) {
        if n.kind == Kind::Block
            && n.dependent
            && let Some(Some(runs)) = parent_rows
            && runs > 1.0
        {
            m *= runs;
        }
        n.mult = m;
        n.share = if n.kind == Kind::Table { n.est.cost.filter(|c| c.is_finite()).unwrap_or(0.0) * m } else { 0.0 };
        *total += n.share;
        let rows = out_rows(n);
        for c in &mut n.children {
            visit(c, m, Some(rows), total);
        }
    }
    fn share(n: &mut Node, total: f64) {
        n.pct = if total != 0.0 && total.is_finite() && n.share.is_finite() { n.share / total } else { 0.0 };
        n.children.iter_mut().for_each(|c| share(c, total));
    }
    let mut total = 0.0;
    visit(root, 1.0, None, &mut total);
    share(root, total);
    total
}
