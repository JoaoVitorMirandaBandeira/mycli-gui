//! Instrução que pede confirmação antes de rodar. Especificado por `tests/spec/danger.json`.
use std::sync::OnceLock;

use regex::Regex;

use super::SqlParseError;
use super::command::sql_command;
use super::statements::statements;

fn patterns() -> &'static (Regex, Regex, Regex) {
    static RE: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    RE.get_or_init(|| {
        // Fronteira de palavra em ASCII, como o `\b` do JavaScript.
        (
            Regex::new(r"(?i)^(?:drop|truncate)(?-u:\b)").unwrap(),
            Regex::new(r"(?i)^(?:delete|update)(?-u:\b)").unwrap(),
            Regex::new(r"(?i)(?-u:\b)where(?-u:\b)").unwrap(),
        )
    })
}

/// `DROP`, `TRUNCATE` ou `DELETE`/`UPDATE` sem `WHERE`, olhando o comando já sem comentários nem textos.
pub fn is_dangerous_command(command: &str) -> bool {
    let (drop, write, where_) = patterns();
    drop.is_match(command) || (write.is_match(command) && !where_.is_match(command))
}

/// A primeira instrução do script que pede confirmação, sem o delimitador.
pub fn danger(sql: &str) -> Result<Option<&str>, SqlParseError> {
    Ok(statements(sql)?.into_iter().map(|s| &sql[s.from..s.body_end]).find(|s| is_dangerous_command(&sql_command(s))))
}
