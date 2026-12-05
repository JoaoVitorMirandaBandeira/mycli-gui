//! Log da v2 em arquivo (`~/.cache/my-gui/v2.log`), com rotação simples: passou de `MAX_BYTES`, o
//! arquivo vira `v2.log.1` (o anterior é descartado) e um novo começa. O `~/.cache/my-gui/log` é
//! da v1 e do `bin/my` (que redireciona o stderr da v2 para lá); este é só da v2.
//!
//! Nunca registre senhas: nada aqui recebe a URL de conexão, e toda linha ainda passa por
//! [`redact`], que troca a senha de qualquer `scheme://usuário:senha@host` e de `password=…`.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// Arquivo de log com tamanho limitado.
pub struct FileLog {
    path: PathBuf,
    file: File,
    written: u64,
    max: u64,
}

impl FileLog {
    pub fn open(path: PathBuf, max: u64) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            create_private_dir(dir)?;
        }
        if fs::metadata(&path).is_ok_and(|m| m.len() >= max) {
            fs::rename(&path, rotated_path(&path))?;
        }
        let file = open_append(&path)?;
        let written = file.metadata()?.len();
        Ok(FileLog { path, file, written, max })
    }

    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        let len = line.len() as u64 + 1;
        if self.written > 0 && self.written + len > self.max {
            fs::rename(&self.path, rotated_path(&self.path))?;
            self.file = open_append(&self.path)?;
            self.written = 0;
        }
        writeln!(self.file, "{line}")?;
        self.written += len;
        Ok(())
    }
}

pub fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

/// `~/.cache/my-gui/v2.log`.
pub fn default_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).filter(|h| !h.is_empty())?;
    Some(Path::new(&home).join(".cache").join("my-gui").join("v2.log"))
}

static LOG: OnceLock<Mutex<FileLog>> = OnceLock::new();

/// Liga o log do processo. Sem pasta de cache gravável, o app segue sem log em arquivo.
pub fn init() {
    let Some(path) = default_path() else { return };
    match FileLog::open(path, MAX_BYTES) {
        Ok(log) => _ = LOG.set(Mutex::new(log)),
        Err(e) => eprintln!("my-gui: sem log em arquivo: {e}"),
    }
    install_panic_hook();
}

fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        error(&format!("pânico: {info}"));
        previous(info);
    }));
}

pub fn log(level: Level, message: &str) {
    let Some(log) = LOG.get() else { return };
    let line = format_line(now_secs(), level, message);
    if let Ok(mut log) = log.lock() {
        _ = log.write_line(&line);
    }
}

pub fn info(message: &str) {
    log(Level::Info, message);
}

pub fn warn(message: &str) {
    log(Level::Warn, message);
}

pub fn error(message: &str) {
    log(Level::Error, message);
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default()
}

/// Uma linha: data UTC, nível e mensagem sem quebras de linha e sem senhas.
pub fn format_line(secs: u64, level: Level, message: &str) -> String {
    let clean = redact(message).replace(['\n', '\r'], " ");
    format!("{} {} {clean}", utc_stamp(secs), level.label())
}

/// `AAAA-MM-DDTHH:MM:SSZ` (sem depender de crate de datas).
pub fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // dias desde 1970-01-01 → data civil (algoritmo de Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Troca a senha de `scheme://usuário:senha@host` e o valor de `password=` por `***`.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail.find(|c: char| c.is_whitespace() || "/?#\"'".contains(c)).unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => match authority[..at].find(':') {
                Some(colon) => {
                    out.push_str(&authority[..=colon]);
                    out.push_str("***");
                    out.push_str(&authority[at..]);
                }
                None => out.push_str(authority),
            },
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    redact_password_keys(&out)
}

fn redact_password_keys(text: &str) -> String {
    const KEY: &str = "password=";
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(found) = lower[pos..].find(KEY) {
        let value_start = pos + found + KEY.len();
        out.push_str(&text[pos..value_start]);
        let value_end = text[value_start..]
            .find(|c: char| c.is_whitespace() || c == '&' || c == ';')
            .map_or(text.len(), |n| value_start + n);
        out.push_str("***");
        pos = value_end;
    }
    out.push_str(&text[pos..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mygui-log-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn utc_stamp_known_dates() {
        assert_eq!(utc_stamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_stamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_stamp(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(utc_stamp(1_796_472_000), "2026-12-05T12:00:00Z");
    }

    #[test]
    fn redact_url_passwords() {
        assert_eq!(
            redact("abrindo mysql://root:s3nh@a@127.0.0.1:3306/db ok"),
            "abrindo mysql://root:***@127.0.0.1:3306/db ok"
        );
        assert_eq!(redact("mysql://root@host/db"), "mysql://root@host/db");
        assert_eq!(redact("sem url"), "sem url");
        assert_eq!(redact("a mysql://u:p@h b mysql://v:q@i/"), "a mysql://u:***@h b mysql://v:***@i/");
    }

    #[test]
    fn redact_password_keys() {
        assert_eq!(redact("host=h Password=segredo user=u"), "host=h Password=*** user=u");
        assert_eq!(redact("x?password=abc&ssl=1"), "x?password=***&ssl=1");
    }

    #[test]
    fn format_line_is_single_line_and_clean() {
        let line = format_line(0, Level::Error, "falhou\nmysql://u:segredo@h/");
        assert_eq!(line, "1970-01-01T00:00:00Z ERROR falhou mysql://u:***@h/");
    }

    #[test]
    fn rotates_when_the_limit_is_reached() {
        let dir = temp_dir("rot");
        let path = dir.join("v2.log");
        let mut log = FileLog::open(path.clone(), 64).unwrap();
        for i in 0..10 {
            log.write_line(&format!("linha {i:02} com algum texto")).unwrap();
        }
        let current = fs::read_to_string(&path).unwrap();
        let old = fs::read_to_string(rotated_path(&path)).unwrap();
        assert!(current.len() <= 64 && old.len() <= 64, "{} / {}", current.len(), old.len());
        assert!(current.contains("linha 09"), "{current}");
        assert!(!old.is_empty());
        // só existem o atual e o .1
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn open_rotates_an_oversized_existing_file() {
        let dir = temp_dir("open");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v2.log");
        fs::write(&path, "x".repeat(100)).unwrap();
        let mut log = FileLog::open(path.clone(), 64).unwrap();
        log.write_line("novo").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "novo\n");
        assert_eq!(fs::read_to_string(rotated_path(&path)).unwrap().len(), 100);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("perm");
        let path = dir.join("sub").join("v2.log");
        FileLog::open(path.clone(), 1024).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        fs::remove_dir_all(&dir).unwrap();
    }
}
