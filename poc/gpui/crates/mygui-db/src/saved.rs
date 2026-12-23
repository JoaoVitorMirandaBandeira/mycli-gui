//! Conexões salvas: a seção `[alias_dsn]` do `~/.myclirc`, a mesma que o mycli e a v1 usam.
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::ConnInfo;

/// Uma conexão salva: o nome (alias) e os dados. Linhas inválidas são ignoradas, como na v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedConnection {
    pub alias: String,
    pub info: ConnInfo,
}

/// `~/.myclirc` na pasta pessoal do usuário ([`user_home`]). No snap sem a permissão
/// `personal-files`, o sistema nega o arquivo real; aí vale o da pasta privada do app. A
/// checagem abre o arquivo: o AppArmor deixa ver que ele existe (`stat`), mas nega a leitura.
pub fn myclirc_path() -> Option<PathBuf> {
    let private = std::env::var_os("SNAP").and(std::env::var_os("HOME")).filter(|h| !h.is_empty()).map(PathBuf::from);
    user_home().map(|home| myclirc_in(&home, private.as_deref(), |p| fs::File::open(p).map(|_| ())))
}

fn myclirc_in(home: &Path, snap_home: Option<&Path>, probe: impl Fn(&Path) -> io::Result<()>) -> PathBuf {
    let real = home.join(".myclirc");
    match snap_home {
        Some(private) if probe(&real).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied) => {
            private.join(".myclirc")
        }
        _ => real,
    }
}

/// A pasta pessoal do usuário. No snap, `HOME` aponta para a pasta privada do app
/// (`~/snap/my-gui/<rev>`) e a de verdade vem em `SNAP_REAL_HOME`; no Windows, sem `HOME`,
/// usa `%USERPROFILE%`.
pub fn user_home() -> Option<PathBuf> {
    home_from(|name| std::env::var_os(name))
}

fn home_from(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    ["SNAP_REAL_HOME", "HOME", "USERPROFILE"].into_iter().filter_map(var).find(|h| !h.is_empty()).map(PathBuf::from)
}

/// Lê as conexões salvas; arquivo ausente ou ilegível dá lista vazia.
pub fn load(path: &Path) -> Vec<SavedConnection> {
    fs::read_to_string(path).map(|text| parse(&text)).unwrap_or_default()
}

/// Linhas `alias = valor` da seção `[alias_dsn]`, com as regras de leitura do arquivo: o cabeçalho
/// `[nome]` (com comentário opcional depois), linhas em branco e comentários (`#`, `;`) ignorados,
/// nome vazio ignorado. Não olha se o valor é uma URL válida: quem chama decide (ver `parse`).
fn section_entries(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut inside = false;
    text.lines().map(str::trim).filter_map(move |line| {
        if let Some(rest) = line.strip_prefix('[') {
            inside = rest.split_once(']').map(|(n, _)| n.trim()) == Some("alias_dsn");
            return None;
        }
        if !inside || line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            return None;
        }
        let (alias, value) = line.split_once('=')?;
        let alias = alias.trim();
        (!alias.is_empty()).then_some((alias, value))
    })
}

pub fn parse(text: &str) -> Vec<SavedConnection> {
    let mut out: Vec<SavedConnection> = Vec::new();
    for (alias, value) in section_entries(text) {
        let Ok(info) = ConnInfo::from_url(strip_quotes(strip_inline_comment(value))) else { continue };
        // alias repetido: vale o último (como na v1), na posição da primeira ocorrência
        let saved = SavedConnection { alias: alias.to_string(), info };
        match out.iter_mut().find(|s| s.alias == saved.alias) {
            Some(existing) => *existing = saved,
            None => out.push(saved),
        }
    }
    out
}

/// Nomes ocupados na seção `[alias_dsn]`, inclusive os de linhas que `parse` não lê (URL inválida,
/// por exemplo). Quem grava não pode tomar um desses nomes sem o usuário escolher.
pub fn taken_aliases(text: &str) -> HashSet<String> {
    section_entries(text).map(|(alias, _)| alias.to_string()).collect()
}

/// Nomes ocupados no arquivo, lidos agora. Ausente é vazio; ilegível (permissão, não UTF-8) é erro:
/// nunca vira "nenhum alias", senão a gravação passaria por cima do que não deu para ler.
pub fn read_taken_aliases(path: &Path) -> io::Result<HashSet<String>> {
    read_for_edit(path).map(|text| taken_aliases(&text))
}

/// Mensagem para um nome que já existe no `~/.myclirc`, legível ou não (a mesma no formulário).
pub fn ja_existe(alias: &str) -> String {
    format!("Já existe uma conexão chamada “{alias}”.")
}

