//! Validação da instrução que vai para `EXPLAIN FORMAT=JSON` (mesma regra de `explain_target` da v1).
use std::sync::LazyLock;

use regex::Regex;

use super::SqlParseError;
use super::command::sql_command_with_mode;
use super::statements::statements_with_mode;

static EXPLAIN_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:explain|describe|desc)(?:\s+(?:extended|partitions|format\s*=\s*\w+))*\s+").expect("regex")
});
static ANALYZE_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\s*analyze(?-u:\b)").expect("regex"));
static EXPLAINABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[(\s]*(select|with|table|values|insert|replace|update|delete)(?-u:\b)").expect("regex")
});

const ERR_EMPTY: &str = "Nenhuma consulta para explicar.";
const ERR_MULTI: &str = "Selecione uma única consulta para ver o plano de execução.";
const ERR_UNSUPPORTED: &str =
    "O plano de execução está disponível para SELECT, WITH, TABLE, INSERT, REPLACE, UPDATE e DELETE.";

/// A instrução que vai para `EXPLAIN FORMAT=JSON`: uma só, sem prefixo `EXPLAIN`, sem `ANALYZE`
/// e sem nenhum `;` fora de textos/comentários.
pub fn explain_target(sql: &str) -> Result<String, SqlParseError> {
    explain_target_with_mode(sql, false)
}

/// Como [`explain_target`], respeitando `NO_BACKSLASH_ESCAPES` da sessão quando `true`.
///
/// `ANSI_QUOTES` não aparece no protocolo: sob ele `"` é identificador e `\` não escapa. Por isso a
/// instrução é validada nas duas leituras de barra invertida; se qualquer uma acusar mais de uma
/// instrução, a consulta é recusada.
pub fn explain_target_with_mode(sql: &str, no_backslash_escapes: bool) -> Result<String, SqlParseError> {
    let target = explain_target_once(sql, no_backslash_escapes)?;
    explain_target_once(sql, !no_backslash_escapes)?;
    Ok(target)
}

