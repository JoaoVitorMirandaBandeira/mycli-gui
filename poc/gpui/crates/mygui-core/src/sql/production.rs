//! Classificação conservadora do SQL para as proteções da interface.
use super::command::sql_command_with_mode;
use super::lexer::Quotes;
use super::statements::statements_with_mode;
use super::{Token, TokenKind, is_read_only_command, lex};

#[derive(Debug, PartialEq, Eq)]
pub enum ManualSql {
    Read,
    Write { db: Option<String>, table: String },
    Standalone,
}

/// Comentários executáveis e hints não passam pela classificação de proteção.
pub fn has_sql_directives(sql: &str) -> bool {
    lex(sql).iter().any(|t| {
        t.kind == TokenKind::Comment
            && ["/*!", "/*m!", "/*+"].iter().any(|prefix| t.text.to_ascii_lowercase().starts_with(prefix))
    })
}

/// Primeira palavra da instrução, ou da instrução principal após as CTEs.
pub fn verb(sql: &str) -> Option<String> {
    verb_of(&super::sql_command(sql))
}

fn verb_of(command: &str) -> Option<String> {
    let tokens = lex(command);
    let first = tokens.iter().find(|t| t.kind == TokenKind::Word)?;
    let first = first.text.to_ascii_uppercase();
    if first != "WITH" {
        return Some(first);
    }
    let mut depth = 0usize;
    for token in tokens.iter().skip(1) {
        match token.text {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            _ if depth == 0 && token.kind == TokenKind::Word => {
                let word = token.text.to_ascii_uppercase();
                if matches!(word.as_str(), "SELECT" | "UPDATE" | "DELETE" | "INSERT" | "REPLACE") {
                    return Some(word);
                }
            }
            _ => {}
        }
    }
    None
}

fn same_statement(sql: &str) -> Option<String> {
    if has_sql_directives(sql) {
        return None;
    }
    let mut forms = Quotes::ALL.into_iter().map(|mode| {
        let list = statements_with_mode(sql, mode).ok()?;
        let [stmt] = list.as_slice() else { return None };
        let command = sql_command_with_mode(&sql[stmt.from..stmt.body_end], mode).trim().to_ascii_uppercase();
        (!command.contains(';')).then_some(command)
    });
    let first = forms.next()??;
    forms.all(|form| form.as_ref() == Some(&first)).then_some(first)
}

/// Retorna o alvo de um DML simples. Formas ambíguas ficam fora da transação do app.
pub fn manual_sql(sql: &str) -> Option<ManualSql> {
    let command = same_statement(sql)?;
    let verb = verb_of(&command)?;
    if matches!(verb.as_str(), "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "TABLE" | "VALUES")
        && is_read_only_command(&command)
        && !command.contains("ANALYZE")
    {
        return Some(ManualSql::Read);
    }
    if matches!(verb.as_str(), "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "USE") {
        return Some(ManualSql::Standalone);
    }
    let tokens = sql_tokens(sql);
    let first = tokens.first()?.text.to_ascii_uppercase();
    let mut at = 1;
    match first.as_str() {
        "INSERT" | "REPLACE" => {
            skip(&tokens, &mut at, &["LOW_PRIORITY", "DELAYED", "HIGH_PRIORITY", "IGNORE"]);
            skip(&tokens, &mut at, &["INTO"]);
        }
        "UPDATE" => skip(&tokens, &mut at, &["LOW_PRIORITY", "IGNORE"]),
        "DELETE" => {
            skip(&tokens, &mut at, &["LOW_PRIORITY", "QUICK", "IGNORE"]);
            if !word(tokens.get(at), "FROM") {
                return None;
            }
            at += 1;
        }
        _ => return None,
    }
    let (db, table) = qualified(&tokens, &mut at)?;
    let next = tokens.get(at);
    // UPDATE/DELETE multitabla podem alterar mais alvos do que o identificado acima.
    match first.as_str() {
        "UPDATE" if !word(next, "SET") => return None,
        "DELETE"
            if next.is_some_and(|t| {
                t.text != ";" && !["WHERE", "ORDER", "LIMIT", "RETURNING"].iter().any(|w| word(Some(t), w))
            }) =>
        {
            return None;
        }
        _ => {}
    }
    Some(ManualSql::Write { db, table })
}

/// O MySQL recusa EXPLAIN de DML em uma sessão READ ONLY. Explica a seleção
/// das linhas candidatas, mantendo o alvo, o filtro, a ordenação e o limite.
pub fn impact_select(sql: &str) -> Option<String> {
    same_statement(sql)?;
    let tokens = sql_tokens(sql);
    let first = tokens.first()?.text.to_ascii_uppercase();
    let mut at = 1;
    match first.as_str() {
        "UPDATE" => skip(&tokens, &mut at, &["LOW_PRIORITY", "IGNORE"]),
        "DELETE" => {
            skip(&tokens, &mut at, &["LOW_PRIORITY", "QUICK", "IGNORE"]);
            if !word(tokens.get(at), "FROM") {
                return None;
            }
            at += 1;
        }
        _ => return None,
    }
    let start = tokens.get(at)?.pos;
    qualified(&tokens, &mut at)?;
    let last = tokens.get(at - 1)?;
    let target = &sql[start..last.pos + last.text.len()];
    let is_clause = |token: &Token<'_>| ["WHERE", "ORDER", "LIMIT"].iter().any(|clause| word(Some(token), clause));
    let tail = if first == "UPDATE" {
        if !word(tokens.get(at), "SET") {
            return None;
        }
        let mut depth = 0usize;
        tokens[at + 1..].iter().find(|token| match token.text {
            "(" => {
                depth += 1;
                false
            }
            ")" => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0 && is_clause(token),
        })
    } else {
        let next = tokens.get(at).filter(|token| token.text != ";");
        if next.is_some_and(|token| !is_clause(token)) {
            return None;
        }
        next
    };
    let tail = tail.map_or("", |token| &sql[token.pos..]);
    let select = format!("SELECT 1 FROM {target} {tail}");
    super::allowed_on_read_only(&select).then_some(select)
}

/// Bancos efetivamente nomeados por DROP TABLE, DROP DATABASE e DROP SCHEMA.
pub fn drop_databases(sql: &str, current: Option<&str>) -> Result<Vec<String>, &'static str> {
    const ERROR: &str = "Informe explicitamente o banco no DROP para confirmar a operação.";
    let tokens = sql_tokens(sql);
    if !word(tokens.first(), "DROP") {
        return Ok(vec![]);
    }
    let mut at = 1;
    skip(&tokens, &mut at, &["TEMPORARY"]);
    let is_database = word(tokens.get(at), "DATABASE") || word(tokens.get(at), "SCHEMA");
    if !is_database && !word(tokens.get(at), "TABLE") && !word(tokens.get(at), "TABLES") {
        return Ok(vec![]);
    }
    at += 1;
    if word(tokens.get(at), "IF") && word(tokens.get(at + 1), "EXISTS") {
        at += 2;
    }
    let mut dbs = Vec::new();
    loop {
        let (qualified_db, name) = qualified(&tokens, &mut at).ok_or(ERROR)?;
        let db = if is_database { name } else { qualified_db.or_else(|| current.map(str::to_owned)).ok_or(ERROR)? };
        if !dbs.contains(&db) {
            dbs.push(db);
        }
        if is_database || tokens.get(at).is_none_or(|t| t.text != ",") {
            break;
        }
        at += 1;
    }
    Ok(dbs)
}

