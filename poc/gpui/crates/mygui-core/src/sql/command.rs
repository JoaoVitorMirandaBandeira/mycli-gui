//! O comando normalizado, para o histórico e para agrupar consultas iguais.

use super::lexer::{char_at, directive, directive_body_start, plain, quoted, trivia};

struct Frame<'a> {
    sql: &'a str,
    i: usize,
    /// Já produziu algum trecho fora de espaço neste nível?
    has_content: bool,
    /// Dentro do corpo de uma diretiva já sabemos que não existe `*/`.
    in_directive: bool,
}

/// O comando sem comentários comuns e com textos trocados por `?`.
pub fn sql_command(sql: &str) -> String {
    sql_command_with_mode(sql, false)
}

pub(super) fn sql_command_with_mode(sql: &str, no_backslash_escapes: bool) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut frames = vec![Frame { sql, i: 0, has_content: false, in_directive: false }];
    let mut pending_spaces: usize = 0;

    while let Some(f) = frames.last_mut() {
        if f.i >= f.sql.len() {
            let had_content = f.has_content;
            frames.pop();
            if had_content {
                pending_spaces = 0;
            }
            if let Some(parent) = frames.last_mut() {
                if had_content {
                    parent.has_content = true;
                    pending_spaces = 1;
                } else if parent.has_content {
                    pending_spaces += 1;
                }
            }
            continue;
        }

        let s = f.sql;
        let i = f.i;
        if let Some(end) = trivia(s, i) {
            if f.has_content {
                pending_spaces += 1;
            }
            f.i = end;
        } else if let Some(end) = quoted(s, i, no_backslash_escapes) {
            if pending_spaces > 0 {
                out.extend(std::iter::repeat_n(' ', pending_spaces));
                pending_spaces = 0;
            }
            out.push('?');
            f.has_content = true;
            f.i = end;
        } else if let Some((end, body)) = if f.in_directive {
            directive_body_start(s, i).map(|j| (s.len(), &s[j..]))
        } else {
            directive(s, i, no_backslash_escapes)
        } {
            if !f.has_content && end == s.len() {
                f.sql = body;
                f.i = 0;
                f.in_directive = true;
            } else {
                if f.has_content {
                    pending_spaces += 1;
                }
                f.i = end;
                frames.push(Frame { sql: body, i: 0, has_content: false, in_directive: true });
            }
        } else {
            let end = plain(s, i).unwrap_or_else(|| i + char_at(s, i).map_or(1, char::len_utf8));
            if pending_spaces > 0 {
                out.extend(std::iter::repeat_n(' ', pending_spaces));
                pending_spaces = 0;
            }
            out.push_str(&s[i..end]);
            f.has_content = true;
            f.i = end;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deeply_nested_directives_do_not_overflow_or_blow_up() {
        assert_eq!(sql_command(&"/*!".repeat(50_000)), "");
        assert_eq!(sql_command(&format!("{}*/", "/*!".repeat(50_000))), "");
        assert_eq!(sql_command(&format!("SELECT {}x", "/*!".repeat(50_000))), "SELECT  x");
        let interleaved = "a /*! ".repeat(20_000);
        let res = sql_command(&interleaved);
        assert!(res.starts_with("a  a  a"));
    }

    #[test]
    fn nested_directive_spacing_cases() {
        assert_eq!(sql_command("SELECT /*!*/ FROM t"), "SELECT    FROM t");
        assert_eq!(sql_command("SELECT /*! /*! x */ */ FROM t"), "SELECT  x  */ FROM t");
        assert_eq!(sql_command("SELECT /*! a /*! */ FROM t"), "SELECT  a  FROM t");
        assert_eq!(sql_command("SELECT /*! a */"), "SELECT  a");
        assert_eq!(sql_command("SELECT /*! -- c\n /*! x */ FROM t"), "SELECT  x  FROM t");
    }
}
