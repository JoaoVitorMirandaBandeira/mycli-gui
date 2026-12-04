//! Atualizador da v2 (#91): consulta as releases do GitHub, escolhe a versão do canal certo,
//! baixa o `.tar.xz`, confere o SHA-256 antes de extrair e troca o executável com rollback.
//! Sem interface: o `mygui-ui` chama daqui em segundo plano.
pub mod net;
pub mod release;
pub mod replace;
pub mod sha;
pub mod version;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub use net::Checker;
pub use release::{Package, Release, select_update};
pub use version::Version;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sem conexão com o GitHub: {0}")]
    Network(String),
    #[error("resposta inesperada do GitHub: {0}")]
    Api(String),
    #[error("origem não permitida para a atualização: {0}")]
    Origin(String),
    #[error("SHA-256 não confere com o publicado na release; a atualização foi descartada")]
    Checksum,
    #[error("pacote de atualização inválido: {0}")]
    Archive(String),
    #[error("{0}")]
    Install(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Como reiniciar o app depois de trocar o executável: os mesmos argumentos e, se a conexão
/// veio de `MYGUI_DSN` ou da entrada padrão, a mesma URL (pela entrada padrão, nunca por argumento).
#[derive(Debug, Clone)]
pub struct Relaunch {
    pub args: Vec<OsString>,
    pub dsn: Option<String>,
}

/// Baixa, confere e instala `pkg` no lugar de `current_exe`. Em sucesso, o processo novo já
/// está de pé e quem chamou deve encerrar. Em qualquer falha antes da troca, nada muda; se o
/// processo novo não se mantiver de pé, a versão anterior volta sozinha (`.bak`).
pub fn install(pkg: &Package, current_exe: &Path, relaunch: &Relaunch) -> Result<(), Error> {
    if is_dev_build(current_exe) {
        return Err(Error::Install(
            "esta cópia parece um build de desenvolvimento; atualize pelo git, não por aqui".into(),
        ));
    }
    let work = WorkDir::new()?;
    let archive = work.path().join(&pkg.archive.name);
    net::download(&pkg.archive.url, &archive, net::MAX_ARCHIVE)?;
    let checksum = net::fetch_text(&pkg.checksum.url, net::MAX_CHECKSUM)?;
    let expected = sha::parse_checksum_file(&checksum, &pkg.archive.name)?;
    sha::verify_file(&archive, &expected)?;
    let staged = work.path().join("my-gui");
    release::extract_binary(&archive, &pkg.tag, &staged)?;
    replace::apply(current_exe, &staged, |exe| relaunch_and_check(exe, relaunch))
}

/// Um build de desenvolvimento (dentro de `target/` ou de um checkout git) não é trocado.
pub fn is_dev_build(exe: &Path) -> bool {
    exe.components().any(|c| c.as_os_str() == "target")
        || exe.ancestors().skip(1).take(4).any(|d| d.join(".git").exists())
}

/// Sobe o executável novo com os argumentos antigos e confere que ele se mantém de pé.
fn relaunch_and_check(exe: &Path, relaunch: &Relaunch) -> Result<(), String> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const HEALTH_WINDOW: Duration = Duration::from_secs(2);

    let explicit = relaunch.dsn.is_some();
    let mut cmd = Command::new(exe);
    cmd.args(&relaunch.args);
    if explicit && !relaunch.args.iter().any(|a| a == "--dsn-stdin") {
        cmd.arg("--dsn-stdin");
    }
    cmd.stdin(if explicit { Stdio::piped() } else { Stdio::null() });
    let mut child = cmd.spawn().map_err(|e| format!("não foi possível iniciar a nova versão: {e}"))?;
    if let (Some(dsn), Some(mut stdin)) = (&relaunch.dsn, child.stdin.take()) {
        // Se o processo sair antes de ler, o `try_wait` abaixo mostra o erro.
        _ = writeln!(stdin, "{dsn}");
    }
    let deadline = Instant::now() + HEALTH_WINDOW;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Err(format!("a nova versão saiu ao iniciar ({status})")),
            Ok(None) if Instant::now() >= deadline => return Ok(()),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("não foi possível acompanhar a nova versão: {e}")),
        }
    }
}

/// Pasta temporária da atualização, apagada ao sair (sucesso ou erro).
struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> Result<Self, Error> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let dir = std::env::temp_dir().join(format!("my-gui-update-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(WorkDir(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::PathBuf;

    /// Pasta vazia e exclusiva para o teste (sem dependência extra).
    pub fn scratch(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let dir = std::env::temp_dir().join(format!("mygui-update-test-{}-{name}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("pasta de teste");
        dir
    }
}