/// Nome de conexão aceito pelo gerenciador: letras, números, `_`, `.` e `-` (como na v1).
pub fn valid_alias(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Grava (ou, com `line = None`, remove) `alias` dentro de `[alias_dsn]`, mexendo só nessa linha:
/// comentários, outras seções, ordem e fim de linha (LF ou CRLF) ficam como estão. Alias repetido
/// vira um só, na posição do primeiro. Um alias novo entra no fim da seção, que é criada se faltar.
pub fn edit_text(text: &str, alias: &str, line: Option<&str>) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    let (mut inside, mut done, mut insert_at, mut has_section) = (false, false, None, false);
    let new_line = line.map(|l| format!("{alias} = {l}"));
    for raw in text.lines() {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix('[') {
            inside = rest.split_once(']').map(|(n, _)| n.trim()) == Some("alias_dsn");
            has_section |= inside;
        } else if inside
            && !t.is_empty()
            && !t.starts_with('#')
            && !t.starts_with(';')
            && t.split_once('=').is_some_and(|(a, _)| a.trim() == alias)
        {
            if let (Some(l), false) = (&new_line, done) {
                out.push(l.clone());
                done = true;
                insert_at = Some(out.len());
            }
            continue;
        }
        out.push(raw.to_string());
        if inside && !t.is_empty() {
            insert_at = Some(out.len());
        }
    }
    if let (Some(l), false) = (new_line, done) {
        match (has_section, insert_at) {
            (true, Some(at)) => out.insert(at, l),
            _ => {
                if out.last().is_some_and(|l| !l.trim().is_empty()) {
                    out.push(String::new());
                }
                out.push("[alias_dsn]".into());
                out.push(l);
            }
        }
    }
    let mut result = out.join(eol);
    if !result.is_empty() {
        result.push_str(eol);
    }
    result
}

/// O que vai para uma linha do arquivo não pode ter controle (quebra de linha criaria seções ou
/// comandos no `~/.myclirc`).
fn valid_line(alias: &str, info: &ConnInfo) -> io::Result<()> {
    if format!("{alias} = {}", info.to_url()).chars().any(char::is_control) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Dados da conexão contêm caractere de controle"));
    }
    Ok(())
}

/// Grava `alias` no arquivo (renomeando `old` quando o nome mudou) de forma atômica. Um nome que já
/// existe no arquivo, legível ou não, é recusado (`AlreadyExists`) e o arquivo fica como está; editar
/// a própria conexão (`old == alias`) não é isso.
pub fn save(path: &Path, old: Option<&str>, alias: &str, info: &ConnInfo) -> io::Result<()> {
    if !valid_alias(alias) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Nome inválido: use só letras, números, _ . -"));
    }
    valid_line(alias, info)?;
    let mut text = read_for_edit(path)?;
    if old != Some(alias) && taken_aliases(&text).contains(alias) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, ja_existe(alias)));
    }
    if let Some(old) = old.filter(|o| *o != alias) {
        text = edit_text(&text, old, None);
    }
    write_atomic(path, &edit_text(&text, alias, Some(&info.to_url())))
}

/// Grava vários aliases numa única escrita atômica (a importação do DBeaver). Quem já existe no
/// arquivo, legível ou não, não é tocado: a função devolve esses nomes e grava só os novos, lidos
/// do mesmo texto. Se nenhum for novo, o arquivo não é escrito.
pub fn save_many(path: &Path, entries: &[(&str, &ConnInfo)]) -> io::Result<Vec<String>> {
    let mut text = read_for_edit(path)?;
    let taken = taken_aliases(&text);
    let mut kept = Vec::new();
    let mut new = Vec::new();
    for (alias, info) in entries {
        if taken.contains(*alias) {
            kept.push(alias.to_string());
            continue;
        }
        if !valid_alias(alias) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Nome inválido: {alias}")));
        }
        valid_line(alias, info)?;
        new.push((*alias, *info));
    }
    if new.is_empty() {
        return Ok(kept);
    }
    for (alias, info) in new {
        text = edit_text(&text, alias, Some(&info.to_url()));
    }
    write_atomic(path, &text)?;
    Ok(kept)
}

/// As linhas `alias = …` do alias na seção `[alias_dsn]`, com o número da linha no texto (ordem do arquivo).
fn linhas_do_alias<'a>(text: &'a str, alias: &str) -> Vec<(usize, &'a str)> {
    let mut inside = false;
    let mut out = Vec::new();
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix('[') {
            inside = rest.split_once(']').map(|(n, _)| n.trim()) == Some("alias_dsn");
        } else if inside
            && !t.is_empty()
            && !t.starts_with('#')
            && !t.starts_with(';')
            && t.split_once('=').is_some_and(|(a, _)| a.trim() == alias)
        {
            out.push((i, raw));
        }
    }
    out
}

