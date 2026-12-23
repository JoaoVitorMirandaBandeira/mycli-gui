//! Valor do MySQL → texto da célula, usando os metadados da coluna.
use mysql::consts::{ColumnFlags, ColumnType};
use mysql::{Column, Value};

use crate::Row;

/// Charset `binary` no protocolo MySQL/MariaDB.
const BINARY_CHARSET: u16 = 63;

/// Mapeamento de `0x80..=0x9F` do `latin1` do MySQL (Windows-1252 / cp1252).
const CP1252_80_9F: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{02C6}',
    '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}', '\u{0090}', '\u{2018}',
    '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}',
    '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// Indica se os bytes da coluna representam dado binário (`BIT`, `GEOMETRY`, `VECTOR`,
/// `BINARY`/`VARBINARY` e `*BLOB` com charset `63`).
///
/// Colunas numéricas, temporais e `JSON` também trafegam com charset `63` no protocolo texto,
/// mas seus bytes são texto formatado; `VARCHAR`/`TEXT` com collation `*_bin` têm `BINARY_FLAG`
/// mas charset textual (!= `63`), então não são binárias.
pub(crate) fn is_binary(col_type: ColumnType, flags: ColumnFlags, charset: u16) -> bool {
    use ColumnType::*;
    match col_type {
        MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY | MYSQL_TYPE_VECTOR => true,
        MYSQL_TYPE_TINY_BLOB
        | MYSQL_TYPE_MEDIUM_BLOB
        | MYSQL_TYPE_LONG_BLOB
        | MYSQL_TYPE_BLOB
        | MYSQL_TYPE_VARCHAR
        | MYSQL_TYPE_VAR_STRING
        | MYSQL_TYPE_STRING => charset == BINARY_CHARSET || (charset == 0 && flags.contains(ColumnFlags::BINARY_FLAG)),
        _ => false,
    }
}

/// Collations `latin1` do MySQL e MariaDB (incluindo variantes `nopad` do MariaDB).
fn is_latin1(charset: u16) -> bool {
    matches!(charset, 5 | 8 | 15 | 31 | 47 | 48 | 49 | 94 | 1032 | 1071)
}

fn decode_latin1(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len());
    for &byte in b {
        s.push(match byte {
            0x80..=0x9F => CP1252_80_9F[(byte - 0x80) as usize],
            _ => char::from(byte),
        });
    }
    s
}

fn decode_text(b: Vec<u8>, charset: u16) -> Box<str> {
    if is_latin1(charset) && !b.is_ascii() {
        return decode_latin1(&b).into();
    }
    match String::from_utf8(b) {
        Ok(s) => s.into(),
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned().into(),
    }
}

/// Converte uma linha inteira do driver usando os metadados de cada coluna.
pub(crate) fn row_cells(row: mysql::Row) -> Row {
    let cols = row.columns();
    row.unwrap().into_iter().zip(cols.iter()).map(|(v, c)| cell(v, c)).collect()
}

