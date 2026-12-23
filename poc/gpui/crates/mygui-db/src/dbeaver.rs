//! Importação das conexões MySQL/MariaDB do DBeaver (#71): lê o `data-sources.json` e o
//! `credentials-config.json` locais e devolve conexões prontas para o `~/.myclirc`. Nada sai da
//! máquina e nenhuma senha é registrada em log.
use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::{ConnInfo, SavedConnection, SslMode, saved};

/// Chave padrão do DBeaver para o `credentials-config.json` (publicada no código-fonte dele).
const KEY_HEX: &str = "babb4a9f774ab853c96c2d653dfe544a";

/// Pastas `.dbeaver` que existem (com `data-sources.json`), a mais recente primeiro: pacote snap,
/// instalação comum e flatpak.
pub fn find_dirs(home: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![
        home.join(".local/share/DBeaverData/workspace6/General/.dbeaver"),
        home.join(".var/app/io.dbeaver.DBeaverCommunity/data/DBeaverData/workspace6/General/.dbeaver"),
    ];
    if let Ok(entries) = std::fs::read_dir(home.join("snap/dbeaver-ce")) {
        for e in entries.flatten() {
            candidates.push(e.path().join(".local/share/DBeaverData/workspace6/General/.dbeaver"));
        }
    }
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = candidates
        .into_iter()
        .filter_map(|dir| {
            let modified = std::fs::metadata(dir.join("data-sources.json")).and_then(|m| m.modified()).ok()?;
            Some((modified, dir))
        })
        .collect();
    found.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    found.into_iter().map(|(_, dir)| dir).collect()
}

/// Lê as conexões MySQL/MariaDB de uma pasta `.dbeaver`.
pub fn read_dir(dir: &Path) -> Result<Vec<SavedConnection>, String> {
    let sources = std::fs::read_to_string(dir.join("data-sources.json"))
        .map_err(|e| format!("{}: {e}", dir.join("data-sources.json").display()))?;
    let credentials = match std::fs::read(dir.join("credentials-config.json")) {
        Ok(raw) => Some(decrypt(&raw)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("credentials-config.json: {e}")),
    };
    parse(&sources, credentials.as_deref())
}

/// Decifra o `credentials-config.json` (AES-128-CBC, IV nos 16 primeiros bytes) com o `openssl`
/// do sistema, que evita uma dependência de criptografia só para isso.
fn decrypt(raw: &[u8]) -> Result<String, String> {
    if raw.len() <= 16 {
        return Err("credentials-config.json vazio ou truncado".into());
    }
    let iv: String = raw[..16].iter().map(|b| format!("{b:02x}")).collect();
    let mut child = Command::new("openssl")
        .args(["enc", "-d", "-aes-128-cbc", "-K", KEY_HEX, "-iv", &iv])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("precisa do `openssl` no PATH para ler as senhas do DBeaver: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("openssl sem entrada")?;
    let body = raw[16..].to_vec();
    // escreve em outra thread: com a saída cheia o openssl só lê mais depois que lemos o que ele deu
    let writer = std::thread::spawn(move || stdin.write_all(&body));
    let out = child.wait_with_output().map_err(|e| format!("openssl: {e}"))?;
    _ = writer.join();
    if !out.status.success() {
        return Err("não deu para decifrar o credentials-config.json".into());
    }
    String::from_utf8(out.stdout).map_err(|_| "credentials-config.json decifrado não é UTF-8".to_string())
}

/// Nome de conexão do DBeaver → alias aceito pelo `~/.myclirc` (letras, números, `_ . -`).
pub(crate) fn alias_of(name: &str, id: &str) -> String {
    let alias: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '_' }).collect();
    if alias.is_empty() { id.to_string() } else { alias }
}

