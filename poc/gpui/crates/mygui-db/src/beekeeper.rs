//! Importação das conexões MySQL/MariaDB do Beekeeper Studio: lê o `app.db` (SQLite) e o `.key`
//! locais e devolve conexões prontas para o `~/.myclirc`. Nada sai da máquina e nenhuma senha é
//! registrada em log. A gravação é a mesma do DBeaver (`dbeaver::import_into`).
//!
//! O Beekeeper cifra com o `simple-encryptor`: HMAC (64 hex) + IV (32 hex) + AES-256-CBC em
//! base64, chave = SHA-256 do segredo, texto = JSON do valor. O `.key` guarda, cifrado com uma
//! chave fixa do Beekeeper, o `encryptionKey` que cifra as senhas das conexões.
use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::dbeaver::alias_of;
use crate::{ConnInfo, SavedConnection, SslMode};

/// Chave fixa do Beekeeper para o arquivo `.key` (publicada no código-fonte dele).
const KEY_FILE_SECRET: &str = "38782F413F442A472D4B6150645367566B59703373367639792442264529482B";

/// Pastas de dados do Beekeeper que existem (com `app.db`), a mais recente primeiro: instalação
/// comum (deb/AppImage), flatpak e snap.
pub fn find_dirs(home: &Path) -> Vec<PathBuf> {
    let candidates = [
        home.join(".config/beekeeper-studio"),
        home.join(".var/app/io.beekeeperstudio.Studio/config/beekeeper-studio"),
        home.join("snap/beekeeper-studio/current/.config/beekeeper-studio"),
    ];
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = candidates
        .into_iter()
        .filter_map(|dir| {
            let modified = std::fs::metadata(dir.join("app.db")).and_then(|m| m.modified()).ok()?;
            Some((modified, dir))
        })
        .collect();
    found.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    found.into_iter().map(|(_, dir)| dir).collect()
}

/// Uma linha de `saved_connection`, só com o que a importação usa.
#[derive(Debug, Clone, Default)]
pub struct Row {
    pub name: String,
    pub connection_type: String,
    pub host: Option<String>,
    pub port: Option<i64>,
    pub username: Option<String>,
    /// Senha ainda cifrada.
    pub password: Option<String>,
    pub ssl: bool,
    pub ssl_ca: Option<String>,
    pub ssl_cert: Option<String>,
    pub ssl_key: Option<String>,
    pub ssh_enabled: bool,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<i64>,
    pub ssh_username: Option<String>,
}

/// Lê as conexões MySQL/MariaDB de uma pasta de dados do Beekeeper.
pub fn read_dir(dir: &Path) -> Result<Vec<SavedConnection>, String> {
    let key = match std::fs::read_to_string(dir.join(".key")) {
        Ok(raw) => Some(encryption_key(&raw)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!(".key do Beekeeper: {e}")),
    };
    let rows = load_rows(&dir.join("app.db"))?;
    Ok(parse(rows, |blob| key.as_deref().and_then(|k| decrypt_string(blob, k).ok())))
}

/// Lê `saved_connection` do `app.db` em modo somente leitura (o Beekeeper pode estar aberto).
fn load_rows(path: &Path) -> Result<Vec<Row>, String> {
    let err = |e: rusqlite::Error| format!("{}: {e}", path.display());
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(err)?;
    let mut stmt = db
        .prepare(
            "SELECT name, connectionType, host, port, username, password, ssl, sslCaFile, sslCertFile, \
             sslKeyFile, sshEnabled, sshHost, sshPort, sshUsername FROM saved_connection ORDER BY id",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Row {
                name: r.get(0)?,
                connection_type: r.get(1)?,
                host: r.get(2)?,
                port: r.get(3)?,
                username: r.get(4)?,
                password: r.get(5)?,
                ssl: r.get::<_, Option<bool>>(6)?.unwrap_or(false),
                ssl_ca: r.get(7)?,
                ssl_cert: r.get(8)?,
                ssl_key: r.get(9)?,
                ssh_enabled: r.get::<_, Option<bool>>(10)?.unwrap_or(false),
                ssh_host: r.get(11)?,
                ssh_port: r.get(12)?,
                ssh_username: r.get(13)?,
            })
        })
        .map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}