fn explain_target_once(sql: &str, no_backslash_escapes: bool) -> Result<String, SqlParseError> {
    let list = statements_with_mode(sql, no_backslash_escapes)?;
    let [stmt] = list.as_slice() else {
        return Err(SqlParseError(if list.is_empty() { ERR_EMPTY } else { ERR_MULTI }.into()));
    };
    let mut st = &sql[stmt.from..stmt.body_end];
    if let Some(m) = EXPLAIN_PREFIX.find(st)
        && m.end() < st.len()
    {
        st = &st[m.end()..];
    }
    let cmd = sql_command_with_mode(st, no_backslash_escapes);
    // Com `CLIENT_MULTI_STATEMENTS` ativo, nenhum `;` fora de string/comentário comum pode
    // passar (ex.: `DELIMITER //` ou diretiva executável `/*! ; DELETE ... */`).
    if cmd.contains(';') {
        return Err(SqlParseError(ERR_MULTI.into()));
    }
    if ANALYZE_PREFIX.is_match(st) || ANALYZE_PREFIX.is_match(&cmd) || !EXPLAINABLE.is_match(&cmd) {
        return Err(SqlParseError(ERR_UNSUPPORTED.into()));
    }
    Ok(st.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aceita_uma_instrucao_explicavel_como_a_v1() {
        for (sql, expected) in [
            ("SELECT 1;", "SELECT 1"),
            ("  -- antes\nWITH x AS (SELECT 1) SELECT * FROM x", "WITH x AS (SELECT 1) SELECT * FROM x"),
            ("UPDATE t SET a = ';' WHERE id = 1;", "UPDATE t SET a = ';' WHERE id = 1"),
            ("(SELECT 1) UNION (SELECT 2)", "(SELECT 1) UNION (SELECT 2)"),
            ("EXPLAIN SELECT 1", "SELECT 1"),
            ("EXPLAIN FORMAT=TREE SELECT * FROM t", "SELECT * FROM t"),
            ("EXPLAIN FORMAT = JSON SELECT * FROM t;", "SELECT * FROM t"),
            ("EXPLAIN EXTENDED PARTITIONS SELECT * FROM t", "SELECT * FROM t"),
            ("desc select * from t", "select * from t"),
            ("TABLE t", "TABLE t"),
            ("VALUES ROW(1)", "VALUES ROW(1)"),
            ("INSERT INTO t VALUES (1)", "INSERT INTO t VALUES (1)"),
            ("REPLACE INTO t VALUES (1)", "REPLACE INTO t VALUES (1)"),
            ("DELETE FROM t WHERE id = 1", "DELETE FROM t WHERE id = 1"),
        ] {
            assert_eq!(explain_target(sql).unwrap(), expected, "{sql}");
        }
    }

    #[test]
    fn recusa_empilhadas_analyze_e_comandos_nao_explicaveis() {
        for (sql, expected_err) in [
            ("SELECT 1; DELETE FROM tabela;", "única consulta"),
            ("SELECT 1; SELECT 2;", "única consulta"),
            ("EXPLAIN SELECT 1; DELETE FROM tabela;", "única consulta"),
            ("DELIMITER //\nSELECT 1; DELETE FROM tabela //", "única consulta"),
            ("SELECT 1 /*! ; DELETE FROM tabela */", "única consulta"),
            ("SELECT 1 /*M! ; DELETE FROM tabela */", "única consulta"),
            ("", "Nenhuma consulta"),
            ("-- nada", "Nenhuma consulta"),
            ("  ; ; ", "Nenhuma consulta"),
            ("DROP TABLE t", "disponível para"),
            ("DESCRIBE t", "disponível para"),
            ("EXPLAIN ANALYZE SELECT 1", "disponível para"),
            ("EXPLAIN FORMAT=TREE ANALYZE SELECT 1", "disponível para"),
            ("EXPLAIN /*! ANALYZE */ SELECT 1", "disponível para"),
            ("ANALYZE SELECT 1", "disponível para"),
            ("EXPLAIN EXPLAIN SELECT 1", "disponível para"),
            ("EXPLAIN FOR CONNECTION 1", "disponível para"),
            ("SET @a = 1", "disponível para"),
            ("SHOW TABLES", "disponível para"),
        ] {
            let err = explain_target(sql).expect_err(&format!("deveria recusar: {sql}"));
            assert!(err.0.contains(expected_err), "{sql}: {err}");
        }
    }

    #[test]
    fn recusa_empilhamento_escondido_em_diretiva_com_texto() {
        // `'*/'` é texto dentro da diretiva executável: não fecha o comentário.
        let payload = "SELECT /*! '*/' */ ; DELETE FROM tabela; -- '";
        let err = explain_target_with_mode(payload, false).expect_err("deveria recusar");
        assert!(err.0.contains("única consulta"), "{err}");
        let err = explain_target_with_mode(payload, true).expect_err("deveria recusar");
        assert!(err.0.contains("única consulta"), "{err}");
        // Sem o `;` extra, a diretiva inteira é o corpo de uma só consulta.
        assert_eq!(explain_target("SELECT /*! '*/' */ 1").unwrap(), "SELECT /*! '*/' */ 1");
    }

    #[test]
    fn recusa_aspas_duplas_com_barra_sob_ansi_quotes() {
        // Sob ANSI_QUOTES, `"\"` é um identificador e o `;` seguinte inicia outra instrução.
        let payload = r#"SELECT 1 AS "\"; DELETE FROM tabela; -- ""#;
        let err = explain_target_with_mode(payload, false).expect_err("deveria recusar");
        assert!(err.0.contains("única consulta"), "{err}");
        let err = explain_target_with_mode(payload, true).expect_err("deveria recusar");
        assert!(err.0.contains("única consulta"), "{err}");
    }

    #[test]
    fn respeita_no_backslash_escapes_contra_empilhamento() {
        let payload = "SELECT '\\'; DELETE FROM tabela; -- '";
        // Com `NO_BACKSLASH_ESCAPES`, `'\'` fecha a string e `; DELETE` vira 2ª instrução.
        let err = explain_target_with_mode(payload, true).expect_err("deveria recusar");
        assert!(err.0.contains("única consulta"), "{err}");
        // No modo padrão a leitura é uma só, mas a outra leitura da barra ainda acusa: recusa conservadora.
        let err = explain_target_with_mode(payload, false).expect_err("deveria recusar");
        assert!(err.0.contains("única consulta"), "{err}");
    }
}
