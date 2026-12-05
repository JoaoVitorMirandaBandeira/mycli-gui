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

/// Por que `statement` (uma instrução só) pede confirmação; `None` quando não pede.
pub fn danger_reason(statement: &str) -> Option<&'static str> {
    let command = sql_command(statement);
    if !is_dangerous_command(&command) {
        return None;
    }
    let word = command.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("").to_ascii_lowercase();
    Some(match word.as_str() {
        "drop" => "DROP apaga o objeto e os dados dele de forma definitiva.",
        "truncate" => "TRUNCATE apaga todas as linhas da tabela e não dá para desfazer.",
        "delete" => "DELETE sem WHERE apaga todas as linhas da tabela.",
        _ => "UPDATE sem WHERE altera todas as linhas da tabela.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motivo_por_tipo_de_comando() {
        assert!(danger_reason("DROP TABLE t").unwrap().starts_with("DROP"));
        assert!(danger_reason("  truncate t").unwrap().starts_with("TRUNCATE"));
        assert!(danger_reason("delete from t").unwrap().starts_with("DELETE"));
        assert!(danger_reason("/* x */ UPDATE t SET a = 1").unwrap().starts_with("UPDATE"));
    }

    #[test]
    fn sem_motivo_quando_nao_pede_confirmacao() {
        assert_eq!(danger_reason("DELETE FROM t WHERE id = 1"), None);
        assert_eq!(danger_reason("SELECT 'drop table t'"), None);
        assert_eq!(danger_reason("-- drop table t\nSELECT 1"), None);
        assert_eq!(danger_reason(""), None);
    }

    #[test]
    fn motivo_da_instrucao_apontada_por_danger() {
        // `danger_reason` e `danger` usam a mesma regra: a instrução apontada sempre tem motivo
        let sql = "SELECT 1; UPDATE t SET a = 1; DROP TABLE x";
        let found = danger(sql).unwrap().expect("há comando perigoso");
        assert_eq!(found, "UPDATE t SET a = 1");
        assert!(danger_reason(found).is_some());
    }
}