fn sql_tokens(sql: &str) -> Vec<Token<'_>> {
    lex(sql).into_iter().filter(|t| t.kind != TokenKind::Comment).collect()
}

fn word(t: Option<&Token<'_>>, expected: &str) -> bool {
    t.is_some_and(|t| t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case(expected))
}

fn skip(tokens: &[Token<'_>], at: &mut usize, words: &[&str]) {
    while words.iter().any(|w| word(tokens.get(*at), w)) {
        *at += 1;
    }
}

fn qualified(tokens: &[Token<'_>], at: &mut usize) -> Option<(Option<String>, String)> {
    let first = name(tokens.get(*at)?)?;
    *at += 1;
    if tokens.get(*at).is_some_and(|t| t.text == ".") {
        *at += 1;
        let second = name(tokens.get(*at)?)?;
        *at += 1;
        Some((Some(first), second))
    } else {
        Some((None, first))
    }
}

fn name(t: &Token<'_>) -> Option<String> {
    match t.kind {
        TokenKind::Word if !t.text.starts_with('@') => Some(t.text.into()),
        TokenKind::Id if t.text.len() >= 2 && t.text.ends_with('`') => {
            Some(t.text[1..t.text.len() - 1].replace("``", "`"))
        }
        TokenKind::Str if t.text.starts_with('"') && t.text.ends_with('"') && t.text.len() >= 2 => {
            Some(t.text[1..t.text.len() - 1].replace("\"\"", "\""))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_preserva_filtro_ordem_e_limite_em_consulta_de_leitura() {
        for sql in [
            "UPDATE IGNORE `app`.`t` SET c = (SELECT 'WHERE'), d = 'LIMIT' WHERE i > 2 ORDER BY i LIMIT 3",
            "DELETE QUICK FROM `app`.`t` WHERE i > 2 ORDER BY i LIMIT 3",
        ] {
            assert_eq!(impact_select(sql).as_deref(), Some("SELECT 1 FROM `app`.`t` WHERE i > 2 ORDER BY i LIMIT 3"));
        }
        assert!(impact_select("UPDATE tab JOIN other SET tab.i = 1").is_none());
        assert!(impact_select("DELETE FROM a, b").is_none());
    }

    #[test]
    fn classificacao_manual_reserva_controle_e_recusa_escrita_ambigua() {
        assert_eq!(
            manual_sql("UPDATE `prd`.`order` SET id=1"),
            Some(ManualSql::Write { db: Some("prd".into()), table: "order".into() })
        );
        assert_eq!(manual_sql("SELECT x FROM t"), Some(ManualSql::Read));
        assert_eq!(manual_sql("DROP TABLE t"), Some(ManualSql::Standalone));
        for sql in [
            "CALL gravar()",
            "SET autocommit=1",
            "UPDATE t JOIN u SET t.i=1",
            "DELETE FROM t,u",
            "INSERT INTO t VALUES (1); COMMIT",
            "SELECT 1 /*!; COMMIT */",
        ] {
            assert_eq!(manual_sql(sql), None, "{sql}");
        }
    }

    #[test]
    fn confirma_bancos_qualificados_e_resolve_cte() {
        assert_eq!(drop_databases("DROP TABLE IF EXISTS a.t, `b`.`order`, x", Some("app")).unwrap(), ["a", "b", "app"]);
        assert_eq!(drop_databases("DROP SCHEMA `a``b`", None).unwrap(), ["a`b"]);
        assert!(drop_databases("DROP TABLE t", None).is_err());
        assert_eq!(verb("WITH a AS (SELECT 1) DELETE FROM t").as_deref(), Some("DELETE"));
    }
}