/// Parte pura da importação: linhas do `app.db` + uma função que decifra a senha.
/// Só entram as conexões MySQL/MariaDB com host; senha que não decifra (ou não foi lembrada)
/// fica omitida e a v2 pergunta ao conectar. Nomes que viram o mesmo alias ganham `_2`, `_3`…
pub fn parse(rows: Vec<Row>, decrypt: impl Fn(&str) -> Option<String>) -> Vec<SavedConnection> {
    let nonempty = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for (i, row) in rows.into_iter().enumerate() {
        let kind = row.connection_type.to_lowercase();
        if !(kind == "mysql" || kind == "mariadb") {
            continue;
        }
        let Some(host) = nonempty(row.host) else { continue };
        let port = row.port.and_then(|p| u16::try_from(p).ok()).unwrap_or(3306);
        let password = row.password.as_deref().filter(|p| !p.is_empty()).and_then(&decrypt).filter(|p| !p.is_empty());
        let ssl_ca = nonempty(row.ssl_ca).map(PathBuf::from);
        let ssl_cert = nonempty(row.ssl_cert).map(PathBuf::from);
        let ssl_key = nonempty(row.ssl_key).map(PathBuf::from);
        let ssl_mode = match (row.ssl, ssl_ca.is_some()) {
            (false, _) => SslMode::Disabled,
            (true, true) => SslMode::VerifyCa,
            (true, false) => SslMode::Required,
        };
        // o túnel da v2 é `usuário@bastion` na porta 22; com outra porta, a conexão vem sem túnel
        let ssh_host =
            nonempty(row.ssh_host).filter(|_| row.ssh_enabled && row.ssh_port.is_none_or(|p| p == 22)).map(|h| {
                match nonempty(row.ssh_username) {
                    Some(u) => format!("{u}@{h}"),
                    None => h,
                }
            });
        let base = alias_of(&row.name, &format!("beekeeper_{}", i + 1));
        let mut alias = base.clone();
        let mut n = 2;
        while !taken.insert(alias.clone()) {
            alias = format!("{base}_{n}");
            n += 1;
        }
        out.push(SavedConnection {
            alias,
            info: ConnInfo {
                host,
                port,
                user: row.username.unwrap_or_default(),
                password,
                db: None,
                ssl_mode,
                ssl_ca,
                ssl_cert,
                ssl_key,
                ssh_host,
                allow_public_key_retrieval: false,
                server_key_path: None,
            },
        });
    }
    out.sort_by_key(|s| s.alias.to_lowercase());
    out
}

/// Decifra o `.key` e devolve o `encryptionKey` das senhas.
fn encryption_key(raw: &str) -> Result<String, String> {
    let text = decrypt_raw(raw, KEY_FILE_SECRET).map_err(|e| format!(".key do Beekeeper: {e}"))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|_| ".key do Beekeeper em formato desconhecido".to_string())?;
    value
        .get("encryptionKey")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ".key do Beekeeper sem encryptionKey".to_string())
}

/// Decifra um valor que o Beekeeper gravou como texto (o JSON de uma string).
fn decrypt_string(blob: &str, key: &str) -> Result<String, String> {
    let text = decrypt_raw(blob, key)?;
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::String(s)) => Ok(s),
        _ => Err("valor decifrado não é texto".into()),
    }
}