/// Parte pura da importação: `data-sources.json` + `credentials-config.json` já decifrado.
/// Só entram as conexões MySQL/MariaDB; sem senha guardada no DBeaver, a senha fica omitida
/// (a v2 pergunta ao conectar). Nomes que viram o mesmo alias ganham `_2`, `_3`…
pub fn parse(sources: &str, credentials: Option<&str>) -> Result<Vec<SavedConnection>, String> {
    let sources: Value = serde_json::from_str(sources).map_err(|e| format!("data-sources.json: {e}"))?;
    let credentials: Value = match credentials {
        Some(text) => serde_json::from_str(text).map_err(|e| format!("credentials-config.json: {e}"))?,
        None => Value::Null,
    };
    let Some(connections) = sources.get("connections").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for (id, conn) in connections {
        let driver = text(conn, "driver").unwrap_or_default().to_lowercase();
        let provider = text(conn, "provider").unwrap_or_default().to_lowercase();
        if !(provider.contains("mysql") || driver.contains("mysql") || driver.contains("maria")) {
            continue;
        }
        let Some(cfg) = conn.get("configuration") else { continue };
        let Some(host) = text(cfg, "host").filter(|h| !h.is_empty()) else { continue };
        let port = cfg
            .get("port")
            .and_then(|p| p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse().ok())))
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(3306);
        let secret = credentials.get(id).and_then(|c| c.get("#connection"));
        let user = secret.and_then(|s| text(s, "user")).or_else(|| text(cfg, "user")).unwrap_or_default();
        let password = secret.and_then(|s| text(s, "password")).filter(|p| !p.is_empty());
        let base = alias_of(&text(conn, "name").unwrap_or_default(), id);
        let mut alias = base.clone();
        let mut n = 2;
        while !taken.insert(alias.clone()) {
            alias = format!("{base}_{n}");
            n += 1;
        }
        let props = cfg.get("properties");
        let allow_public_key_retrieval = props.and_then(|p| p.get("allowPublicKeyRetrieval")).is_some_and(|v| {
            v.as_bool() == Some(true)
                || v.as_str().is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1"))
        });
        let server_key_path = props
            .and_then(|p| p.get("serverRSAPublicKeyFile"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        out.push(SavedConnection {
            alias,
            info: ConnInfo {
                host,
                port,
                user,
                password,
                db: None,
                ssl_mode: SslMode::default(),
                ssl_ca: None,
                ssl_cert: None,
                ssl_key: None,
                ssh_host: None,
                allow_public_key_retrieval,
                server_key_path,
            },
        });
    }
    out.sort_by_key(|s| s.alias.to_lowercase());
    Ok(out)
}

/// Resultado de gravar a importação no `~/.myclirc`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Merged {
    pub added: Vec<String>,
    /// Aliases que já existiam no arquivo e foram mantidos como estavam.
    pub kept: Vec<String>,
}

