//! Conexões salvas: a seção `[alias_dsn]` do `~/.myclirc`, a mesma que o mycli e a v1 usam.
use std::path::{Path, PathBuf};

use crate::ConnInfo;

/// Uma conexão salva: o nome (alias) e os dados. Linhas inválidas são ignoradas, como na v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedConnection {
    pub alias: String,
    pub info: ConnInfo,
}

/// `~/.myclirc` (`HOME`; no Windows, `USERPROFILE`).
pub fn myclirc_path() -> Option<PathBuf> {
    let home = ["HOME", "USERPROFILE"].iter().find_map(|k| std::env::var_os(k).filter(|v| !v.is_empty()))?;
    Some(Path::new(&home).join(".myclirc"))
}

/// Lê as conexões salvas; arquivo ausente ou ilegível dá lista vazia.
pub fn load(path: &Path) -> Vec<SavedConnection> {
    std::fs::read_to_string(path).map(|text| parse(&text)).unwrap_or_default()
}

/// Nome da seção de `[nome]` (aceita comentário depois do `]`); `None` se a linha não é cabeçalho.
fn section_name(line: &str) -> Option<&str> {
    let inner = line.strip_prefix('[')?;
    let (name, after) = inner.split_once(']')?;
    let after = after.trim();
    (after.is_empty() || after.starts_with('#') || after.starts_with(';')).then(|| name.trim())
}

/// Valor de `alias = valor`: com aspas (`'…'` ou `"…"`, o resto da linha é comentário) ou sem
/// aspas (termina num `#` precedido de espaço). Aspas sem par invalidam a linha.
fn value(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    let Some(q) = raw.chars().next().filter(|c| matches!(c, '\'' | '"')) else {
        let end = raw.char_indices().find(|&(i, c)| c == '#' && raw[..i].ends_with(char::is_whitespace));
        let plain = end.map_or(raw, |(i, _)| &raw[..i]).trim_end();
        return (!plain.ends_with(['\'', '"'])).then_some(plain);
    };
    let inner = &raw[1..];
    let close = inner.find(q)?;
    let after = inner[close + 1..].trim();
    (after.is_empty() || after.starts_with('#')).then_some(&inner[..close])
}

/// Lê a seção `[alias_dsn]`. Alias repetido: vale o último valor (como o `dict` do mycli e da v1),
/// na posição da primeira ocorrência.
pub fn parse(text: &str) -> Vec<SavedConnection> {
    let mut inside = false;
    let mut out: Vec<SavedConnection> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = section_name(line) == Some("alias_dsn");
            continue;
        }
        if !inside || line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((alias, raw)) = line.split_once('=') else { continue };
        let alias = alias.trim();
        let Some(info) = value(raw).and_then(|url| ConnInfo::from_url(url).ok()) else { continue };
        if alias.is_empty() {
            continue;
        }
        match out.iter_mut().find(|s| s.alias == alias) {
            Some(existing) => existing.info = info,
            None => out.push(SavedConnection { alias: alias.to_string(), info }),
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

    fn aliases(text: &str) -> Vec<(String, Option<String>)> {
        parse(text).into_iter().map(|s| (s.alias, s.info.db)).collect()
    }

    #[test]
    fn alias_repetido_vale_o_ultimo_sem_duplicar() {
        let text = "[alias_dsn]\na = mysql://u@h/um\nb = mysql://u@h/b\na = mysql://u@h/dois\n";
        assert_eq!(aliases(text), [("a".into(), Some("dois".into())), ("b".into(), Some("b".into()))]);
    }

    #[test]
    fn comentarios() {
        let text = "[alias_dsn] # conexões\n; antigo = mysql://u@h/x\n# outro = mysql://u@h/y\n\
                    a = mysql://u@h/db # nota\nb = 'mysql://u@h/db2' # nota\nc = mysql://u:p#w@h/db3\n\
                    d = mysql://u@h/db4\t# nota\n";
        assert_eq!(
            aliases(text),
            [
                ("a".into(), Some("db".into())),
                ("b".into(), Some("db2".into())),
                ("c".into(), Some("db3".into())),
                ("d".into(), Some("db4".into())),
            ]
        );
    }

    #[test]
    fn aspas_sem_par_e_alias_vazio_sao_ignorados() {
        let text = "[alias_dsn]\na = 'mysql://u@h/x\nb = mysql://u@h/x'\n = mysql://u@h/y\nok = \"mysql://u@h/z\"\n";
        assert_eq!(aliases(text), [("ok".into(), Some("z".into()))]);
    }
}