/// `simple-encryptor` → texto puro, com o `openssl` do sistema (como no DBeaver).
fn decrypt_raw(blob: &str, secret: &str) -> Result<String, String> {
    let blob = blob.trim();
    let (Some(iv), Some(body)) = (blob.get(64..96), blob.get(96..)) else {
        return Err("valor cifrado curto demais".into());
    };
    if body.is_empty() || !iv.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("valor cifrado em formato desconhecido".into());
    }
    let key: String = Sha256::digest(secret.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let mut child = Command::new("openssl")
        .args(["enc", "-d", "-aes-256-cbc", "-K", &key, "-iv", iv, "-base64", "-A"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("precisa do `openssl` no PATH para ler as senhas do Beekeeper: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("openssl sem entrada")?;
    let input = body.as_bytes().to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().map_err(|e| format!("openssl: {e}"))?;
    _ = writer.join();
    if !out.status.success() {
        return Err("não deu para decifrar".into());
    }
    String::from_utf8(out.stdout).map_err(|_| "valor decifrado não é UTF-8".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, kind: &str, host: &str) -> Row {
        Row { name: name.into(), connection_type: kind.into(), host: Some(host.into()), ..Row::default() }
    }

    #[test]
    fn so_mysql_e_mariadb_com_host() {
        let rows = vec![
            Row {
                port: Some(3307),
                username: Some("ro".into()),
                password: Some("x".into()),
                ..row("Produção", "mysql", "db.exemplo.com")
            },
            row("local", "mariadb", "127.0.0.1"),
            row("pg", "postgresql", "pg"),
            row("sem host", "mysql", " "),
            row("Produção", "mysql", "h2"),
        ];
        let found = parse(rows, |_| Some("segredo".into()));
        let aliases: Vec<&str> = found.iter().map(|s| s.alias.as_str()).collect();
        assert_eq!(aliases, ["local", "Produ__o", "Produ__o_2"]);
        let prod = &found[1];
        assert_eq!((prod.info.host.as_str(), prod.info.port, prod.info.user.as_str()), ("db.exemplo.com", 3307, "ro"));
        assert_eq!(prod.info.password.as_deref(), Some("segredo"));
        // sem senha guardada: omitida, porta padrão
        assert_eq!((found[0].info.password.as_ref(), found[0].info.port), (None, 3306));
    }

    #[test]
    fn senha_que_nao_decifra_fica_omitida() {
        let rows = vec![Row { password: Some("lixo".into()), ..row("a", "mysql", "h") }];
        assert_eq!(parse(rows, |_| None)[0].info.password, None);
    }

    #[test]
    fn ssl_e_tunel_ssh() {
        let rows = vec![
            Row { ssl: true, ..row("tls", "mysql", "h") },
            Row { ssl: true, ssl_ca: Some("/ca.pem".into()), ..row("ca", "mysql", "h") },
            Row {
                ssh_enabled: true,
                ssh_host: Some("bastion".into()),
                ssh_username: Some("eu".into()),
                ..row("ssh", "mysql", "h")
            },
            Row {
                ssh_enabled: true,
                ssh_host: Some("bastion".into()),
                ssh_port: Some(2222),
                ..row("ssh2", "mysql", "h")
            },
        ];
        let found = parse(rows, |_| None);
        let by = |a: &str| found.iter().find(|s| s.alias == a).unwrap().info.clone();
        assert_eq!(by("tls").ssl_mode, SslMode::Required);
        assert_eq!((by("ca").ssl_mode, by("ca").ssl_ca), (SslMode::VerifyCa, Some(PathBuf::from("/ca.pem"))));
        assert_eq!(by("ssh").ssh_host.as_deref(), Some("eu@bastion"));
        assert_eq!(by("ssh2").ssh_host, None);
    }

    /// Cifra como o `simple-encryptor` (HMAC fictício: a leitura não o confere).
    fn encrypt(plain: &str, secret: &str) -> Option<String> {
        let key: String = Sha256::digest(secret.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let iv = "000102030405060708090a0b0c0d0e0f";
        let mut child = Command::new("openssl")
            .args(["enc", "-aes-256-cbc", "-K", &key, "-iv", iv, "-base64", "-A"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        child.stdin.take()?.write_all(plain.as_bytes()).ok()?;
        let out = child.wait_with_output().ok()?;
        Some(format!("{}{iv}{}", "0".repeat(64), String::from_utf8(out.stdout).ok()?))
    }

    #[test]
    fn decifra_key_e_senha_como_o_beekeeper() {
        let Some(key_file) = encrypt(r#"{"encryptionKey":"abc123"}"#, KEY_FILE_SECRET) else {
            return; // sem openssl no ambiente de teste
        };
        let key = encryption_key(&key_file).unwrap();
        assert_eq!(key, "abc123");
        let password = encrypt(r#""p@ss:w/rd""#, &key).unwrap();
        assert_eq!(decrypt_string(&password, &key).unwrap(), "p@ss:w/rd");
        assert!(decrypt_string(&password, "outra").is_err());
        assert!(decrypt_raw("curto", &key).is_err());
    }
}
