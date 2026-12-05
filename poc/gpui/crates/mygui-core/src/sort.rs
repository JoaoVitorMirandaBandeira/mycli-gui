//! Ordenação das células do resultado ao clicar no cabeçalho (o `cmp` da v1).
//!
//! NULL vai por último na ordem crescente; dois valores que parecem número são comparados como
//! número (mesmo vindos como texto); o resto, como texto sem diferenciar maiúsculas, com
//! sequências de dígitos em ordem natural (`a2` antes de `a10`).
use std::cmp::Ordering;

/// Número decimal simples (`-12`, `3.50`), como `/^-?\d+(\.\d+)?$/` da v1.
fn number(s: &str) -> Option<f64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = digits.split_once('.').map_or((digits, None), |(i, f)| (i, Some(f)));
    let all_digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    (all_digits(int) && frac.is_none_or(all_digits)).then(|| s.parse().ok()).flatten()
}

/// Compara o texto sem diferenciar maiúsculas e com os números dentro dele em ordem natural.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut run = String::new();
                    while let Some(c) = it.next_if(char::is_ascii_digit) {
                        run.push(c);
                    }
                    run
                };
                let (ra, rb) = (take(&mut a), take(&mut b));
                let (ta, tb) = (ra.trim_start_matches('0'), rb.trim_start_matches('0'));
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                a.next();
                b.next();
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Ordem crescente de duas células (`None` é NULL).
pub fn cmp_cells(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => match (number(x), number(y)) {
            (Some(nx), Some(ny)) => nx.total_cmp(&ny),
            _ => natural(x, y),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(mut v: Vec<Option<&str>>) -> Vec<Option<&str>> {
        v.sort_by(|a, b| cmp_cells(*a, *b));
        v
    }

    #[test]
    fn numbers_compare_as_numbers_even_as_text() {
        assert_eq!(sorted(vec![Some("10"), Some("9"), Some("-1"), Some("2.5")]), [
            Some("-1"),
            Some("2.5"),
            Some("9"),
            Some("10")
        ]);
    }

    #[test]
    fn null_goes_last_ascending() {
        assert_eq!(sorted(vec![None, Some("b"), Some("a")]), [Some("a"), Some("b"), None]);
    }

    #[test]
    fn text_is_case_insensitive_and_natural() {
        assert_eq!(sorted(vec![Some("a10"), Some("B"), Some("a2"), Some("A1")]), [
            Some("A1"),
            Some("a2"),
            Some("a10"),
            Some("B")
        ]);
    }

    #[test]
    fn mixed_number_and_text_fall_back_to_text() {
        assert_eq!(cmp_cells(Some("12"), Some("abc")), Ordering::Less);
        assert_eq!(cmp_cells(Some("1.2.3"), Some("1.10")), Ordering::Less);
    }
}
