//! A instrução muda o estado da sessão do servidor (banco escolhido com `USE`, variáveis, travas,
//! tabelas temporárias, instruções preparadas)? É o que a conexão nova não refaz sozinha (#46).
//! Lista de permissão: o que não está nela conta como mudança. Na dúvida, muda: um falso positivo só
//! pede para executar de novo.
use super::command::sql_command_with_mode;
use super::lexer::Quotes;
use super::production::verb;
use super::statements::statements_with_mode;
use super::{TokenKind, lex};

/// O SQL muda o estado da sessão em alguma instrução? Confere as três leituras de barra invertida
/// (ver `allowed_on_read_only`): se uma delas não dividir o texto, ou achar mudança, muda.
pub fn muda_estado(sql: &str) -> bool {
    Quotes::ALL.into_iter().any(|mode| match statements_with_mode(sql, mode) {
        Ok(list) => list.iter().any(|s| muda_estado_da_instrucao(&sql[s.from..s.body_end], mode)),
        Err(_) => true,
    })
}

fn muda_estado_da_instrucao(body: &str, mode: Quotes) -> bool {
    let command = sql_command_with_mode(body, mode);
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    // no texto bruto (sem o que virou `?`): pega também `` `GET_LOCK`(1) `` e comentário executável
    let bruto = body.to_ascii_lowercase();
    if [":=", "get_lock", "release_lock", "release_all_locks", "last_insert_id"].iter().any(|t| bruto.contains(t)) {
        return true;
    }
    // `;` que sobrou no comando (p.ex. dentro de `/*! … */`) é mais de uma instrução: não dá para confiar
    if command.contains(';') {
        return true;
    }
    let Some(comando) = verb(command) else { return true };
    let palavra =
        |nome: &str| lex(command).iter().any(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case(nome));
    match comando.as_str() {
        // leituras que podem guardar o resultado numa variável (`SELECT … INTO @x`, `TABLE t INTO @x`…)
        "SELECT" | "SHOW" | "EXPLAIN" | "DESCRIBE" | "DESC" | "TABLE" | "VALUES" => palavra("INTO"),
        // gravações: o `INTO` de `INSERT INTO` não guarda nada na sessão
        "INSERT" | "UPDATE" | "DELETE" | "REPLACE" => false,
        // transação: `em_transacao` do runner já cobre a que ficou aberta
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" => false,
        // `CREATE TEMPORARY TABLE` some com a conexão; o DDL comum vive no banco
        "CREATE" | "ALTER" | "DROP" | "RENAME" | "TRUNCATE" => palavra("TEMPORARY"),
        // USE, SET, CALL, DO, PREPARE, EXECUTE, LOCK, HANDLER, FLUSH… e o que não conhecemos
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sem_estado() {
        for sql in [
            "SELECT 1",
            "  /* nota */ SELECT 1",
            "-- só comentário",
            "",
            "SELECT 'set @x = 1; use outro'",
            "SELECT `updated_at` FROM t",
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "SELECT 1 FOR UPDATE",
            "SHOW TABLES",
            "EXPLAIN SELECT * FROM t",
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET a = 1 WHERE id = 2",
            "DELETE FROM t WHERE id = 1",
            "REPLACE INTO t VALUES (1)",
            "CREATE TABLE x (a int)",
            "DROP TABLE x",
            "ALTER TABLE x ADD COLUMN b int",
            "BEGIN",
            "COMMIT",
            "ROLLBACK",
            "SELECT 1; INSERT INTO t VALUES (1)",
        ] {
            assert!(!muda_estado(sql), "não deveria mudar a sessão: {sql:?}");
        }
    }

    #[test]
    fn muda_a_sessao() {
        for sql in [
            "USE outro",
            "use `outro`;",
            "/* c */ USE outro",
            "SET @x = 1",
            "SET autocommit = 0",
            "SET SESSION sql_mode = ''",
            "CREATE TEMPORARY TABLE t (a int)",
            "DROP TEMPORARY TABLE t",
            "LOCK TABLES t WRITE",
            "UNLOCK TABLES",
            "PREPARE s FROM 'SELECT 1'",
            "EXECUTE s",
            "CALL p()",
            "DO 1",
            "SELECT @x := 1",
            "SELECT 1 INTO @x",
            "SELECT GET_LOCK('k', 1)",
            "SELECT `GET_LOCK`('k', 1)",
            "SELECT LAST_INSERT_ID(5)",
            "SELECT 1; USE outro",
            "USE outro; DELETE FROM t WHERE id = 1",
            "/*! SET @x = 1 */",
            "SELECT 1; SELECT 2 INTO @v",
            "TABLE t INTO @x",
            "VALUES ROW(1) INTO @x",
            "EXPLAIN FORMAT=JSON INTO @x SELECT 1",
            "SELECT 1 /*! ; USE outro */",
            "EXPLAIN ANALYZE SELECT GET_LOCK('k', 1)",
            // sob NO_BACKSLASH_ESCAPES o `\'` fecha o texto e o USE vira outra instrução
            "SELECT 'a\\'; USE outro; SELECT '",
        ] {
            assert!(muda_estado(sql), "deveria mudar a sessão: {sql:?}");
        }
    }
}
