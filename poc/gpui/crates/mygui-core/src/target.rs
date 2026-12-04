//! Destino de uma aba: a conexão salva (alias) e o banco. Cada aba tem o seu; trocar na aba ativa
//! não muda as outras. Regras puras, sem interface nem rede.

/// Alias que a aba deve usar. `home` é a conexão com que a janela abriu: `None` quando veio de
/// `MYGUI_DSN` (aí todas as abas usam essa URL, e o alias salvo não vale).
/// Alias que não existe mais no `~/.myclirc` cai para `home`.
pub fn resolve_alias(wanted: &str, saved: &[String], home: Option<&str>) -> Option<String> {
    let home = home?;
    if !wanted.is_empty() && saved.iter().any(|s| s == wanted) {
        Some(wanted.to_string())
    } else {
        Some(home.to_string())
    }
}

/// `USE banco` (com ou sem `;`, crase ou aspas no nome): o banco que a instrução escolhe.
/// `None` se o SQL não for só um `USE` (várias instruções, ou outra coisa).
pub fn use_database(sql: &str) -> Option<String> {
    let body = sql.trim().trim_end_matches(';').trim();
    if body.contains(';') {
        return None;
    }
    let rest = strip_keyword(body, "use")?;
    let name = rest.trim().trim_matches(|c| c == '`' || c == '"' || c == '\'');
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| name.to_string())
}

/// `keyword` no começo, sem diferenciar maiúsculas, seguido de espaço.
fn strip_keyword<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let head = text.get(..keyword.len())?;
    let rest = text.get(keyword.len()..)?;
    (head.eq_ignore_ascii_case(keyword) && rest.starts_with(char::is_whitespace)).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved() -> Vec<String> {
        vec!["local".into(), "homolog".into()]
    }

    #[test]
    fn alias_salvo_vale() {
        assert_eq!(resolve_alias("homolog", &saved(), Some("local")), Some("homolog".into()));
    }

    #[test]
    fn alias_apagado_cai_para_a_janela() {
        assert_eq!(resolve_alias("sumiu", &saved(), Some("local")), Some("local".into()));
        assert_eq!(resolve_alias("", &saved(), Some("local")), Some("local".into()));
    }

    #[test]
    fn dsn_da_linha_de_comando_ignora_alias_salvo() {
        assert_eq!(resolve_alias("homolog", &saved(), None), None);
    }

    #[test]
    fn use_reconhece_o_banco() {
        assert_eq!(use_database("USE demo;"), Some("demo".into()));
        assert_eq!(use_database("  use `hml`  "), Some("hml".into()));
        assert_eq!(use_database("Use \"x\""), Some("x".into()));
        assert_eq!(use_database("use demo\n;\n"), Some("demo".into()));
    }

    #[test]
    fn use_nao_pega_outras_instrucoes() {
        assert_eq!(use_database("select 1"), None);
        assert_eq!(use_database("used_table"), None);
        assert_eq!(use_database("use"), None);
        assert_eq!(use_database("use a; select 1"), None);
        assert_eq!(use_database("use a b"), None);
    }
}
