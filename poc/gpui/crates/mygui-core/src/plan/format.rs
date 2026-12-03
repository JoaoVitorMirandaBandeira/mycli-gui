//! Números em pt-BR, como no diagrama da v1.

/// Formata com até 2 casas decimais, separador de milhar `.` e decimal `,`.
fn pt_br(x: f64) -> String {
    if !x.is_finite() {
        return "—".into();
    }
    let rounded = round_to(x, 2);
    if !rounded.is_finite() {
        return "—".into();
    }
    let neg = rounded < 0.0;
    let text = format!("{:.2}", rounded.abs());
    let Some((int, frac)) = text.split_once('.') else {
        return "—".into();
    };
    let frac = frac.trim_end_matches('0');
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push('.');
        }
        grouped.push(c);
    }
    format!("{}{grouped}{}{frac}", if neg && rounded != 0.0 { "-" } else { "" }, if frac.is_empty() { "" } else { "," })
}

fn round_to(x: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    let scaled = x * m;
    if scaled.is_finite() { scaled.round() / m } else { x }
}

/// `152340` → `152,3 mil`; `1692` → `1.692`; nada → `—`.
pub fn fmt_n(n: Option<f64>) -> String {
    let Some(n) = n.filter(|n| n.is_finite()) else { return "—".into() };
    let a = n.abs();
    let short = |x: f64| pt_br(round_to(x, 1));
    if a >= 1e9 {
        format!("{} bi", short(n / 1e9))
    } else if a >= 1e6 {
        format!("{} mi", short(n / 1e6))
    } else if a >= 1e4 {
        format!("{} mil", short(n / 1e3))
    } else if a < 10.0 {
        pt_br(round_to(n, 2))
    } else {
        pt_br(n.round())
    }
}

/// `0.469` → `46,9%`; abaixo de 0,1% → `<0,1%`.
pub fn pct_s(p: Option<f64>) -> String {
    let Some(p) = p.filter(|p| p.is_finite()) else { return "—".into() };
    if p > 0.0 && p < 0.001 {
        "<0,1%".into()
    } else {
        let pct = p * 100.0;
        if !pct.is_finite() {
            return "—".into();
        }
        format!("{}%", pt_br(round_to(pct, 1)))
    }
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
}
