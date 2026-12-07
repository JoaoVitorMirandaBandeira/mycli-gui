//! A instrução só lê? Decide se dá para repetir sozinha depois que a conexão caiu (#71): leitura
//! pode repetir uma vez; escrita nunca (o servidor pode ter aplicado antes de a conexão cair).
//! Conservador: na dúvida é escrita.
use std::sync::OnceLock;

use regex::Regex;

use super::command::sql_command;
use super::statements::statements;

fn patterns() -> &'static (Regex, Regex) {
    static RE: OnceLock<(Regex, Regex)> = OnceLock::new();
    RE.get_or_init(|| {
        (
            // o comando de uma instrução só de leitura
            Regex::new(r"(?i)^(?:select|show|explain|describe|desc|with|table|values)(?-u:\b)").unwrap(),
            // o que faz uma "leitura" gravar, travar ou escrever fora do banco
            Regex::new(
                r"(?i)(?-u:\b)(?:insert|update|delete|replace|into|call|for\s+(?:update|share)|lock\s+in\s+share\s+mode)(?-u:\b)",
            )
            .unwrap(),
        )
    })
}

/// Uma instrução (já sem comentários nem textos, como `sql_command`): só leitura?
pub fn is_read_only_command(command: &str) -> bool {
    let (read, write) = patterns();
    let command = command.trim_start_matches(|c: char| c == '(' || c.is_whitespace());
    read.is_match(command) && !write.is_match(command)
}

/// Todas as instruções do script só leem (e há pelo menos uma). Script que não dá para dividir
/// conta como escrita.
pub fn is_read_only(sql: &str) -> bool {
    let Ok(list) = statements(sql) else { return false };
    let mut any = false;
    for s in list {
        let body = &sql[s.from..s.body_end];
        let command = sql_command(body);
        if command.trim().is_empty() {
            continue;
        }
        if !is_read_only_command(&command) {
            return false;
        }
        any = true;
    }
    any
}

/// Pode ir ao servidor numa conexão marcada como somente leitura (#30)? Só leituras e `USE banco`
/// (trocar de banco não escreve). Na dúvida, não: o app recusa sem enviar nada.
pub fn allowed_on_read_only(sql: &str) -> bool {
    let Ok(list) = statements(sql) else { return false };
    list.iter().all(|s| {
        let command = sql_command(&sql[s.from..s.body_end]);
        let command = command.trim();
        command.is_empty() || is_read_only_command(command) || is_use(command)
    })
}

fn is_use(command: &str) -> bool {
    let mut words = command.split_whitespace();
    words.next().is_some_and(|w| w.eq_ignore_ascii_case("use")) && words.next().is_some() && words.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leituras() {
        for sql in [
            "SELECT 1",
            "select * from t where a = 'update' -- delete",
            "  /* nota */ SHOW TABLES;",
            "EXPLAIN SELECT * FROM t",
            "DESCRIBE t",
            "desc t;",
            "(SELECT 1) UNION (SELECT 2)",
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "SELECT updated_at, delete_flag FROM t",
            "SELECT 1; SELECT 2;",
            "DELIMITER $$\nSELECT 1$$",
            "SHOW CREATE TABLE `update`",
        ] {
            assert!(is_read_only(sql), "deveria ser leitura: {sql}");
        }
    }

    #[test]
    fn escritas_e_duvidas() {
        for sql in [
            "",
            "   ;",
            "UPDATE t SET a = 1",
            "INSERT INTO t VALUES (1)",
            "DELETE FROM t",
            "REPLACE INTO t VALUES (1)",
            "CALL p()",
            "CREATE TABLE x (a int)",
            "SET @a = 1",
            "USE db",
            "SELECT 1; UPDATE t SET a = 1",
            "SELECT * FROM t FOR UPDATE",
            "SELECT * FROM t LOCK IN SHARE MODE",
            "SELECT * FROM t INTO OUTFILE '/tmp/x'",
            "SELECT 1 INTO @v",
            "EXPLAIN ANALYZE UPDATE t SET a = 1",
            "WITH c AS (SELECT 1) DELETE FROM t",
        ] {
            assert!(!is_read_only(sql), "deveria ser escrita ou dúvida: {sql:?}");
        }
    }

    #[test]
    fn somente_leitura_aceita_leitura_e_use() {
        for sql in ["SELECT 1", "USE demo", "use `x`; SELECT 1", "-- só comentário", "SHOW TABLES"] {
            assert!(allowed_on_read_only(sql), "deveria passar: {sql:?}");
        }
        for sql in [
            "DELETE FROM t",
            "delete from t where id = 1",
            "SELECT 1; UPDATE t SET a = 1",
            "USE demo; DROP TABLE t",
            "SET @a = 1",
            "SELECT * FROM t FOR UPDATE",
            "CREATE TABLE x (a int)",
            "use",
        ] {
            assert!(!allowed_on_read_only(sql), "deveria recusar: {sql:?}");
        }
    }
}
