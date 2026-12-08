//! A instrução só lê? Decide se dá para repetir sozinha depois que a conexão caiu (#71): leitura
//! pode repetir uma vez; escrita nunca (o servidor pode ter aplicado antes de a conexão cair).
//! Conservador: na dúvida é escrita.
use std::sync::OnceLock;

use regex::Regex;

use super::command::{sql_command, sql_command_with_mode};
use super::lexer::{Quotes, char_at, quoted_closed, trivia};
use super::statements::{statements, statements_with_mode};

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
///
/// O texto é dividido nas três leituras de barra invertida (padrão, `NO_BACKSLASH_ESCAPES` e
/// `ANSI_QUOTES`): sob `NO_BACKSLASH_ESCAPES`, `'a\'; DELETE …` fecha o texto no `\'` e o
/// `DELETE` vira outra instrução. Se qualquer leitura achar instrução não permitida, recusa. O
/// filtro é textual: uma função armazenada que escreve, chamada dentro de um `SELECT`, passa.
pub fn allowed_on_read_only(sql: &str) -> bool {
    Quotes::ALL.into_iter().all(|mode| allowed_in_mode(sql, mode))
}

/// Uma única instrução de leitura, para quem não é o usuário (o modo MCP, #41). Mais estrito que
/// [`allowed_on_read_only`]:
/// - uma instrução só, sem `USE` nem `DELIMITER`, e nenhum `;` no comando já sem comentários: com
///   `CLIENT_MULTI_STATEMENTS`, um `SET SESSION TRANSACTION READ WRITE` no meio do lote desligaria a
///   trava do servidor;
/// - nada de comentário executável (`/*! … */`, `/*M! … */`) nem de dica do otimizador (`/*+ … */`:
///   `SET_VAR`, `MAX_EXECUTION_TIME` passariam por cima do teto da sessão);
/// - nada que trave, durma, espere a réplica, leia arquivo do servidor ou mude a sessão (`SLEEP`,
///   `BENCHMARK`, `GET_LOCK`, `MASTER_GTID_WAIT`, `LOAD_FILE`, `:=`, `EXPLAIN ANALYZE`…), nem chamada
///   de função com nome entre aspas ou crases (`` `SLEEP`(1) `` é o mesmo `SLEEP`);
/// - nenhum texto, identificador entre aspas ou comentário sem fechar.
///
/// Validado nas três leituras de barra invertida (padrão, `NO_BACKSLASH_ESCAPES` e `ANSI_QUOTES`, em
/// que `\` escapa em `'…'` e não em `"…"`): se qualquer uma discordar, recusa.
pub fn is_single_read_only(sql: &str) -> bool {
    let lower = sql.to_ascii_lowercase();
    if ["/*!", "/*m!", "/*+", "set_var"].iter().any(|bad| lower.contains(bad))
        || lower.lines().any(|l| l.trim_start().starts_with("delimiter"))
    {
        return false;
    }
    Quotes::ALL.into_iter().all(|mode| {
        if has_unclosed(sql, mode) {
            return false;
        }
        let Ok(list) = statements_with_mode(sql, mode) else { return false };
        let commands: Vec<String> = list
            .iter()
            .map(|s| sql_command_with_mode(&sql[s.from..s.body_end], mode).trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        let [command] = commands.as_slice() else { return false };
        is_read_only_command(command) && !command.contains(';') && !unsafe_for_others().is_match(command)
    })
}

/// Algum texto, identificador entre aspas ou comentário `/* … */` fica aberto até o fim?
fn has_unclosed(sql: &str, mode: Quotes) -> bool {
    let mut i = 0;
    while i < sql.len() {
        if sql[i..].starts_with("/*") && !sql[i + 2..].contains("*/") {
            return true;
        }
        if let Some(end) = trivia(sql, i) {
            i = end;
        } else if let Some((end, closed)) = quoted_closed(sql, i, mode) {
            if !closed {
                return true;
            }
            i = end;
        } else {
            i += char_at(sql, i).map_or(1, char::len_utf8);
        }
    }
    false
}

fn unsafe_for_others() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i):=|\?\s*\(|(?-u:\b)(?:sleep|benchmark|get_lock|release_lock|release_all_locks|is_free_lock|is_used_lock|load_file|master_pos_wait|source_pos_wait|master_gtid_wait|wait_for_executed_gtid_set|wait_until_sql_thread_after_gtids|outfile|dumpfile|analyze)(?-u:\b)",
        )
        .unwrap()
    })
}

