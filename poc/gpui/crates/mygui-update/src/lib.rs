//! Atualizador da v2 (#91): consulta as releases do GitHub, escolhe a versão do canal certo,
//! baixa o `.tar.xz`, confere o SHA-256 antes de extrair e troca o executável com rollback.
//! Sem interface: o `mygui-ui` chama daqui em segundo plano.
pub mod contributors;
pub mod net;
pub mod release;
pub mod replace;
pub mod sha;
mod signature;
pub mod version;

use std::ffi::OsString;
use std::fmt;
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
    #[error("não foi possível autenticar a assinatura Ed25519 da atualização")]
    Signature,
    #[error("pacote de atualização inválido: {0}")]
    Archive(String),
    #[error("{0}")]
    Install(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Como reiniciar o app depois de trocar o executável: os mesmos argumentos e, se a conexão
/// veio de `MYGUI_DSN` ou da entrada padrão, a mesma URL (pela entrada padrão, nunca por argumento).
#[derive(Clone)]
pub struct Relaunch {
    pub args: Vec<OsString>,
    pub dsn: Option<String>,
}

impl fmt::Debug for Relaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Relaunch").field("args", &self.args).field("dsn", &self.dsn.as_ref().map(|_| "***")).finish()
    }
}

/// Baixa, confere e instala `pkg` no lugar de `current_exe`. Em sucesso, o processo novo já
/// está de pé e quem chamou deve encerrar. Em qualquer falha antes da troca, nada muda; se o
/// processo novo não se mantiver de pé, a versão anterior volta sozinha (`.bak`).
pub fn install(pkg: &Package, current_exe: &Path, relaunch: &Relaunch) -> Result<(), Error> {
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    check_install_target(current_exe, appimage.as_deref(), appdir.as_deref())?;
    let work = WorkDir::new()?;
    let archive = work.path().join(&pkg.archive.name);
    let checksum = net::fetch_text(&pkg.checksum.url, net::MAX_CHECKSUM)?;
    let expected = sha::parse_checksum_file(&checksum, &pkg.archive.name)?;
    if !pkg.version.is_prerelease() {
        let signature = pkg.signature.as_ref().ok_or(Error::Signature)?;
        let signed = net::fetch_text(&signature.url, net::MAX_CHECKSUM)?;
        signature::verify(
            option_env!("MYGUI_RELEASE_PUBLIC_KEY").ok_or(Error::Signature)?,
            checksum.as_bytes(),
            signed.trim(),
        )?;
    }
    net::download(&pkg.archive.url, &archive, net::MAX_ARCHIVE)?;
    sha::verify_file(&archive, &expected)?;
    let staged = work.path().join("my-gui");
    release::extract_binary(&archive, &pkg.tag, &staged)?;
    replace::apply(current_exe, &staged, |exe| relaunch_and_check(exe, relaunch))
}

/// Um build de desenvolvimento (dentro de `target/`, de um `CARGO_TARGET_DIR` como
/// `cargo-target/` ou de um checkout git) não é trocado.
pub fn is_dev_build(exe: &Path) -> bool {
    exe.components().any(|c| matches!(c.as_os_str().to_str(), Some("target" | "cargo-target")))
        || exe
            .ancestors()
            .skip(1)
            .take(4)
            .any(|d| d.join(".git").exists() || d.join(".cargo-lock").exists() || d.join(".rustc_info.json").exists())
}

/// Um executável instalado pelo gerenciador de pacotes do sistema (ex.: `.deb` em `/usr/bin`)
/// não deve ser substituído à mão pelo atualizador interno.
pub fn is_system_package(exe: &Path) -> bool {
    exe.starts_with("/usr/bin") || exe.starts_with("/bin")
}

/// Instalado por loja, em pasta somente leitura: Snap Store (`/snap/my-gui/<rev>/...`) ou
/// Flatpak (`/app/bin/my-gui` dentro da sandbox). Quem atualiza é a loja.
pub fn is_store_package(exe: &Path) -> bool {
    exe.starts_with("/snap/") || exe.starts_with("/app/")
}