/// Grava no `~/.myclirc` só os aliases que ainda não existem, legíveis ou não: o que o usuário já
/// tem salvo não é sobrescrito. Uma única escrita atômica para todas; se o arquivo não pode ser
/// lido, nada é gravado.
pub fn import_into(path: &Path, found: &[SavedConnection]) -> std::io::Result<Merged> {
    let entries: Vec<(&str, &ConnInfo)> = found.iter().map(|s| (s.alias.as_str(), &s.info)).collect();
    let kept = saved::save_many(path, &entries)?;
    let (kept, added): (Vec<String>, Vec<String>) =
        found.iter().map(|s| s.alias.clone()).partition(|alias| kept.contains(alias));
    Ok(Merged { added, kept })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCES: &str = r#"{"connections":{
        "mysql8-1":{"provider":"mysql","driver":"mysql8","name":"Produção (RO)","configuration":{"host":"db.exemplo.com","port":"3307","user":"ro"}},
        "maria-1":{"provider":"mariaDB","driver":"mariaDB","name":"local","configuration":{"host":"127.0.0.1","port":3306}},
        "pg-1":{"provider":"postgresql","driver":"postgres-jdbc","name":"outro","configuration":{"host":"pg","port":"5432"}},
        "m-3":{"provider":"mysql","driver":"mysql8","name":"Produção_(RO)","configuration":{"host":"h2"}}}}"#;
    const CREDS: &str = r##"{"mysql8-1":{"#connection":{"user":"admin","password":"p@ss:w/rd"}},"maria-1":{"#connection":{"user":"root"}}}"##;

    #[test]
    fn so_mysql_e_mariadb_com_senha_do_cofre() {
        let found = parse(SOURCES, Some(CREDS)).unwrap();
        let aliases: Vec<&str> = found.iter().map(|s| s.alias.as_str()).collect();
        assert_eq!(aliases, ["local", "Produ__o__RO_", "Produ__o__RO__2"]);
        let prod = found.iter().find(|s| s.alias == "Produ__o__RO_").unwrap();
        assert_eq!(
            (prod.info.host.as_str(), prod.info.port, prod.info.user.as_str()),
            ("db.exemplo.com", 3307, "admin")
        );
        assert_eq!(prod.info.password.as_deref(), Some("p@ss:w/rd"));
        // a URL gravada no arquivo escapa os caracteres especiais e volta igual
        let again = ConnInfo::from_url(&prod.info.to_url()).unwrap();
        assert_eq!(again.password.as_deref(), Some("p@ss:w/rd"));
    }

    #[test]
    fn sem_senha_guardada_a_senha_fica_omitida() {
        let found = parse(SOURCES, Some(CREDS)).unwrap();
        let local = found.iter().find(|s| s.alias == "local").unwrap();
        assert_eq!(local.info.user, "root");
        assert_eq!(local.info.password, None);
        // sem credentials-config.json: usuário do data-sources.json, senha omitida, porta padrão
        let found = parse(SOURCES, None).unwrap();
        let ro = found.iter().find(|s| s.alias == "Produ__o__RO_").unwrap();
        assert_eq!((ro.info.user.as_str(), ro.info.password.as_ref()), ("ro", None));
        assert_eq!(found.iter().find(|s| s.alias == "Produ__o__RO__2").unwrap().info.port, 3306);
    }

    #[test]
    fn json_invalido_vira_erro_e_sem_conexoes_vira_lista_vazia() {
        assert!(parse("não é json", None).is_err());
        assert!(parse("{}", None).unwrap().is_empty());
    }

    #[test]
    fn importar_nao_sobrescreve_alias_existente() {
        let dir = std::env::temp_dir().join(format!("mygui-dbeaver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".myclirc");
        std::fs::write(&path, "# meu\n[alias_dsn]\nlocal = mysql://eu:segredo@localhost:3306/\n").unwrap();
        let found = parse(SOURCES, Some(CREDS)).unwrap();
        let merged = import_into(&path, &found).unwrap();
        assert_eq!(merged.kept, ["local"]);
        assert_eq!(merged.added.len(), 2);
        let now = saved::load(&path);
        assert_eq!(now.iter().find(|s| s.alias == "local").unwrap().info.user, "eu");
        assert_eq!(now.len(), 3);
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("# meu\n"));
        // repetir não muda nada
        assert!(import_into(&path, &found).unwrap().added.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn importar_preserva_linha_ilegivel_e_nao_toma_o_nome() {
        let dir = std::env::temp_dir().join(format!("mygui-dbeaver-ilegivel-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".myclirc");
        let original = "# meu\n[alias_dsn]\nruim = http://x  # nota\nlocal = mysql://eu:segredo@localhost:3306/\n";
        std::fs::write(&path, original).unwrap();
        let mut found = parse(SOURCES, Some(CREDS)).unwrap();
        // `ruim` é um nome que o app não lê: não pode ser gravado por cima
        found.push(SavedConnection { alias: "ruim".into(), info: found[0].info.clone() });
        let merged = import_into(&path, &found).unwrap();
        assert_eq!(merged.kept, ["local", "ruim"]);
        assert_eq!(merged.added.len(), 2);
        // as linhas que já estavam ficam byte a byte; as novas vêm no fim da seção
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(original), "{text}");
        assert_eq!(saved::load(&path).len(), 3);
        _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn importar_com_arquivo_ilegivel_para_sem_gravar() {
        let dir = std::env::temp_dir().join(format!("mygui-dbeaver-leitura-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".myclirc");
        let bruto = [b'[', 0xff, b'\n'];
        std::fs::write(&path, bruto).unwrap();
        let found = parse(SOURCES, None).unwrap();
        assert!(import_into(&path, &found).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bruto);
        _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decifra_com_o_openssl_do_sistema() {
        // credentials-config.json de exemplo: IV de 16 zeros + {"a":1} cifrado com a chave padrão
        let Ok(enc) = Command::new("openssl")
            .args(["enc", "-aes-128-cbc", "-K", KEY_HEX, "-iv", "00000000000000000000000000000000"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
        else {
            return; // sem openssl no ambiente de teste
        };
        let mut enc = enc;
        enc.stdin.take().unwrap().write_all(br#"{"a":1}"#).unwrap();
        let cipher = enc.wait_with_output().unwrap().stdout;
        let mut raw = vec![0u8; 16];
        raw.extend(cipher);
        assert_eq!(decrypt(&raw).unwrap(), r#"{"a":1}"#);
    }

    #[test]
    fn importa_allow_public_key_retrieval_e_server_rsa_key() {
        let json = r#"{"connections":{
            "sha-bool":{"provider":"mysql","driver":"mysql8","name":"sha_bool","configuration":{"host":"h1","properties":{"allowPublicKeyRetrieval":true,"serverRSAPublicKeyFile":"/tmp/k1.pem"}}},
            "sha-str":{"provider":"mysql","driver":"mysql8","name":"sha_str","configuration":{"host":"h2","properties":{"allowPublicKeyRetrieval":"true"}}},
            "sha-off":{"provider":"mysql","driver":"mysql8","name":"sha_off","configuration":{"host":"h3","properties":{"allowPublicKeyRetrieval":false,"serverRSAPublicKeyFile":""}}}
        }}"#;
        let found = parse(json, None).unwrap();
        let by = |name: &str| &found.iter().find(|s| s.alias == name).unwrap().info;
        assert!(by("sha_bool").allow_public_key_retrieval);
        assert_eq!(by("sha_bool").server_key_path, Some(PathBuf::from("/tmp/k1.pem")));
        assert!(by("sha_str").allow_public_key_retrieval);
        assert_eq!(by("sha_str").server_key_path, None);
        assert!(!by("sha_off").allow_public_key_retrieval);
        assert_eq!(by("sha_off").server_key_path, None);
    }
}
