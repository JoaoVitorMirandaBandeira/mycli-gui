//! Conexões salvas: a seção `[alias_dsn]` do `~/.myclirc`, a mesma que o mycli e a v1 usam.
use std::path::{Path, PathBuf};

use crate::ConnInfo;

/// Uma conexão salva: o nome (alias) e os dados. Linhas inválidas são ignoradas, como na v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedConnection {
    pub alias: String,
    pub info: ConnInfo,
}

/// `$HOME/.myclirc`; no Windows, sem `HOME`, usa `%USERPROFILE%`.
pub fn myclirc_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(|h| Path::new(&h).join(".myclirc"))
}

/// Lê as conexões salvas; arquivo ausente ou ilegível dá lista vazia.
pub fn load(path: &Path) -> Vec<SavedConnection> {
    std::fs::read_to_string(path).map(|text| parse(&text)).unwrap_or_default()
}

pub fn parse(text: &str) -> Vec<SavedConnection> {
    let mut inside = false;
    let mut out: Vec<SavedConnection> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix('[') {
            // cabeçalho `[nome]` com comentário opcional depois: `[alias_dsn] # ...`
            let name = rest.split_once(']').map(|(n, _)| n.trim());
            inside = name == Some("alias_dsn");
            continue;
        }
        if !inside || line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((alias, url)) = line.split_once('=') else { continue };
        let alias = alias.trim();
        if alias.is_empty() {
            continue;
        }
        let Ok(info) = ConnInfo::from_url(strip_quotes(strip_inline_comment(url))) else { continue };
        // alias repetido: vale o último (como na v1), na posição da primeira ocorrência
        let saved = SavedConnection { alias: alias.to_string(), info };
        match out.iter_mut().find(|s| s.alias == saved.alias) {
            Some(existing) => *existing = saved,
            None => out.push(saved),
        }
    }
    out
}

/// Comentário depois do valor: ` # nota` (o `#` precisa vir após espaço, para não cortar uma senha
/// com `#` colada no meio). Sem ele, `db # nota` iria para o nome do banco.
fn strip_inline_comment(value: &str) -> &str {
    let value = value.trim();
    let cut = value.match_indices('#').find(|(i, _)| value[..*i].ends_with(char::is_whitespace)).map(|(i, _)| i);
    cut.map_or(value, |i| value[..i].trim_end())
}

/// Tira aspas só quando abrem e fecham com o mesmo caractere; `'abc` continua `'abc`.
fn strip_quotes(s: &str) -> &str {
    for q in ['\'', '"'] {
        if let Some(inner) = s.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
            return inner;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_a_secao_alias_dsn() {
        let text = "[main]\nx = mysql://a@b/c\n\n[alias_dsn]\n# comentário\nlocal = mysql://root:demo@127.0.0.1:3398/demo\n\
                    prod = 'mysql://app@db.exemplo:3306/vendas?ssl=true'\nruim = http://x\n[outra]\ny = mysql://q@w/e\n";
        let saved = parse(text);
        assert_eq!(saved.iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["local", "prod"]);
        assert_eq!(saved[0].info.port, 3398);
        assert!(saved[1].info.ssl());
        assert_eq!(saved[1].info.ssl_mode, crate::SslMode::Required);
        assert_eq!(saved[1].info.db.as_deref(), Some("vendas"));
    }
    #[test]
    fn alias_repetido_vale_o_ultimo() {
        let text = "[alias_dsn]\nlocal = mysql://a@h1/x\nprod = mysql://b@h2/y\nlocal = mysql://c@h3/z\n";
        let saved = parse(text);
        assert_eq!(
            saved.iter().map(|s| (s.alias.as_str(), s.info.host.as_str())).collect::<Vec<_>>(),
            [("local", "h3"), ("prod", "h2")]
        );
    }

    #[test]
    fn cabecalho_com_comentario_e_aspas_balanceadas() {
        let text = "[alias_dsn]  # conexões\na = 'mysql://u@h/x'\nb = \"mysql://u@h/y\"\nc = 'mysql://u@h/z\n";
        let saved = parse(text);
        assert_eq!(saved.iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(parse("[alias_dsn] ; x\nq = mysql://u@h/\n").len() == 1);
    }

    #[test]
    fn alias_vazio_e_ignorado() {
        assert!(parse("[alias_dsn]\n = mysql://u@h/\n").is_empty());
    }

    #[test]
    fn comentarios_inline_e_linhas_com_ponto_e_virgula() {
        let text = "[alias_dsn]\n; comentário\nlocal = mysql://u@h/db # nota\nprod = 'mysql://u@h2/x' ; ignorado\n";
        let saved = parse(text);
        assert_eq!(saved.len(), 1, "{saved:?}");
        assert_eq!(saved[0].info.db.as_deref(), Some("db"));
        // `#` sem escape começa fragmento na URL (como no urlparse da v1); senha com `#` vai codificada
        let codificado = parse("[alias_dsn]\nx = mysql://u:p%23q@h/db\n");
        assert_eq!(codificado.len(), 1);
        assert_eq!(codificado[0].info.password, "p#q");
    }
}
