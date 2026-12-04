//! Divisão do script em instruções, com `DELIMITER` e rotinas (`BEGIN … END`).

use std::sync::OnceLock;

use regex::Regex;

use super::SqlParseError;
use super::command::sql_command_with_mode;
use super::lexer::*;

/// Uma instrução: `from..to` inclui o delimitador; `body_end` é o fim do último token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Statement<'a> {
    pub from: usize,
    pub body_end: usize,
    pub to: usize,
    pub delimiter: &'a str,
}

fn routine() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let ws = r"[\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";
        let nws = r"[^\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}@()]";
        // Fronteira de palavra em ASCII, como o \b do JavaScript.
        let b = r"(?-u:\b)";
        Regex::new(&format!(
            r"(?i)^(?:begin{ws}+not{ws}+atomic{b}|create{ws}+(?:or{ws}+replace{ws}+)?(?:definer{ws}*={ws}*{nws}+(?:{ws}*@{ws}*{nws}+|{ws}*\({ws}*\))?{ws}+)?(?:aggregate{ws}+)?(?:procedure|function|trigger|event){b})"
        ))
        .expect("expressão da rotina")
    })
}

fn routine_head(s: &str) -> bool {
    let word = |w: &str| {
        starts_with_ci(s, 0, w) && !s.as_bytes().get(w.len()).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
    };
    word("begin") || word("create") || is_directive_open(s, 0)
}

/// Divide o script em instruções, com `DELIMITER` e rotinas.
pub fn statements(sql: &str) -> Result<Vec<Statement<'_>>, SqlParseError> {
    statements_with_mode(sql, false)
}

pub(super) fn statements_with_mode(sql: &str, no_backslash_escapes: bool) -> Result<Vec<Statement<'_>>, SqlParseError> {
    let mut ranges = Vec::new();
    let mut delimiter: &str = ";";
    let (mut from, mut body_end): (Option<usize>, usize) = (None, 0);
    fn add<'s>(
        sql: &'s str,
        ranges: &mut Vec<Statement<'s>>,
        from: &mut Option<usize>,
        body_end: usize,
        to: usize,
        delimiter: &'s str,
        no_backslash_escapes: bool,
    ) -> Result<(), SqlParseError> {
        let Some(start) = from.take() else { return Ok(()) };
        // Um corpo sem delimitador próprio nunca deve virar uma série de comandos avulsos.
        let head_end = sql[start..].char_indices().nth(8).map_or(sql.len(), |(k, _)| start + k);
        if delimiter == ";"
            && routine_head(&sql[start..head_end])
            && routine().is_match(&sql_command_with_mode(&sql[start..body_end], no_backslash_escapes))
        {
            return Err(SqlParseError("Use DELIMITER para executar a definição inteira da rotina".into()));
        }
        ranges.push(Statement { from: start, body_end, to, delimiter });
        Ok(())
    }
    let mut i = 0;
    while i < sql.len() {
        if (i == 0 || sql.as_bytes()[i - 1] == b'\n')
            && let Some((end, argument)) = delimiter_line(sql, i)
        {
            let argument = trim_js(argument);
            let b = argument.as_bytes();
            let value = if b.len() >= 2 && matches!(b[0], b'\'' | b'"' | b'`') && b[b.len() - 1] == b[0] {
                &argument[1..argument.len() - 1]
            } else {
                argument
            };
            if from.is_some() || value.is_empty() || value.chars().any(|c| is_js_space(c) || "\\'\"`".contains(c)) {
                return Err(SqlParseError("DELIMITER inválido ou fora do início de uma instrução".into()));
            }
            delimiter = value;
            i = end;
            continue;
        }
        if sql[i..].starts_with(delimiter) {
            add(sql, &mut ranges, &mut from, body_end, i + delimiter.len(), delimiter, no_backslash_escapes)?;
            i += delimiter.len();
            continue;
        }
        if let Some(end) = trivia(sql, i) {
            i = end;
            continue;
        }
        from.get_or_insert(i);
        let token = quoted_with_mode(sql, i, no_backslash_escapes)
            .or_else(|| directive(sql, i, no_backslash_escapes).map(|(end, _)| end))
            .or_else(|| if delimiter == ";" { plain(sql, i) } else { None });
        i = token.unwrap_or_else(|| i + char_at(sql, i).map_or(1, char::len_utf8));
        body_end = i;
    }
    if from.is_some() && delimiter != ";" {
        return Err(SqlParseError(format!("Falta o delimitador {delimiter} no fim da instrução")));
    }
    add(sql, &mut ranges, &mut from, body_end, body_end, delimiter, no_backslash_escapes)?;
    Ok(ranges)
}
