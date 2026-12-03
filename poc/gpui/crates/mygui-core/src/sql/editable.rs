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

fn select_target_raw(sql: &str) -> Option<(&str, Option<&str>, bool)> {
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
    Some((m.get(2)?.as_str(), m.get(3).map(|x| x.as_str()), &m[1] == "*"))
}

fn unquote_ident(raw: &str) -> String {
    raw.strip_prefix('`').and_then(|s| s.strip_suffix('`')).map_or_else(|| raw.to_string(), |s| s.replace("``", "`"))
}

/// `SELECT` direto de uma tabela, com `WHERE`, `ORDER BY` e `LIMIT` permitidos. Devolve a
/// tabela como escrita (`banco.tabela` quando houver, crases inclusive) e se é `SELECT *`:
/// a edição de células exige `*`; a inclusão de linhas, não.
pub fn select_target(sql: &str) -> Option<(String, bool)> {
    let (first, second, star) = select_target_raw(sql)?;
    let table = match second {
        Some(member) => format!("{first}.{member}"),
        None => first.to_string(),
    };
    Some((table, star))
}

/// Como [`select_target`], mas devolve `(banco, tabela, star)` já sem crases para passar com
/// escape de identificadores ao banco.
pub fn select_target_parts(sql: &str) -> Option<(Option<String>, String, bool)> {
    let (first, second, star) = select_target_raw(sql)?;
    Some(match second {
        Some(table) => (Some(unquote_ident(first)), unquote_ident(table), star),
        None => (None, unquote_ident(first), star),
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_target_parts_desfaz_crases_e_separa_banco() {
        assert_eq!(select_target_parts("SELECT * FROM t"), Some((None, "t".into(), true)));
        assert_eq!(select_target_parts("SELECT id FROM app . t"), Some((Some("app".into()), "t".into(), false)));
        assert_eq!(
            select_target_parts("SELECT * FROM `app``1`.`minha``tabela` WHERE id = 1"),
            Some((Some("app`1".into()), "minha`tabela".into(), true))
        );
        assert_eq!(select_target_parts("SELECT * FROM `a.b`"), Some((None, "a.b".into(), true)));
    }
}
