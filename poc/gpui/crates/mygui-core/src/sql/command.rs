//! O comando normalizado, para o histórico e para agrupar consultas iguais.

use super::lexer::{char_at, directive, plain, quoted, trim_js, trivia};

/// O comando sem comentários comuns e com textos trocados por `?`.
pub fn sql_command(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let (mut start, mut i) = (0, 0);
    while i < sql.len() {
        let token = if let Some(end) = trivia(sql, i) {
            Some((end, " ".to_string()))
        } else if let Some(end) = quoted(sql, i) {
            Some((end, "?".to_string()))
        } else {
            directive(sql, i).map(|(end, body)| (end, format!(" {} ", sql_command(body))))
        };
        match token {
            Some((end, text)) => {
                out.push_str(&sql[start..i]);
                out.push_str(&text);
                start = end;
                i = end;
            }
            None => i = plain(sql, i).unwrap_or_else(|| i + char_at(sql, i).map_or(1, char::len_utf8)),
        }
    }
    out.push_str(&sql[start..]);
    trim_js(&out).to_string()
}