/// Rodando de dentro de um AppImage montado (pasta somente leitura): o executável está dentro
/// de `$APPDIR` e o arquivo que o usuário baixou é `$APPIMAGE`. Como no `mcp_program`, só vale
/// quando o executável está dentro de `$APPDIR`, para não pegar variável herdada de outro app.
/// A atualização é baixar o AppImage novo da release, nunca trocar o arquivo montado.
pub fn is_appimage(exe: &Path, appimage: Option<&Path>, appdir: Option<&Path>) -> bool {
    let (Some(_), Some(dir)) = (appimage, appdir) else { return false };
    // `current_exe` resolve links simbólicos, mas `$APPDIR` pode vir com o caminho do link.
    exe.starts_with(dir) || std::fs::canonicalize(dir).is_ok_and(|dir| exe.starts_with(dir))
}

/// Recusa trocar o executável quando ele vem de build de desenvolvimento, loja, AppImage ou
/// pacote do sistema; nesses casos a atualização é outro caminho (git, loja, release ou apt).
fn check_install_target(exe: &Path, appimage: Option<&Path>, appdir: Option<&Path>) -> Result<(), Error> {
    if is_store_package(exe) {
        return Err(Error::Install(
            "esta cópia veio de uma loja (Snap Store ou Flatpak), que a atualiza sozinha".into(),
        ));
    }
    if is_appimage(exe, appimage, appdir) {
        return Err(Error::Install(
            "esta cópia está rodando como AppImage; baixe o AppImage novo da página da release".into(),
        ));
    }
    if is_dev_build(exe) {
        return Err(Error::Install(
            "esta cópia parece um build de desenvolvimento; atualize pelo git, não por aqui".into(),
        ));
    }
    if is_system_package(exe) {
        return Err(Error::Install(
            "esta cópia foi instalada por pacote do sistema; atualize com sudo apt upgrade ou instalando o .deb novo"
                .into(),
        ));
    }
    Ok(())
}

/// Volta ao executável anterior, o `.bak` guardado pela última troca (`my-gui --rollback`, #46). Não abre
/// janela nem usa a rede. Devolve a versão que ficou no lugar. Cópias que o atualizador não troca são
/// recusadas antes de qualquer leitura, com a mesma regra de `check_install_target`.
pub fn rollback(current_exe: &Path) -> Result<String, Error> {
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    check_rollback_target(current_exe, appimage.as_deref(), appdir.as_deref())?;
    replace::rollback(current_exe, read_version)
}

/// Mesma ordem e mesmos critérios de `check_install_target`, com o que fazer em cada caso: o atualizador
/// não troca essas cópias, então a versão anterior vem pelo mesmo canal que instalou a atual.
fn check_rollback_target(exe: &Path, appimage: Option<&Path>, appdir: Option<&Path>) -> Result<(), Error> {
    if is_store_package(exe) {
        return Err(Error::Install(
            "esta cópia veio de uma loja (Snap Store ou Flatpak): volte a versão pela loja (no Snap, `snap revert my-gui`)"
                .into(),
        ));
    }
    if is_appimage(exe, appimage, appdir) {
        return Err(Error::Install(
            "esta cópia está rodando como AppImage: para voltar, use o AppImage da versão anterior, da página da release"
                .into(),
        ));
    }
    if is_dev_build(exe) {
        return Err(Error::Install(
            "esta cópia parece um build de desenvolvimento: para voltar, faça checkout da versão anterior no git"
                .into(),
        ));
    }
    if is_system_package(exe) {
        return Err(Error::Install(
            "esta cópia foi instalada por pacote do sistema: instale o .deb da versão anterior (sudo apt install ./my-gui-vX.Y.Z-linux-amd64.deb)"
                .into(),
        ));
    }
    Ok(())
}

/// Texto da ajuda da CLI que tem `--version` (#76). As versões de antes (v2.0.0-alpha.19 e anteriores, que já
/// tinham o atualizador) não conhecem a opção e, sem ela, abrem a janela: por isso só se roda o que tem esta marca.
const CLI_MARK: &[u8] = "Uso: my-gui [OPÇÕES] [ALIAS]".as_bytes();