fn allowed_in_mode(sql: &str, mode: Quotes) -> bool {
    let Ok(list) = statements_with_mode(sql, mode) else { return false };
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
        for sql in [
            "SELECT 1",
            "USE demo",
            "use `x`; SELECT 1",
            "-- só comentário",
            "SHOW TABLES",
            // barra invertida dobrada: o texto termina no mesmo lugar nos dois modos
            "SELECT 'a\\\\'",
            "SELECT 'it''s'",
        ] {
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
            // com NO_BACKSLASH_ESCAPES o `\'` fecha o texto e o DELETE é outra instrução
            "SELECT 'a\\'; DELETE FROM t; -- '",
            "SELECT \"a\\\"; DELETE FROM t; -- \"",
            // sob ANSI_QUOTES o `\'` escapa e o `\"` não: o DELETE é outra instrução
            "SELECT '\\'', 1 AS \"a\\\"; DELETE FROM t; -- \"",
        ] {
            assert!(!allowed_on_read_only(sql), "deveria recusar: {sql:?}");
        }
    }

    #[test]
    fn uma_leitura_so_para_o_mcp() {
        for sql in [
            "SELECT 1",
            "SELECT 1;",
            "  -- nota\nSHOW TABLES",
            "SELECT 'a\\\\'",
            "SELECT 'it''s' AS x",
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "SELECT `id`, `nome` FROM `pedidos` WHERE `id` IN (1, 2)",
            "SELECT COUNT(*) FROM `db`.`t`",
            "SELECT 'a\"b', \"x\" FROM t",
            "SELECT 1 /* nota */",
            "SELECT 'MASTER_GTID_WAIT'",
        ] {
            assert!(is_single_read_only(sql), "deveria passar: {sql:?}");
        }
        for sql in [
            "",
            "SELECT 1; SELECT 2",
            "USE demo",
            "SET SESSION TRANSACTION READ WRITE",
            "SELECT 1; SET SESSION TRANSACTION READ WRITE",
            "SELECT 1 INTO OUTFILE '/tmp/x'",
            "SELECT 1 INTO DUMPFILE '/tmp/x'",
            "SELECT 1 /*! ; DELETE FROM t */",
            "SELECT 1 /*M!100000 ; DELETE FROM t */",
            "SELECT 'a\\'; SET SESSION TRANSACTION READ WRITE; DELETE FROM pedidos WHERE id=1; -- '",
            "SELECT 1 AS \"a\\\"; SET SESSION TRANSACTION READ WRITE; DELETE FROM pedidos; -- \"",
            "SELECT 'a\\'; SELECT 1 INTO OUTFILE '/tmp/x'; -- '",
            "SELECT '\\' INTO OUTFILE '/tmp/x' -- '",
            "SELECT 1 /*! ; SET SESSION TRANSACTION READ WRITE; PREPARE s FROM 'x'; EXECUTE s */",
            "DELIMITER //\nSELECT 1; DROP TABLE t//",
            "SELECT SLEEP(60)",
            "SELECT BENCHMARK(1000000, MD5('x'))",
            "SELECT GET_LOCK('k', 10)",
            "SELECT RELEASE_LOCK('k')",
            "SELECT RELEASE_ALL_LOCKS()",
            "SELECT LOAD_FILE('/etc/passwd')",
            "SELECT @x := 1",
            "EXPLAIN ANALYZE SELECT 1",
            "SELECT /*+ SET_VAR(sql_mode = 'NO_BACKSLASH_ESCAPES') */ 1",
            "PREPARE s FROM 'SELECT 1'",
            "EXECUTE s",
            // função proibida com o nome entre crases ou aspas (`SLEEP`(1) é o mesmo SLEEP)
            "SELECT `LOAD_FILE`('/etc/hostname')",
            "SELECT LENGTH(`LOAD_FILE`('/etc/passwd'))",
            "SELECT `SLEEP`(0.2)",
            "SELECT `sleep` (1)",
            "SELECT `SLEEP`/**/(1)",
            "SELECT `BENCHMARK`(1000, MD5('a'))",
            "SELECT `GET_LOCK`('k', 1)",
            "SELECT `IS_USED_LOCK`('k')",
            "SELECT `RELEASE_ALL_LOCKS`()",
            "VALUES ROW(`SLEEP`(10))",
            "(((SELECT `SLEEP`(60))))",
            "SELECT \"SLEEP\"(1)",
            "SELECT `db`.`f`(1)",
            // dica do otimizador passaria por cima do teto de 30 s da sessão
            "SELECT /*+ MAX_EXECUTION_TIME(2147483647) */ 1",
            "SELECT /*+ MAX_EXECUTION_TIME(2147483647) */ `SLEEP`(600)",
            "SELECT /*+ BKA(t) */ * FROM t",
            // espera de GTID trava a conexão até o tempo-limite
            "SELECT MASTER_GTID_WAIT('0-1-999999', 0.2)",
            "SELECT WAIT_FOR_EXECUTED_GTID_SET('aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1', 60)",
            "SELECT WAIT_UNTIL_SQL_THREAD_AFTER_GTIDS('aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:1', 60)",
            // aspas mistas: sob ANSI_QUOTES a `\` escapa em '…' e não em "…"
            "SELECT '\\'', 1 AS \"a\\\"; SET SESSION TRANSACTION READ WRITE; DROP TABLE t; -- \"",
            "SELECT '\\'', \"a\\\" INTO OUTFILE '/tmp/x' -- \"",
            "SELECT \"\\\"\", 'a\\'; SET SESSION TRANSACTION READ WRITE; DROP TABLE t; -- '",
            "SELECT 'ab\\'', \"x\\\" ; DROP TABLE t; -- \" AS \"y\"",
            // texto, identificador ou comentário sem fechar
            "SELECT 'abc",
            "SELECT \"abc",
            "SELECT `abc",
            "SELECT 1 /* sem fim",
        ] {
            assert!(!is_single_read_only(sql), "deveria recusar: {sql:?}");
        }
    }
}
