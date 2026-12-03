//! Valores do JSON com a semântica do JavaScript da v1.

use serde_json::Value;

use crate::sql::is_js_space;

pub(super) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

pub(super) fn present(v: Option<&Value>) -> Option<&Value> {
    v.filter(|v| !v.is_null())
}

pub(super) fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

pub(super) fn is_object(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_) | Value::Array(_)))
}

/// `"1.50"`, `12`, `"1K"`, `"3M"` (o MySQL usa sufixos em alguns campos).
/// Mesma regra da v1: `-?[\d.]+(e[+-]?\d+)?`, espaços e um sufixo K/M/G/T opcional.
pub fn num(v: Option<&Value>) -> Option<f64> {
    let s = match v? {
        Value::Number(n) => return n.as_f64(),
        Value::String(s) => s.trim_start_matches(is_js_space),
        _ => return None,
    };
    let b = s.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-'));
    let digits = i;
    while b.get(i).is_some_and(|c| c.is_ascii_digit() || *c == b'.') {
        i += 1;
    }
    if i == digits {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        let start = j;
        while b.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if j > start {
            i = j;
        }
    }
    let value = s[..i].parse::<f64>().unwrap_or(f64::NAN);
    let mult = match s[i..].trim_start_matches(is_js_space).bytes().next().map(|c| c.to_ascii_uppercase()) {
        Some(b'K') => 1e3,
        Some(b'M') => 1e6,
        Some(b'G') => 1e9,
        Some(b'T') => 1e12,
        _ => 1.0,
    };
    Some(value * mult)
}
