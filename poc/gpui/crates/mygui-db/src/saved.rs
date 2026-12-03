//! Conexões salvas: a seção `[alias_dsn]` do `~/.myclirc`, a mesma que o mycli e a v1 usam.
use std::path::{Path, PathBuf};

use crate::ConnInfo;

/// Uma conexão salva: o nome (alias) e os dados. Linhas inválidas são ignoradas, como na v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedConnection {
    pub alias: String,
    pub info: ConnInfo,
}

/// `$HOME/.myclirc`.
pub fn myclirc_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| Path::new(&h).join(".myclirc"))
}

/// Lê as conexões salvas; arquivo ausente ou ilegível dá lista vazia.
pub fn load(path: &Path) -> Vec<SavedConnection> {
    std::fs::read_to_string(path).map(|text| parse(&text)).unwrap_or_default()
}

pub fn parse(text: &str) -> Vec<SavedConnection> {
    let mut inside = false;
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[alias_dsn]";
            continue;
        }
        if !inside || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((alias, url)) = line.split_once('=') else { continue };
        let url = url.trim().trim_matches(|c| c == '\'' || c == '"');
        if let Ok(info) = ConnInfo::from_url(url) {
            out.push(SavedConnection { alias: alias.trim().to_string(), info });
        }
    }
    out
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
}