/// A versão do executável `bak`, lida com `--version` (que sai antes de abrir janela). Só roda o que tem a
/// marca da CLI nova; sem `MYGUI_DSN` no ambiente e com prazo.
fn read_version(bak: &Path) -> Result<String, String> {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const VERSION_WAIT: Duration = Duration::from_secs(5);

    let conteudo = std::fs::read(bak).map_err(|e| format!("não foi possível ler a cópia anterior: {e}"))?;
    if !conteudo.windows(CLI_MARK.len()).any(|janela| janela == CLI_MARK) {
        return Err("é de antes da opção --version, e rodá-la poderia abrir a janela".into());
    }
    let mut child = Command::new(bak)
        .arg("--version")
        .env_remove("MYGUI_DSN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("não foi possível rodar a cópia anterior: {e}"))?;
    let deadline = Instant::now() + VERSION_WAIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                _ = child.kill();
                _ = child.wait();
                return Err("não respondeu a --version a tempo".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("não foi possível acompanhar a cópia anterior: {e}")),
        }
    };
    if !status.success() {
        return Err(format!("saiu com {status} em --version"));
    }
    let mut saida = String::new();
    if let Some(mut out) = child.stdout.take() {
        out.read_to_string(&mut saida).map_err(|e| e.to_string())?;
    }
    saida
        .trim()
        .strip_prefix("my-gui ")
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "resposta inesperada em --version".to_string())
}

/// O app de loja que roda dentro de uma sandbox (Snap ou Flatpak), pelo nome que o usuário vê. Nessa
/// sandbox, o app não alcança o `claude` (que fica fora dela): a conexão com o Claude Code só pode ser copiada.
pub fn sandboxed_package(exe: &Path) -> Option<&'static str> {
    if exe.starts_with("/snap/") {
        Some("Snap Store")
    } else if exe.starts_with("/app/") {
        Some("Flatpak")
    } else {
        None
    }
}

/// App ID do Flatpak (`flatpak/io.github.JoaoVitorMirandaBandeira.mycli_gui.yml`).
pub const FLATPAK_ID: &str = "io.github.JoaoVitorMirandaBandeira.mycli_gui";

/// Os argumentos com que outro programa (o Claude Code, por exemplo) inicia o my-gui, e que continuam
/// valendo depois de uma atualização. O executável vem de `current_exe`; no Linux, o arquivo trocado
/// por `.deb` aparece com ` (deleted)` no fim, e esse sufixo sai. Dentro de um AppImage, o caminho
/// que vale é o do arquivo (`$APPIMAGE`), porque `current_exe` aponta para a montagem temporária.
/// `$APPIMAGE` só conta se o executável estiver dentro de `$APPDIR`, para não pegar a variável herdada
/// de outro app. Snap e Flatpak têm comando próprio, que chama o app pela loja.
pub fn mcp_program(exe: &Path, appimage: Option<&Path>, appdir: Option<&Path>) -> Vec<String> {
    if exe.starts_with("/snap/") {
        return vec!["/snap/bin/my-gui".into()];
    }
    if exe.starts_with("/app/") {
        return vec!["flatpak".into(), "run".into(), FLATPAK_ID.into()];
    }
    if let Some(image) = appimage
        && is_appimage(exe, Some(image), appdir)
    {
        return vec![image.to_string_lossy().into_owned()];
    }
    let shown = exe.to_string_lossy();
    vec![shown.strip_suffix(" (deleted)").unwrap_or(&shown).to_string()]
}

/// Fonte do repositório apt do projeto (#229), criada pelas instruções do README.
pub const APT_SOURCE: &str = "/etc/apt/sources.list.d/my-gui.sources";
/// O que quem instalou pelo repositório apt roda para atualizar.
pub const APT_UPGRADE: &str = "sudo apt update && sudo apt upgrade";

