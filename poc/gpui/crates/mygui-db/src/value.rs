//! Valor do MySQL → texto da célula, como a v1 mostra.
use mysql::Value;

/// `None` é NULL. Bytes que não são texto legível viram `0x…`.
pub(crate) fn cell(v: Value) -> Option<Box<str>> {
    match v {
        Value::NULL => None,
        Value::Bytes(b) => Some(match String::from_utf8(b) {
            Ok(s) if s.contains('\n') || !s.chars().any(char::is_control) => s.into(),
            Ok(s) => hex(s.as_bytes()).into(),
            Err(e) => hex(e.as_bytes()).into(),
        }),
        Value::Int(i) => Some(i.to_string().into()),
        Value::UInt(u) => Some(u.to_string().into()),
        Value::Float(f) => Some(f.to_string().into()),
        Value::Double(f) => Some(f.to_string().into()),
        Value::Date(y, mo, d, h, mi, s, us) => Some(
            if us > 0 {
                format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}")
            } else {
                format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
            }
            .into(),
        ),
        Value::Time(neg, d, h, mi, s, us) => {
            let sign = if neg { "-" } else { "" };
            let hours = d * 24 + u32::from(h);
            Some(
                if us > 0 {
                    format!("{sign}{hours:02}:{mi:02}:{s:02}.{us:06}")
                } else {
                    format!("{sign}{hours:02}:{mi:02}:{s:02}")
                }
                .into(),
            )
        }
    }
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(2 + b.len() * 2);
    s.push_str("0x");
    for x in b {
        _ = write!(s, "{x:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_like_v1() {
        assert_eq!(cell(Value::NULL), None);
        assert_eq!(cell(Value::Bytes(b"abc".to_vec())).as_deref(), Some("abc"));
        assert_eq!(cell(Value::Bytes(b"a\nb".to_vec())).as_deref(), Some("a\nb"));
        assert_eq!(cell(Value::Bytes(vec![0, 255])).as_deref(), Some("0x00ff"));
    }
}