/// A conexão que a linha lê, pelas mesmas regras de `parse`; `None` se a linha é ilegível.
fn info_da_linha(raw: &str) -> Option<ConnInfo> {
    let (_, value) = raw.trim().split_once('=')?;
    ConnInfo::from_url(strip_quotes(strip_inline_comment(value))).ok()
}

/// Mesmo servidor, usuário e senha: a linha repetida com isso não perde nada ao tirar a senha, porque o
/// cofre já tem essa mesma senha. Outro banco ou parâmetro não entra na conta.
fn mesma_senha(a: &ConnInfo, b: &ConnInfo) -> bool {
    (a.user.as_str(), a.host.as_str(), a.port, a.password.as_deref())
        == (b.user.as_str(), b.host.as_str(), b.port, b.password.as_deref())
}

/// Onde está a senha na URL da linha: o trecho `:senha` (de `:` até `@`), em bytes. `None` sem `@`.
fn senha_no_texto(line: &str) -> Option<std::ops::Range<usize>> {
    let start = line.find("://")? + 3;
    let rest = &line[start..];
    let end = rest.find(|c: char| matches!(c, '?' | '#' | '\'' | '"') || c.is_whitespace()).unwrap_or(rest.len());
    let at = rest[..end].rfind('@')?;
    let colon = rest[..at].find(':')?;
    Some(start + colon..start + at)
}

/// Há senha não vazia nesta linha: a que o `parse` lê, ou a do texto quando a linha é ilegível.
fn linha_tem_senha(raw: &str) -> bool {
    match info_da_linha(raw) {
        Some(info) => crate::vault::secret(&info).is_some(),
        None => senha_no_texto(raw).is_some_and(|r| r.len() > 1),
    }
}

/// Ainda sobra senha no arquivo para `alias`: alguma linha dele, na seção, traz senha não vazia (uma
/// linha repetida com outro servidor, usuário ou senha que não foi tocada).
pub fn sobra_senha(text: &str, alias: &str) -> bool {
    linhas_do_alias(text, alias).into_iter().any(|(_, raw)| linha_tem_senha(raw))
}

/// Tira a senha das linhas de `alias` (a senha foi para o cofre, #22) mexendo só nela: parâmetros,
/// aspas e comentários da linha ficam como estão. Só tira se a conexão no texto ainda é `expected`
/// (editada por fora no meio do caminho, fica como está); `None` quando não tirou.
///
/// Tira de todas as linhas do alias com o mesmo servidor, usuário e senha que `expected`. Linha repetida
/// com outro servidor, usuário ou senha não perde a senha em silêncio: fica como está, e `sobra_senha` avisa.
pub fn strip_password_text(text: &str, alias: &str, expected: &ConnInfo) -> Option<String> {
    if crate::vault::secret(expected).is_none() || !parse(text).iter().any(|s| s.alias == alias && s.info == *expected)
    {
        return None;
    }
    let iguais: Vec<usize> = linhas_do_alias(text, alias)
        .into_iter()
        .filter(|(_, raw)| info_da_linha(raw).is_some_and(|info| mesma_senha(&info, expected)))
        .map(|(i, _)| i)
        .collect();
    let mut out = String::with_capacity(text.len());
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        if iguais.contains(&i) {
            out.push_str(&strip_line_password(raw)?);
        } else {
            out.push_str(raw);
        }
    }
    let stripped = crate::vault::without_secret(expected);
    parse(&out).iter().any(|s| s.alias == alias && s.info == stripped).then_some(out)
}

/// `alias = mysql://u:senha@h/...` → `alias = mysql://u@h/...`, só no trecho do usuário.
fn strip_line_password(line: &str) -> Option<String> {
    let r = senha_no_texto(line)?;
    Some(format!("{}{}", &line[..r.start], &line[r.end..]))
}

/// O que `strip_passwords` fez: os aliases que perderam a senha e os que ainda têm senha no arquivo.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Retirada {
    pub feitas: Vec<String>,
    pub sobram: Vec<String>,
}

/// Tira as senhas de vários aliases numa única escrita atômica, relendo o arquivo agora. `feitas` são
/// os que de fato perderam a senha (os editados por fora no meio ficam como estão); `sobram` são os
/// aliases que ainda têm senha no arquivo depois disso.
pub fn strip_passwords(path: &Path, entries: &[(&str, &ConnInfo)]) -> io::Result<Retirada> {
    let mut text = read_for_edit(path)?;
    let mut feitas = vec![];
    for (alias, expected) in entries {
        if let Some(edited) = strip_password_text(&text, alias, expected) {
            text = edited;
            feitas.push(alias.to_string());
        }
    }
    if !feitas.is_empty() {
        write_atomic(path, &text)?;
    }
    let sobram =
        entries.iter().filter(|(alias, _)| sobra_senha(&text, alias)).map(|(alias, _)| alias.to_string()).collect();
    Ok(Retirada { feitas, sobram })
}