/// Pacote do sistema com o repositório apt do projeto configurado: o `apt upgrade` atualiza.
pub fn is_apt_managed(exe: &Path, apt_source: &Path) -> bool {
    is_system_package(exe) && apt_source.is_file()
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

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;

    use super::{
        Error, FLATPAK_ID, Package, Relaunch, Version, check_install_target, install, is_appimage, is_apt_managed,
        is_dev_build, is_store_package, is_system_package, mcp_program, sandboxed_package, testutil::scratch,
    };
    use crate::release::Asset;

    #[test]
    fn relaunch_debug_redacts_dsn() {
        let secret = "s3nha_super_secreta_91";
        let relaunch = Relaunch {
            args: vec![OsString::from("--flag")],
            dsn: Some(format!("mysql://root:{secret}@127.0.0.1:3306/demo")),
        };
        let dbg = format!("{relaunch:?}");
        assert!(!dbg.contains(secret), "Relaunch Debug vazou a senha: {dbg}");
        assert!(!dbg.contains("mysql://"), "Relaunch Debug vazou a DSN: {dbg}");
        assert!(dbg.contains("***"), "Relaunch Debug deveria redatar dsn com ***: {dbg}");
        assert!(dbg.contains("--flag"), "Relaunch Debug deve preservar args: {dbg}");

        let no_dsn = Relaunch { args: vec![], dsn: None };
        let dbg_none = format!("{no_dsn:?}");
        assert!(dbg_none.contains("None"), "Relaunch sem DSN deveria exibir None: {dbg_none}");
        assert!(!dbg_none.contains("***"), "Relaunch sem DSN não deveria exibir ***: {dbg_none}");
    }

    #[test]
    fn is_dev_build_detecta_target_compartilhado_e_git() {
        assert!(is_dev_build(Path::new("/repo/poc/gpui/target/debug/my-gui")));
        assert!(is_dev_build(Path::new("/repo/poc/gpui/target/release/my-gui")));
        assert!(is_dev_build(Path::new("/home/user/.cache/cargo-target/mycli-gui/debug/my-gui")));
        assert!(is_dev_build(Path::new("/home/user/.cache/cargo-target/mycli-gui/release/my-gui")));
        assert!(!is_dev_build(Path::new("/usr/local/bin/my-gui")));
        assert!(!is_dev_build(Path::new("/opt/my-gui/my-gui")));

        // Instalação comum em diretório temporário limpo
        let installed = scratch("dev-installed").join("bin");
        std::fs::create_dir_all(&installed).unwrap();
        assert!(!is_dev_build(&installed.join("my-gui")));

        // CARGO_TARGET_DIR com nome arbitrário (identificado por .cargo-lock / .rustc_info.json)
        let custom_target = scratch("dev-custom-target");
        let profile = custom_target.join("debug");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(custom_target.join(".rustc_info.json"), "{}").unwrap();
        assert!(is_dev_build(&profile.join("my-gui")));

        let custom_lock = scratch("dev-custom-lock").join("release");
        std::fs::create_dir_all(&custom_lock).unwrap();
        std::fs::write(custom_lock.join(".cargo-lock"), "").unwrap();
        assert!(is_dev_build(&custom_lock.join("my-gui")));

        // Checkout git (diretório .git ou arquivo .git de worktree)
        let git_repo = scratch("dev-git");
        std::fs::create_dir_all(git_repo.join(".git")).unwrap();
        let nested = git_repo.join("dist").join("bin");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(is_dev_build(&nested.join("my-gui")));

        let worktree = scratch("dev-worktree");
        std::fs::write(worktree.join(".git"), "gitdir: /tmp/main/.git/worktrees/wt\n").unwrap();
        assert!(is_dev_build(&worktree.join("my-gui")));
    }

    #[test]
    fn is_system_package_protege_instalacao_deb_sem_bloquear_instalacao_manual() {
        assert!(is_system_package(Path::new("/usr/bin/my-gui")));
        assert!(is_system_package(Path::new("/bin/my-gui")));
        assert!(!is_system_package(Path::new("/usr/local/bin/my-gui")));
        assert!(!is_system_package(Path::new("/opt/my-gui/my-gui")));
        assert!(!is_system_package(Path::new("/home/user/.local/bin/my-gui")));
        assert!(is_store_package(Path::new("/snap/my-gui/12/bin/my-gui")));
        assert!(!is_store_package(Path::new("/home/user/snap/my-gui/bin/my-gui")));
        assert!(is_store_package(Path::new("/app/bin/my-gui")));
        assert!(!is_store_package(Path::new("/home/user/app/my-gui")));

        let pkg = Package {
            tag: "v2.0.0-alpha.99".into(),
            version: Version::parse("2.0.0-alpha.99").unwrap(),
            archive: Asset {
                name: "my-gui-v2.0.0-alpha.99-linux-x86_64.tar.xz".into(),
                url: "https://github.com/o/r/releases/download/v2.0.0-alpha.99/a.tar.xz".into(),
            },
            checksum: Asset {
                name: "my-gui-v2.0.0-alpha.99-linux-x86_64.tar.xz.sha256".into(),
                url: "https://github.com/o/r/releases/download/v2.0.0-alpha.99/a.sha256".into(),
            },
            signature: None,
        };
        let err = install(&pkg, Path::new("/usr/bin/my-gui"), &Relaunch { args: vec![], dsn: None }).unwrap_err();
        assert!(matches!(err, Error::Install(_)), "esperado Error::Install, veio: {err:?}");
        assert!(err.to_string().contains("pacote do sistema"), "{err}");
        assert!(err.to_string().contains("sudo apt upgrade"), "{err}");
    }

    #[test]
    fn sandbox_de_loja_so_pede_copia() {
        assert_eq!(sandboxed_package(Path::new("/snap/my-gui/12/bin/my-gui")), Some("Snap Store"));
        assert_eq!(sandboxed_package(Path::new("/app/bin/my-gui")), Some("Flatpak"));
        assert_eq!(sandboxed_package(Path::new("/usr/bin/my-gui")), None);
        assert_eq!(sandboxed_package(Path::new("/home/user/app/bin/my-gui")), None);
    }

    #[test]
    fn programa_do_mcp_sobrevive_a_atualizacao() {
        let none: Option<&Path> = None;
        // Snap: o comando da loja, nunca a pasta com a revisão (que some na atualização)
        assert_eq!(mcp_program(Path::new("/snap/my-gui/12/bin/my-gui"), none, none), ["/snap/bin/my-gui"]);
        assert_eq!(mcp_program(Path::new("/app/bin/my-gui"), none, none), ["flatpak", "run", FLATPAK_ID]);
        // .deb trocado com o app aberto: o `(deleted)` sai e o caminho da instalação fica
        assert_eq!(mcp_program(Path::new("/usr/bin/my-gui (deleted)"), none, none), ["/usr/bin/my-gui"]);
        // caminho com espaço vai inteiro, sem quebrar em partes
        assert_eq!(mcp_program(Path::new("/opt/My Apps/my-gui"), none, none), ["/opt/My Apps/my-gui"]);
    }

    #[test]
    fn appimage_nao_se_autoatualiza_e_manda_para_a_release() {
        let image = Path::new("/home/u/Apps/my-gui.AppImage");
        let dir = Path::new("/tmp/.mount_myguiX");
        let exe = Path::new("/tmp/.mount_myguiX/usr/bin/my-gui");
        assert!(is_appimage(exe, Some(image), Some(dir)));
        assert!(!is_appimage(Path::new("/usr/bin/my-gui"), Some(image), Some(dir)));
        assert!(!is_appimage(exe, None, Some(dir)));
        assert!(!is_appimage(exe, Some(image), None));

        let err = check_install_target(exe, Some(image), Some(dir)).unwrap_err();
        assert!(matches!(err, Error::Install(_)), "esperado Error::Install, veio: {err:?}");
        assert!(err.to_string().contains("AppImage"), "{err}");
        assert!(
            check_install_target(Path::new("/home/u/bin/my-gui"), Some(image), Some(dir)).is_ok(),
            "fora do APPDIR a variável APPIMAGE herdada não bloqueia a instalação manual"
        );
    }

    #[cfg(unix)]
    #[test]
    fn appimage_reconhece_appdir_por_link_simbolico() {
        let base = scratch("appimage-link");
        let real = std::fs::canonicalize(&base).unwrap().join("mount");
        let exe = real.join("usr/bin/my-gui");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        let link = base.join("appdir-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let image = base.join("my-gui.AppImage");
        assert!(is_appimage(&exe, Some(&image), Some(&link)));
        assert!(!is_appimage(Path::new("/usr/bin/my-gui"), Some(&image), Some(&link)));
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn appimage_usa_o_arquivo_e_so_dentro_do_appdir() {
        let image = Path::new("/home/u/Apps/my-gui.AppImage");
        let dir = Path::new("/tmp/.mount_myguiX");
        // dentro da montagem: vale o arquivo do AppImage
        assert_eq!(
            mcp_program(Path::new("/tmp/.mount_myguiX/usr/bin/my-gui"), Some(image), Some(dir)),
            ["/home/u/Apps/my-gui.AppImage"]
        );
        // fora da montagem, a variável herdada de outro app não vale
        assert_eq!(mcp_program(Path::new("/usr/bin/my-gui"), Some(image), Some(dir)), ["/usr/bin/my-gui"]);
        // sem AppImage, o executável comum
        assert_eq!(mcp_program(Path::new("/home/u/bin/my-gui"), None, Some(dir)), ["/home/u/bin/my-gui"]);
    }

    #[test]
    fn is_apt_managed_exige_pacote_do_sistema_e_fonte_do_repositorio() {
        let dir = scratch("apt-managed");
        let source = dir.join("my-gui.sources");
        assert!(!is_apt_managed(Path::new("/usr/bin/my-gui"), &source), "sem a fonte, o .deb veio baixado à mão");
        std::fs::write(&source, "Types: deb\n").unwrap();
        assert!(is_apt_managed(Path::new("/usr/bin/my-gui"), &source));
        assert!(!is_apt_managed(Path::new("/home/user/.local/bin/my-gui"), &source));
        assert!(!is_apt_managed(Path::new("/usr/bin/my-gui"), &dir), "uma pasta não é fonte apt");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rollback_recusa_as_copias_que_o_atualizador_nao_troca() {
        let image = Path::new("/home/u/Apps/my-gui.AppImage");
        let dir = Path::new("/tmp/.mount_myguiX");
        let casos = [
            ("/snap/my-gui/12/bin/my-gui", "loja"),
            ("/app/bin/my-gui", "loja"),
            ("/tmp/.mount_myguiX/usr/bin/my-gui", "AppImage"),
            ("/repo/poc/gpui/target/debug/my-gui", "desenvolvimento"),
            ("/usr/bin/my-gui", "pacote do sistema"),
        ];
        for (exe, esperado) in casos {
            let err = super::check_rollback_target(Path::new(exe), Some(image), Some(dir)).unwrap_err();
            assert!(matches!(err, Error::Install(_)), "{exe}: {err:?}");
            assert!(err.to_string().contains(esperado), "{exe}: {err}");
        }
        assert!(
            super::check_rollback_target(Path::new("/home/u/bin/my-gui"), Some(image), Some(dir)).is_ok(),
            "uma instalação comum pode voltar"
        );
    }

    #[test]
    fn rollback_sem_bak_falha_antes_de_rodar_nada() {
        let dir = scratch("rollback-lib-sem-bak");
        let exe = dir.join("my-gui");
        std::fs::write(&exe, "").unwrap();
        let err = super::rollback(&exe).unwrap_err();
        assert!(err.to_string().contains("nada para voltar"), "{err}");
        assert!(exe.exists());
    }

    #[test]
    fn read_version_recusa_o_que_nao_e_o_app() {
        // sem o executável: erro antes de qualquer troca
        assert!(super::read_version(Path::new("/nao/existe/my-gui")).is_err());
        // um programa sem a marca da CLI nova não é rodado (poderia abrir a janela)
        #[cfg(unix)]
        {
            let falso = super::read_version(Path::new("/bin/false")).unwrap_err();
            assert!(falso.contains("--version"), "{falso}");
            let echo = super::read_version(Path::new("/bin/echo")).unwrap_err();
            assert!(echo.contains("--version"), "{echo}");
        }
    }

    #[test]
    fn read_version_so_roda_o_que_tem_a_marca_da_cli_nova() {
        let dir = scratch("read-version-marca");
        // a marca está no arquivo, mas sem permissão de execução: o sistema recusa antes de rodar nada
        let sem_exec = dir.join("my-gui.bak");
        std::fs::write(&sem_exec, [b"lixo ".as_slice(), super::CLI_MARK, b" lixo".as_slice()].concat()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&sem_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
            let err = super::read_version(&sem_exec).unwrap_err();
            assert!(err.contains("não foi possível rodar"), "{err}");
        }
        // sem a marca, nem chega a rodar
        let sem_marca = dir.join("outro.bak");
        std::fs::write(&sem_marca, b"sem a ajuda nova").unwrap();
        let err = super::read_version(&sem_marca).unwrap_err();
        assert!(err.contains("--version"), "{err}");
    }
}
