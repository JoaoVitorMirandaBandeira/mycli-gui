//! Números como a v1 (JavaScript) os arredonda e escreve: `toFixed`, `Math.round` e
//! `Intl.NumberFormat('pt-BR')`. Para a paridade, o arredondamento tem que ser o mesmo.

/// `Number.prototype.toFixed(digits)` para um número finito: o valor exato do `f64` arredondado
/// para `digits` casas, com a metade para cima em módulo. `(0.25).toFixed(1)` é `"0.3"` e
/// `(1.15).toFixed(1)` é `"1.1"` (o `f64` de 1.15 está abaixo do empate).
pub fn to_fixed(x: f64, digits: usize) -> String {
    // Um empate exato no dígito `digits + 1` tem expansão decimal curta; 60 casas bastam para vê-lo.
    let exact = format!("{:.60}", x.abs());
    let (int, frac) = exact.split_once('.').unwrap_or((&exact, ""));
    let mut ds: Vec<u8> = int.bytes().chain(frac.bytes().take(digits)).map(|b| b - b'0').collect();
    let mut int_len = int.len();
    if frac.as_bytes().get(digits).is_some_and(|&d| d >= b'5') {
        let mut i = ds.len();
        loop {
            if i == 0 {
                ds.insert(0, 1);
                int_len += 1;
                break;
            }
            i -= 1;
            if ds[i] == 9 {
                ds[i] = 0;
            } else {
                ds[i] += 1;
                break;
            }
        }
    }
    let digit = |d: &u8| char::from(b'0' + d);
    let mut out = String::new();
    if x < 0.0 {
        out.push('-');
    }
    out.extend(ds[..int_len].iter().map(digit));
    if digits > 0 {
        out.push('.');
        out.extend(ds[int_len..].iter().map(digit));
    }
    out
}

/// `Math.round`: a metade vai para cima, inclusive em negativos (`-12.5` vira `-12`).
pub fn js_round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// Texto de um número já arredondado, no formato do `Intl.NumberFormat('pt-BR')` com até 2
/// casas: milhar com `.`, decimal com `,`, zeros finais cortados. `-0.00` vira `-0`, como no Intl.
pub fn pt_br_text(s: &str) -> String {
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let frac = frac.trim_end_matches('0');
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push('.');
        }
        grouped.push(c);
    }
    let sign = if neg { "-" } else { "" };
    let comma = if frac.is_empty() { "" } else { "," };
    format!("{sign}{grouped}{comma}{frac}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_fixed_como_o_javascript() {
        assert_eq!(to_fixed(0.25, 1), "0.3");
        assert_eq!(to_fixed(1.15, 1), "1.1");
        assert_eq!(to_fixed(0.0115 * 100.0, 1), "1.1");
        assert_eq!(to_fixed(9.995, 2), "9.99");
        assert_eq!(to_fixed(-0.001, 2), "-0.00");
        assert_eq!(to_fixed(-0.0, 1), "0.0");
        assert_eq!(to_fixed(9.96, 1), "10.0");
        assert_eq!(to_fixed(99.99, 1), "100.0");
    }

    #[test]
    fn math_round_empata_para_cima() {
        assert_eq!(js_round(-12.5), -12.0);
        assert_eq!(js_round(12.5), 13.0);
        assert_eq!(js_round(-12.4), -12.0);
    }

    #[test]
    fn texto_pt_br_agrupa_e_corta_zeros() {
        assert_eq!(pt_br_text("1234.5"), "1.234,5");
        assert_eq!(pt_br_text("-1000"), "-1.000");
        assert_eq!(pt_br_text("1.50"), "1,5");
        assert_eq!(pt_br_text("-0.00"), "-0");
    }
}