/// Devolve a senha às linhas que a importação gravou sem ela (#22), numa única escrita atômica. Cada
/// `(alias, sem, com)` volta só se o alias tem uma única linha na seção e ela é, byte a byte, a forma
/// `alias = sem` que a importação grava: linha editada pelo usuário (com comentário, parâmetro que
/// `ConnInfo` não modela, aspas) ou repetida fica como está e não volta. Devolve os aliases que voltaram;
/// um `Err` deixa o arquivo como estava.
pub fn devolve_senhas(path: &Path, devolver: &[(&str, &ConnInfo, &ConnInfo)]) -> io::Result<Vec<String>> {
    let mut text = read_for_edit(path)?;
    let mut feitas = Vec::new();
    for (alias, sem, com) in devolver {
        let gravada = format!("{alias} = {}", sem.to_url());
        let linhas = linhas_do_alias(&text, alias);
        let [(_, raw)] = linhas.as_slice() else { continue };
        if raw.trim() != gravada || valid_line(alias, com).is_err() {
            continue;
        }
        text = edit_text(&text, alias, Some(&com.to_url()));
        feitas.push(alias.to_string());
    }
    if !feitas.is_empty() {
        write_atomic(path, &text)?;
    }
    Ok(feitas)
}

/// Apaga `alias` do arquivo; sem o alias, não mexe em nada.
pub fn delete(path: &Path, alias: &str) -> io::Result<()> {
    let text = read_for_edit(path)?;
    let edited = edit_text(&text, alias, None);
    if edited == text { Ok(()) } else { write_atomic(path, &edited) }
}

