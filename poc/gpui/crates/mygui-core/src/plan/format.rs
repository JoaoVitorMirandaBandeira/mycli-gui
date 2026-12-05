//! Números em pt-BR, como no diagrama da v1 (mesmo arredondamento do JavaScript).
use crate::num::{js_round, pt_br_text, to_fixed};

/// `152340` → `152,3 mil`; `1692` → `1.692`; nada → `—`.
pub fn fmt_n(n: Option<f64>) -> String {
    let Some(n) = n.filter(|n| n.is_finite()) else { return "—".into() };
    let a = n.abs();
    if a >= 1e9 {
        format!("{} bi", pt_br_text(&to_fixed(n / 1e9, 1)))
    } else if a >= 1e6 {
        format!("{} mi", pt_br_text(&to_fixed(n / 1e6, 1)))
    } else if a >= 1e4 {
        format!("{} mil", pt_br_text(&to_fixed(n / 1e3, 1)))
    } else if a < 10.0 {
        pt_br_text(&to_fixed(n, 2))
    } else {
        pt_br_text(&format!("{}", js_round(n)))
    }
}

/// `0.469` → `46,9%`; abaixo de 0,1% → `<0,1%`.
pub fn pct_s(p: Option<f64>) -> String {
    let Some(p) = p.filter(|p| p.is_finite()) else { return "—".into() };
    if p > 0.0 && p < 0.001 {
        return "<0,1%".into();
    }
    let pct = p * 100.0;
    if !pct.is_finite() {
        return "—".into();
    }
    format!("{}%", pt_br_text(&to_fixed(pct, 1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan;

    #[test]
    fn handles_non_finite_and_overflow_without_panicking() {
        assert_eq!(fmt_n(Some(f64::NAN)), "—");
        assert_eq!(fmt_n(Some(f64::INFINITY)), "—");
        assert_eq!(fmt_n(Some(f64::NEG_INFINITY)), "—");
        assert_eq!(pct_s(Some(f64::NAN)), "—");
        assert_eq!(pct_s(Some(f64::INFINITY)), "—");
        assert_eq!(pct_s(Some(f64::NEG_INFINITY)), "—");
        assert_eq!(pct_s(Some(1e307)), "—");
        let huge = plan::num(Some(&serde_json::json!("1e309")));
        assert_eq!(fmt_n(huge), "—");
        assert_eq!(pct_s(huge), "—");
        assert!(!fmt_n(Some(f64::MAX)).is_empty());
    }

    #[test]
    fn plan_with_overflow_cost_formats_safely() {
        let json = serde_json::json!({
            "query_block": {
                "select_id": 1,
                "table": {
                    "table_name": "t",
                    "access_type": "ALL",
                    "cost_info": { "read_cost": "1e309", "eval_cost": "1e309" }
                }
            }
        });
        let p = plan::parse(&json).unwrap();
        for (n, _) in p.nodes() {
            let _ = fmt_n(n.est.cost);
            let _ = pct_s(Some(n.pct));
        }
    }

    /// Os mesmos números que a v1 mostra (`fmtN` e `pctS` do `index.html`, rodados em Node).
    #[test]
    fn iguala_a_v1() {
        let n = |x: f64| fmt_n(Some(x));
        let p = |x: f64| pct_s(Some(x));
        assert_eq!(n(-12.5), "-12");
        assert_eq!(n(12.5), "13");
        assert_eq!(n(9.995), "9,99");
        assert_eq!(n(-0.001), "-0");
        assert_eq!(n(1234.5), "1.235");
        assert_eq!(n(15000.0), "15 mil");
        assert_eq!(n(152340.0), "152,3 mil");
        assert_eq!(n(999950.0), "1.000 mil");
        assert_eq!(n(1.25e9), "1,3 bi");
        assert_eq!(n(1_000_000.0), "1 mi");
        assert_eq!(n(0.5), "0,5");
        assert_eq!(p(0.0115), "1,1%");
        assert_eq!(p(0.0355), "3,5%");
        assert_eq!(p(0.0125), "1,3%");
        assert_eq!(p(0.469), "46,9%");
        assert_eq!(p(0.00099), "<0,1%");
        assert_eq!(p(0.0), "0%");
        assert_eq!(p(-0.001), "-0,1%");
        assert_eq!(p(1e6), "100.000.000%");
    }
}
