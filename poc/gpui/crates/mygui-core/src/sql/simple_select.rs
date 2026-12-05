//! `SELECT` simples de uma tabela só (sem JOIN, vírgula, função, alias de coluna nem GROUP BY):
//! as colunas do resultado são colunas reais da tabela, então dá para ligar as FKs pelo nome.
//! Mesma regra do `simpleSelect` da v1.
use std::sync::LazyLock;

use regex::Regex;

/// A tabela de onde o resultado vem; `db` só quando a consulta escreve `banco.tabela`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleSelect {
    pub db: Option<String>,
    pub table: String,
}

static NOISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"--[^\n]*|#[^\n]*|/\*[\s\S]*?\*/|'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*""#).expect("regex")
});
static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    // Crase dobrada dentro de crases é uma crase do nome (`a``b` = a`b).
    let id = r"(?:`(?:[^`]|``)+`|[\w$]+)";
    Regex::new(&format!(
        r"(?i)^select\s+(?:distinct\s+)?([^()]+?)\s+from\s+({id})(?:\s*\.\s*({id}))?\s*(?:(?:where|order\s+by|limit)\b[\s\S]*)?;?$"
    ))
    .expect("regex")
});
static ALIAS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bas\b").expect("regex"));
static MULTI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(join|union|group)\b").expect("regex"));

pub fn simple_select(sql: &str) -> Option<SimpleSelect> {
    let clean = NOISE.replace_all(sql, " ");
    let clean = clean.trim();
    let m = SHAPE.captures(clean)?;
    // como a v1: sai no máximo um `;` do fim (`clean.replace(/;\s*$/, '')`); outro `;` recusa
    let body = clean.trim_end();
    let body = body.strip_suffix(';').unwrap_or(body);
    if ALIAS.is_match(&m[1]) || body.contains(';') || MULTI.is_match(clean) {
        return None;
    }
    let unquote = |s: &str| match s.strip_prefix('`').and_then(|r| r.strip_suffix('`')) {
        Some(inner) => inner.replace("``", "`"),
        None => s.to_string(),
    };
    Some(match m.get(3) {
        Some(table) => SimpleSelect { db: Some(unquote(&m[2])), table: unquote(table.as_str()) },
        None => SimpleSelect { db: None, table: unquote(&m[2]) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(sql: &str) -> Option<(Option<String>, String)> {
        simple_select(sql).map(|s| (s.db, s.table))
    }

    #[test]
    fn so_sai_um_ponto_e_virgula_do_fim() {
        assert_eq!(t("SELECT * FROM entregas;"), Some((None, "entregas".into())));
        assert_eq!(t("SELECT * FROM entregas WHERE id = 1;;"), None, "dois `;` no fim não são um só");
        assert_eq!(t("SELECT * FROM entregas;  "), Some((None, "entregas".into())));
    }

    #[test]
    fn reconhece_como_a_v1() {
        assert_eq!(t("SELECT * FROM entregas;"), Some((None, "entregas".into())));
        assert_eq!(
            t("select id, nome from `app`.`clientes` where uf = 'SP' limit 10"),
            Some((Some("app".into()), "clientes".into()))
        );
        assert_eq!(t("SELECT * FROM pedidos -- comentário\n ORDER BY id"), Some((None, "pedidos".into())));
        assert_eq!(t("SELECT DISTINCT uf FROM clientes WHERE nome = 'a; b'"), Some((None, "clientes".into())));
    }

    #[test]
    fn crase_escapada_conta_como_um_identificador() {
        assert_eq!(t("SELECT * FROM `a``b` WHERE id = 1"), Some((None, "a`b".into())));
        assert_eq!(t("SELECT * FROM `d``b`.`t``x`;"), Some((Some("d`b".into()), "t`x".into())));
        assert_eq!(t("SELECT * FROM `a`"), Some((None, "a".into())));
    }

    #[test]
    fn recusa_crase_solta() {
        for sql in
            ["SELECT * FROM `a`b` WHERE id = 1", "SELECT * FROM `a WHERE id = 1", "SELECT * FROM a` WHERE id = 1"]
        {
            assert_eq!(t(sql), None, "{sql}");
        }
    }

    #[test]
    fn so_um_ponto_e_virgula_final() {
        assert_eq!(t("SELECT * FROM t WHERE id = 1;"), Some((None, "t".into())));
        assert_eq!(t("SELECT * FROM t WHERE id = 1 ;  "), Some((None, "t".into())));
        assert_eq!(t("SELECT * FROM t WHERE id = 1;;"), None);
        assert_eq!(t("SELECT * FROM t;;"), None);
    }

    #[test]
    fn recusa_o_que_nao_e_coluna_real() {
        for sql in [
            "SELECT count(*) FROM pedidos",
            "SELECT id AS x FROM pedidos",
            "SELECT * FROM a JOIN b ON a.id = b.id",
            "SELECT * FROM a, b",
            "SELECT uf FROM clientes GROUP BY uf",
            "SELECT 1; SELECT 2",
            "UPDATE pedidos SET status = 'x'",
        ] {
            assert_eq!(t(sql), None, "{sql}");
        }
    }
}