/// Texto do arquivo; ausente é vazio, mas ilegível (ou não UTF-8) é erro, para nunca sobrescrever
/// o que não deu para ler.
fn read_for_edit(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Temporário 0600 ao lado + fsync + rename. Se o arquivo é um link (dotfiles), grava no destino
/// em vez de trocar o link por um arquivo comum.
fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().unwrap_or(Path::new("."));
    let mut tmp_name = target.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = dir.join(tmp_name);
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(d) = fs::File::open(dir) {
        _ = d.sync_all();
    }
    Ok(())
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
        assert_eq!(codificado[0].info.password.as_deref(), Some("p#q"));
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mygui-saved-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn edit_text_troca_so_a_linha_do_alias() {
        let text = "[main]\nx = 1\n\n[alias_dsn]\n# nota\na = mysql://u@h/um\nb = mysql://u@h/b\n\n[outra]\ny = 2\n";
        let got = edit_text(text, "a", Some("mysql://u@h/dois"));
        assert_eq!(
            got,
            "[main]\nx = 1\n\n[alias_dsn]\n# nota\na = mysql://u@h/dois\nb = mysql://u@h/b\n\n[outra]\ny = 2\n"
        );
    }

    #[test]
    fn edit_text_alias_novo_entra_no_fim_da_secao() {
        let text = "[alias_dsn]\na = mysql://u@h/a\n\n[outra]\ny = 2\n";
        assert_eq!(
            edit_text(text, "n", Some("mysql://u@h/n")),
            "[alias_dsn]\na = mysql://u@h/a\nn = mysql://u@h/n\n\n[outra]\ny = 2\n"
        );
        // a seção é a última e o arquivo não termina em quebra de linha
        assert_eq!(edit_text("[alias_dsn]\na = x", "n", Some("m")), "[alias_dsn]\na = x\nn = m\n");
    }

    #[test]
    fn edit_text_cria_a_secao_e_o_arquivo() {
        assert_eq!(edit_text("", "a", Some("mysql://u@h/")), "[alias_dsn]\na = mysql://u@h/\n");
        assert_eq!(edit_text("[main]\nx = 1\n", "a", Some("m")), "[main]\nx = 1\n\n[alias_dsn]\na = m\n");
        assert_eq!(edit_text("[alias_dsn]\n", "a", Some("m")), "[alias_dsn]\na = m\n");
    }

    #[test]
    fn edit_text_remove_e_junta_repetidos() {
        let text = "[alias_dsn]\na = 1\nb = 2\na = 3\n[outra]\na = fora\n";
        assert_eq!(edit_text(text, "a", None), "[alias_dsn]\nb = 2\n[outra]\na = fora\n");
        assert_eq!(edit_text(text, "a", Some("9")), "[alias_dsn]\na = 9\nb = 2\n[outra]\na = fora\n");
        assert_eq!(edit_text(text, "zz", None), text);
    }

    #[test]
    fn edit_text_preserva_crlf() {
        let got = edit_text("[alias_dsn]\r\na = 1\r\n", "b", Some("2"));
        assert_eq!(got, "[alias_dsn]\r\na = 1\r\nb = 2\r\n");
    }

    #[test]
    fn save_e_delete_em_disco() {
        let d = dir("save");
        let path = d.join(".myclirc");
        fs::write(&path, "[main]\nkeyword_casing = upper\n").unwrap();
        let info = ConnInfo::from_url("mysql://root:s%40nha@127.0.0.1:3306/?ssl=true").unwrap();
        save(&path, None, "local", &info).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("[main]\nkeyword_casing = upper\n"), "{text}");
        assert_eq!(load(&path), [SavedConnection { alias: "local".into(), info: info.clone() }]);
        assert!(!d.join(".myclirc.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // renomear
        save(&path, Some("local"), "prod", &info).unwrap();
        assert_eq!(load(&path).iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["prod"]);
        delete(&path, "prod").unwrap();
        assert!(load(&path).is_empty());
        assert!(fs::read_to_string(&path).unwrap().contains("keyword_casing = upper"));
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn save_recusa_nome_invalido_e_arquivo_ilegivel() {
        let d = dir("invalido");
        let path = d.join(".myclirc");
        let info = ConnInfo::from_url("mysql://u@h/").unwrap();
        for bad in ["", "a b", "a=b", "a/b", "[x]"] {
            assert!(save(&path, None, bad, &info).is_err(), "{bad:?}");
        }
        assert!(!path.exists());
        fs::write(&path, [0xff, 0xfe, b'a']).unwrap();
        assert!(save(&path, None, "ok", &info).is_err());
        assert_eq!(fs::read(&path).unwrap(), [0xff, 0xfe, b'a'], "não pode sobrescrever o que não leu");
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn save_e_save_many_recusam_controle_sem_tocar_no_arquivo() {
        let d = dir("controle");
        let path = d.join(".myclirc");
        let original = "[main]\nx = 1\n[alias_dsn]\n";
        fs::write(&path, original).unwrap();
        let base = ConnInfo::from_url("mysql://u@h/").unwrap();
        for host in ["h\n[alias_dsn]\nmal = 1", "h\rx", "h\tx"] {
            let info = ConnInfo { host: host.into(), ..base.clone() };
            let err = save(&path, None, "nova", &info).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
            let err = save_many(&path, &[("ok", &base), ("ruim", &info)]).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
        }
        let missing = d.join("nao-existe");
        let bad = ConnInfo { host: "h\nx".into(), ..base };
        assert_eq!(save(&missing, None, "a", &bad).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(!missing.exists());
        assert!(!d.join(".myclirc.tmp").exists());
        _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn save_mantem_o_link_do_dotfile() {
        let d = dir("link");
        let real = d.join("dotfiles-myclirc");
        fs::write(&real, "[alias_dsn]\n").unwrap();
        let link = d.join(".myclirc");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let info = ConnInfo::from_url("mysql://u@h/").unwrap();
        save(&link, None, "a", &info).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(fs::read_to_string(&real).unwrap().contains("a = mysql://u@h:3306/"));
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn tirar_a_senha_preserva_o_resto_da_linha() {
        let text = "[main]\nx = 1\n[alias_dsn]\n# nota\na = 'mysql://u:p%40ss@h:3307/db?ssl=true&extra=1' # c\nb = mysql://v:q@h/\n";
        let a = parse(text).remove(0).info;
        let got = strip_password_text(text, "a", &a).unwrap();
        assert_eq!(
            got,
            "[main]\nx = 1\n[alias_dsn]\n# nota\na = 'mysql://u@h:3307/db?ssl=true&extra=1' # c\nb = mysql://v:q@h/\n"
        );
        // a conexão mudou por fora: não mexe
        let other = ConnInfo::from_url("mysql://u:outra@h:3307/db?ssl=true").unwrap();
        assert_eq!(strip_password_text(text, "a", &other), None);
        // sem senha, alias ausente: nada a fazer
        assert_eq!(strip_password_text(text, "zz", &a), None);
        let sem = ConnInfo::from_url("mysql://u@h/").unwrap();
        assert_eq!(strip_password_text("[alias_dsn]\nc = mysql://u@h/\n", "c", &sem), None);
        // alias repetido: vale (e muda) a última linha
        let dup = "[alias_dsn]\na = mysql://u:1@h/\na = mysql://u:2@h/\r\n";
        let last = ConnInfo::from_url("mysql://u:2@h/").unwrap();
        assert_eq!(
            strip_password_text(dup, "a", &last).unwrap(),
            "[alias_dsn]\na = mysql://u:1@h/\na = mysql://u@h/\r\n"
        );
    }

    #[test]
    fn strip_passwords_rele_o_arquivo() {
        let d = dir("strip");
        let path = d.join(".myclirc");
        fs::write(&path, "[alias_dsn]\na = mysql://u:p@h/?x=1\nb = mysql://u:q@h/\n").unwrap();
        let a = ConnInfo::from_url("mysql://u:p@h/").unwrap();
        // `b` foi editada por fora depois da leitura: não perde a senha nova
        let b_velho = ConnInfo::from_url("mysql://u:velha@h/").unwrap();
        let done = strip_passwords(&path, &[("a", &a), ("b", &b_velho)]).unwrap();
        assert_eq!(done.feitas, ["a"]);
        assert_eq!(done.sobram, ["b"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "[alias_dsn]\na = mysql://u@h/?x=1\nb = mysql://u:q@h/\n");
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn linhas_repetidas_com_a_mesma_senha_saem_todas() {
        let text = "[alias_dsn]\na = mysql://u:s3nha@h:3306/x\na = mysql://u:s3nha@h:3306/y?ssl=true\n";
        let last = ConnInfo::from_url("mysql://u:s3nha@h:3306/y?ssl=true").unwrap();
        assert_eq!(
            strip_password_text(text, "a", &last).unwrap(),
            "[alias_dsn]\na = mysql://u@h:3306/x\na = mysql://u@h:3306/y?ssl=true\n"
        );
        assert!(!sobra_senha(&strip_password_text(text, "a", &last).unwrap(), "a"));
    }

    #[test]
    fn linha_repetida_com_outra_senha_ou_servidor_fica_e_avisa() {
        // mesma conta com outra senha, outro usuário e outro servidor: nenhuma das três sai do arquivo
        // a última linha (a que vale) é a conexão do cofre; as outras três não são a mesma conta
        let text = "[alias_dsn]\na = mysql://u:velha@h/\na = mysql://v:nova@h/\na = mysql://u:nova@outro/\na = mysql://u:nova@h/\n";
        let last = ConnInfo::from_url("mysql://u:nova@h/").unwrap();
        let got = strip_password_text(text, "a", &last).unwrap();
        assert_eq!(
            got,
            "[alias_dsn]\na = mysql://u:velha@h/\na = mysql://v:nova@h/\na = mysql://u:nova@outro/\na = mysql://u@h/\n"
        );
        assert!(sobra_senha(&got, "a"));
        // a conta toda sem senha sobrando: não avisa
        assert!(!sobra_senha("[alias_dsn]\na = mysql://u@h/\n", "a"));
        // a linha ilegível com senha também conta como sobra
        assert!(sobra_senha("[alias_dsn]\na = mysql://u:p@h:x/\n", "a"));
        assert!(!sobra_senha("[alias_dsn]\na = mysql://u:@h:x/\n", "a"));
    }

    #[test]
    fn strip_passwords_avisa_sobra_de_linha_repetida() {
        let d = dir("strip-sobra");
        let path = d.join(".myclirc");
        let original = "[alias_dsn]\na = mysql://u:outra@h/\na = mysql://u:p@h/\n";
        fs::write(&path, original).unwrap();
        let a = ConnInfo::from_url("mysql://u:p@h/").unwrap();
        let done = strip_passwords(&path, &[("a", &a)]).unwrap();
        assert_eq!(done, Retirada { feitas: vec!["a".into()], sobram: vec!["a".into()] });
        assert_eq!(fs::read_to_string(&path).unwrap(), "[alias_dsn]\na = mysql://u:outra@h/\na = mysql://u@h/\n");
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn devolve_senha_so_na_linha_que_a_importacao_gravou() {
        let d = dir("devolve-linha");
        let path = d.join(".myclirc");
        let sem = ConnInfo::from_url("mysql://u@h/").unwrap();
        let com = ConnInfo::from_url("mysql://u:s3nha@h/").unwrap();
        let gravada = sem.to_url();
        // `a` é a linha gravada; `b` tem comentário no fim e `c` aparece duas vezes: nenhuma das duas volta
        fs::write(&path, format!("[alias_dsn]\na = {gravada}\nb = {gravada} # nota\nc = {gravada}\nc = {gravada}\n"))
            .unwrap();
        let feitas = devolve_senhas(&path, &[("a", &sem, &com), ("b", &sem, &com), ("c", &sem, &com)]).unwrap();
        assert_eq!(feitas, ["a"]);
        let depois = load(&path);
        assert_eq!(depois.iter().find(|s| s.alias == "a").unwrap().info.password.as_deref(), Some("s3nha"));
        assert_eq!(depois.iter().find(|s| s.alias == "b").unwrap().info.password, None);
        let texto = fs::read_to_string(&path).unwrap();
        assert_eq!(texto.matches("c = ").count(), 2);
        assert!(texto.contains(&format!("b = {gravada} # nota")));
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn devolve_senha_nao_apaga_parametro_que_conninfo_nao_modela() {
        let d = dir("devolve-parametro");
        let path = d.join(".myclirc");
        // o usuário acrescentou um parâmetro que `ConnInfo` não conhece: a linha não é a gravada, então fica
        let editada = "[alias_dsn]\na = mysql://u@h:3306/?charset=utf8mb4\n";
        fs::write(&path, editada).unwrap();
        let sem = ConnInfo::from_url("mysql://u@h:3306/").unwrap();
        let com = ConnInfo::from_url("mysql://u:s3nha@h:3306/").unwrap();
        assert!(devolve_senhas(&path, &[("a", &sem, &com)]).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), editada);
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn devolve_senha_nao_sobrescreve_linha_editada_ou_apagada() {
        let d = dir("devolve-editada");
        let path = d.join(".myclirc");
        let sem = ConnInfo::from_url("mysql://u@h/").unwrap();
        let com = ConnInfo::from_url("mysql://u:s3nha@h/").unwrap();
        // o usuário trocou o servidor da linha (ou pôs outra senha): a linha dele fica como está
        let editada = "[alias_dsn]\na = mysql://u@outro/\nb = mysql://v:dele@h/\n";
        fs::write(&path, editada).unwrap();
        assert!(devolve_senhas(&path, &[("a", &sem, &com), ("b", &sem, &com)]).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), editada);
        // alias apagado: não recria a linha
        fs::write(&path, "[alias_dsn]\nx = mysql://u@h/\n").unwrap();
        assert!(devolve_senhas(&path, &[("a", &sem, &com)]).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[alias_dsn]\nx = mysql://u@h/\n");
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn devolve_senha_ida_e_volta_com_caracteres_e_parametros() {
        let d = dir("devolve-ida-volta");
        let path = d.join(".myclirc");
        let mut com = ConnInfo::from_url("mysql://app:p%40ss%3Aw%2Frd%231@db.exemplo:3307/vendas?ssl=true").unwrap();
        com.allow_public_key_retrieval = true;
        com.server_key_path = Some("/tmp/chave-sintetica.pem".into());
        let sem = crate::vault::without_secret(&com);
        fs::write(&path, format!("[alias_dsn]\nnova = {}\n", sem.to_url())).unwrap();
        assert_eq!(devolve_senhas(&path, &[("nova", &sem, &com)]).unwrap(), ["nova"]);
        let volta = load(&path);
        assert_eq!(volta[0].info, com);
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn devolve_senha_com_falha_de_escrita_deixa_o_arquivo() {
        let d = dir("devolve-falha");
        let path = d.join(".myclirc");
        let sem = ConnInfo::from_url("mysql://u@h/").unwrap();
        let com = ConnInfo::from_url("mysql://u:s3nha@h/").unwrap();
        let original = format!("[alias_dsn]\na = {}\n", sem.to_url());
        fs::write(&path, &original).unwrap();
        fs::create_dir(d.join(".myclirc.tmp")).unwrap();
        assert!(devolve_senhas(&path, &[("a", &sem, &com)]).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn nomes_ocupados_incluem_as_linhas_ilegiveis() {
        let text = "[main]\nx = 1\n[alias_dsn]  # conexões\n# comentário\n; outro\nlegivel = mysql://u@h/db\nruim = http://x  # nota\n  espacado   =   mysql://u@h/  \nCaixa = mysql://u@h/\n[Alias_DSN]\nnao = mysql://u@h/\n[outra]\nfora = 1\n";
        let taken = taken_aliases(text);
        let mut nomes: Vec<&str> = taken.iter().map(String::as_str).collect();
        nomes.sort();
        assert_eq!(nomes, ["Caixa", "espacado", "legivel", "ruim"]);
        // o mesmo critério de `edit_text`: cada nome ocupado tem uma linha que a remoção acharia
        for nome in &taken {
            assert_ne!(edit_text(text, nome, None), text, "{nome}");
        }
        for fora in ["x", "fora", "nao", "comentário", "outro"] {
            assert!(!taken.contains(fora), "{fora}");
            assert_eq!(edit_text(text, fora, None), text, "{fora}");
        }
    }

    #[test]
    fn save_nao_sobrescreve_nome_ilegivel() {
        let d = dir("ilegivel-save");
        let path = d.join(".myclirc");
        let original = "[alias_dsn]\na = mysql://u@h/a\nruim = http://x  # nota\n";
        fs::write(&path, original).unwrap();
        let info = ConnInfo::from_url("mysql://u@h/nova").unwrap();
        // criar com o nome de uma linha ilegível, ou renomear para ele: recusa e não mexe no arquivo
        let err = save(&path, None, "ruim", &info).unwrap_err();
        assert_eq!((err.kind(), err.to_string()), (io::ErrorKind::AlreadyExists, ja_existe("ruim")));
        assert_eq!(save(&path, Some("a"), "ruim", &info).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        // editar a própria conexão e renomear para um nome livre continuam funcionando
        save(&path, Some("a"), "a", &info).unwrap();
        save(&path, Some("a"), "b", &info).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("ruim = http://x  # nota\n"), "{text}");
        assert_eq!(load(&path).iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["b"]);
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn save_many_preserva_a_linha_ilegivel_e_grava_so_os_novos() {
        let d = dir("many-ilegivel");
        let path = d.join(".myclirc");
        let ruim = "ruim = http://x  # nota\r\n";
        fs::write(&path, format!("[main]\r\nx = 1\r\n[alias_dsn]\r\n{ruim}local = mysql://u@h/db\r\n")).unwrap();
        let info = ConnInfo::from_url("mysql://u@h/nova").unwrap();
        let kept = save_many(&path, &[("ruim", &info), ("local", &info), ("nova", &info)]).unwrap();
        assert_eq!(kept, ["ruim", "local"]);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(ruim), "{text}");
        assert!(!text.replace("\r\n", "").contains('\n'), "fim de linha misturado: {text:?}");
        assert_eq!(load(&path).iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["local", "nova"]);
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn save_many_sem_nome_novo_nao_escreve() {
        let d = dir("many-nada");
        let path = d.join(".myclirc");
        let original = "[alias_dsn]\nruim = http://x\nlocal = mysql://u@h/db\n";
        fs::write(&path, original).unwrap();
        let info = ConnInfo::from_url("mysql://u@h/").unwrap();
        assert_eq!(save_many(&path, &[("ruim", &info), ("local", &info)]).unwrap(), ["ruim", "local"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!d.join(".myclirc.tmp").exists());
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn nome_que_nao_se_le_nao_vira_nenhum_alias() {
        let d = dir("ilegivel-leitura");
        let path = d.join(".myclirc");
        let info = ConnInfo::from_url("mysql://u@h/").unwrap();
        // ausente é lista vazia (pode criar); não UTF-8 é erro, e a gravação não toca no arquivo
        assert!(read_taken_aliases(&path).unwrap().is_empty());
        let bruto = [b'[', b'a', 0xff, b'\n'];
        fs::write(&path, bruto).unwrap();
        assert!(read_taken_aliases(&path).is_err());
        assert!(save_many(&path, &[("nova", &info)]).is_err());
        assert!(save(&path, None, "nova", &info).is_err());
        assert_eq!(fs::read(&path).unwrap(), bruto);
        // diretório no lugar do arquivo também é erro
        let como_pasta = d.join("pasta");
        fs::create_dir(&como_pasta).unwrap();
        assert!(read_taken_aliases(&como_pasta).is_err());
        assert!(save_many(&como_pasta, &[("nova", &info)]).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let legivel = "[alias_dsn]\nruim = http://x\n";
            fs::write(&path, legivel).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
            // root lê qualquer arquivo: a parte da permissão só vale se a leitura de fato falha
            if fs::read(&path).is_err() {
                assert!(read_taken_aliases(&path).is_err());
                assert!(save_many(&path, &[("nova", &info)]).is_err());
                assert!(save(&path, None, "nova", &info).is_err());
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), legivel);
        }
        _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn myclirc_no_snap_sem_permissao_usa_a_pasta_privada() {
        let home = Path::new("/home/ana");
        let private = Path::new("/home/ana/snap/my-gui/7");
        let negado = |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let ausente = |_: &Path| Err(io::Error::from(io::ErrorKind::NotFound));
        let ok = |_: &Path| Ok(());
        assert_eq!(myclirc_in(home, Some(private), negado), private.join(".myclirc"));
        assert_eq!(myclirc_in(home, Some(private), ausente), home.join(".myclirc"));
        assert_eq!(myclirc_in(home, Some(private), ok), home.join(".myclirc"));
        assert_eq!(myclirc_in(home, None, negado), home.join(".myclirc"));
    }

    #[test]
    fn user_home_prefere_a_pasta_real_no_snap() {
        fn home(pairs: &[(&str, &str)]) -> Option<PathBuf> {
            home_from(|name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.into()))
        }
        let snap = [("SNAP_REAL_HOME", "/home/ana"), ("HOME", "/home/ana/snap/my-gui/7")];
        assert_eq!(home(&snap), Some(PathBuf::from("/home/ana")));
        assert_eq!(home(&[("HOME", "/home/ana")]), Some(PathBuf::from("/home/ana")));
        assert_eq!(home(&[("SNAP_REAL_HOME", ""), ("HOME", "/h")]), Some(PathBuf::from("/h")));
        assert_eq!(home(&[("USERPROFILE", r"C:\Users\ana")]), Some(PathBuf::from(r"C:\Users\ana")));
        assert_eq!(home(&[]), None);
    }
}
