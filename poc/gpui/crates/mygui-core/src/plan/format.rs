//! Números em pt-BR, como no diagrama da v1.

/// Formata com até 2 casas decimais, separador de milhar `.` e decimal `,`.
fn pt_br(x: f64) -> String {
    let rounded = (x * 100.0).round() / 100.0;
    let neg = rounded < 0.0;
    let text = format!("{:.2}", rounded.abs());
    let (int, frac) = text.split_once('.').unwrap();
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
    (x * m).round() / m
}

/// `152340` → `152,3 mil`; `1692` → `1.692`; nada → `—`.
pub fn fmt_n(n: Option<f64>) -> String {
    let Some(n) = n.filter(|n| !n.is_nan()) else { return "—".into() };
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
    match p {
        None => "—".into(),
        Some(p) if p > 0.0 && p < 0.001 => "<0,1%".into(),
        Some(p) => format!("{}%", pt_br(round_to(p * 100.0, 1))),
    }
}