/// `None` é NULL. Colunas binárias viram `0x…`; colunas textuais preservam `\t`, `\r` e `\n`.
pub(crate) fn cell(v: Value, col: &Column) -> Option<Box<str>> {
    match v {
        Value::NULL => None,
        Value::Bytes(b) => Some(if is_binary(col.column_type(), col.flags(), col.character_set()) {
            hex(&b).into()
        } else {
            decode_text(b, col.character_set())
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

    fn col(ty: ColumnType, flags: ColumnFlags, charset: u16) -> Column {
        Column::new(ty).with_flags(flags).with_character_set(charset)
    }

    #[test]
    fn textual_preserva_tab_cr_lf_e_utf8() {
        let varchar = col(ColumnType::MYSQL_TYPE_VAR_STRING, ColumnFlags::empty(), 255);
        let text_bin_collation =
            col(ColumnType::MYSQL_TYPE_BLOB, ColumnFlags::BLOB_FLAG | ColumnFlags::BINARY_FLAG, 255);
        let json = col(ColumnType::MYSQL_TYPE_JSON, ColumnFlags::BLOB_FLAG | ColumnFlags::BINARY_FLAG, 63);
        let date = col(ColumnType::MYSQL_TYPE_DATE, ColumnFlags::BINARY_FLAG, 63);
        let int_col = col(ColumnType::MYSQL_TYPE_LONG, ColumnFlags::empty(), 63);

        assert_eq!(cell(Value::NULL, &varchar), None);
        assert_eq!(cell(Value::Bytes(b"abc".to_vec()), &varchar).as_deref(), Some("abc"));
        assert_eq!(cell(Value::Bytes(b"a\tb".to_vec()), &varchar).as_deref(), Some("a\tb"));
        assert_eq!(cell(Value::Bytes(b"a\rb".to_vec()), &varchar).as_deref(), Some("a\rb"));
        assert_eq!(cell(Value::Bytes(b"a\nb".to_vec()), &varchar).as_deref(), Some("a\nb"));
        assert_eq!(cell(Value::Bytes("ação\t\r\n€".as_bytes().to_vec()), &varchar).as_deref(), Some("ação\t\r\n€"));
        assert_eq!(cell(Value::Bytes(b"x\ty\rz".to_vec()), &text_bin_collation).as_deref(), Some("x\ty\rz"));
        assert_eq!(cell(Value::Bytes(br#"{"a":"x\ty"}"#.to_vec()), &json).as_deref(), Some(r#"{"a":"x\ty"}"#));
        assert_eq!(cell(Value::Bytes(b"2026-01-02".to_vec()), &date).as_deref(), Some("2026-01-02"));
        assert_eq!(cell(Value::Bytes(b"42".to_vec()), &int_col).as_deref(), Some("42"));
    }

    #[test]
    fn binario_sempre_formata_em_hex() {
        let binary = col(ColumnType::MYSQL_TYPE_STRING, ColumnFlags::BINARY_FLAG, 63);
        let varbinary = col(ColumnType::MYSQL_TYPE_VAR_STRING, ColumnFlags::BINARY_FLAG, 63);
        let blob = col(ColumnType::MYSQL_TYPE_BLOB, ColumnFlags::BLOB_FLAG | ColumnFlags::BINARY_FLAG, 63);
        let bit = col(ColumnType::MYSQL_TYPE_BIT, ColumnFlags::UNSIGNED_FLAG, 63);
        let geom = col(ColumnType::MYSQL_TYPE_GEOMETRY, ColumnFlags::BLOB_FLAG | ColumnFlags::BINARY_FLAG, 63);

        assert_eq!(cell(Value::Bytes(vec![0, 255]), &varbinary).as_deref(), Some("0x00ff"));
        assert_eq!(cell(Value::Bytes(vec![0x00, b'\n', 0x01]), &varbinary).as_deref(), Some("0x000a01"));
        assert_eq!(cell(Value::Bytes(b"AB".to_vec()), &binary).as_deref(), Some("0x4142"));
        assert_eq!(cell(Value::Bytes(b"A\nB".to_vec()), &blob).as_deref(), Some("0x410a42"));
        assert_eq!(cell(Value::Bytes(vec![0x41]), &bit).as_deref(), Some("0x41"));
        assert_eq!(cell(Value::Bytes(vec![0x00]), &bit).as_deref(), Some("0x00"));
        assert_eq!(cell(Value::Bytes(vec![1, 2, 3]), &geom).as_deref(), Some("0x010203"));
    }

    #[test]
    fn charset_nao_utf8_nao_vira_hex() {
        let latin1 = col(ColumnType::MYSQL_TYPE_VAR_STRING, ColumnFlags::empty(), 8);
        let latin1_bytes = vec![b'a', 0xE7, 0xE3, b'o', b' ', 0x80];
        assert_eq!(cell(Value::Bytes(latin1_bytes), &latin1).as_deref(), Some("ação €"));

        // Outro charset não-UTF8 faz fallback lossy sem virar 0x…
        let other = col(ColumnType::MYSQL_TYPE_VAR_STRING, ColumnFlags::empty(), 9);
        let res = cell(Value::Bytes(vec![b'a', 0xFF, b'b']), &other).unwrap();
        assert!(!res.starts_with("0x"), "{res}");
        assert_eq!(&*res, "a\u{FFFD}b");
    }
}
