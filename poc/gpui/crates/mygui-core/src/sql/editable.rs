//! Qual resultado de `SELECT` pode virar edição na grade (`tests/spec/editable-select.json`).
//!
//! Duas partes, como no `server.py` da v1: [`select_target`] olha o texto da consulta e
//! [`select_source`] olha os metadados das colunas que o servidor devolveu. Depois disso o
//! banco ainda confere a tabela (permanente, InnoDB, chave primária).
use std::sync::LazyLock;

use regex::Regex;

const NAME: &str = r"(?:`(?:``|[^`])+`|[^\W\d][\w$]*)";

static SELECT_TABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)^\s*SELECT\s+(\*|{NAME}(?:\s*,\s*{NAME})*)\s+FROM\s+({NAME})(?:\s*\.\s*({NAME}))?"))
        .expect("regex")
});
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"'(?:''|[^'\\])*'|"(?:""|[^"\\])*"|`(?:``|[^`])*`"#).expect("regex"));
static UNSAFE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)['"`\\#]|--|/\*|;|\b(union|intersect|except|into|procedure|for|lock)\b"#).expect("regex")
});
static CLAUSE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(where|order\s+by|limit)\b").expect("regex"));

/// `SELECT` direto de uma tabela, com `WHERE`, `ORDER BY` e `LIMIT` permitidos. Devolve a
/// tabela como escrita (`banco.tabela` quando houver, crases inclusive) e se é `SELECT *`:
/// a edição de células exige `*`; a inclusão de linhas, não.
pub fn select_target(sql: &str) -> Option<(String, bool)> {
    let m = SELECT_TABLE.captures(sql)?;
    let end = m.get(0)?.end();
    // o `(?=\s|$)` da v1: o nome termina num espaço ou no fim
    if sql[end..].chars().next().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let tail = sql[end..].trim();
    if !tail.is_empty() && (!CLAUSE.is_match(tail) || UNSAFE.is_match(&QUOTED.replace_all(tail, "?"))) {
        return None;
    }
    let table = match m.get(3) {
        Some(member) => format!("{}.{}", &m[2], member.as_str()),
        None => m[2].to_string(),
    };
    Some((table, &m[1] == "*"))
}

/// Metadados de uma coluna do resultado, como o protocolo do MySQL devolve.
#[derive(Debug, Clone, Copy)]
pub struct ColumnOrigin<'a> {
    pub db: &'a str,
    pub org_table: &'a str,
    pub name: &'a str,
    pub org_name: &'a str,
}

/// `(banco, tabela)` quando todas as colunas vêm da mesma tabela, sem renomear.
pub fn select_source(fields: &[ColumnOrigin]) -> Option<(String, String)> {
    let first = fields.first()?;
    if first.db.is_empty()
        || first.org_table.is_empty()
        || fields.iter().any(|f| f.db != first.db || f.org_table != first.org_table || f.name != f.org_name)
    {
        return None;
    }
    Some((first.db.to_string(), first.org_table.to_string()))
}
