//! Atualizador na janela (#91): checa ao abrir, a cada 6 h e quando se clica na versão. Rede e
//! instalação rodam em segundo plano; a janela segue responsiva. Offline não incomoda ninguém:
//! só a checagem manual diz que não deu.
use std::time::Duration;

use gpui_kit::{App, Context, SharedString, Task};
use mygui_update::release::PLATFORM;
use mygui_update::{Checker, Package, Relaunch, Version};

const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

/// Veio da Snap Store ou do Flatpak: a loja atualiza, então o app não consulta releases nem oferece instalar.
fn store_updates() -> bool {
    std::env::current_exe().is_ok_and(|path| mygui_update::is_store_package(&path))
}

/// Instalado pelo repositório apt do projeto (#229): atualizar é `apt upgrade`, não baixar a
/// release. Lido uma vez por execução, porque o cabeçalho consulta a cada renderização.
pub(super) fn apt_managed() -> bool {
    static APT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *APT.get_or_init(|| {
        std::env::current_exe()
            .is_ok_and(|path| mygui_update::is_apt_managed(&path, std::path::Path::new(mygui_update::APT_SOURCE)))
    })
}

/// Pacote do sistema, instalador (.dmg/.msi) ou executável rodando dentro de um AppImage: nesses
/// casos o botão leva à página da release em vez de baixar e substituir o executável.
pub(super) fn uses_installer(pkg: &Package) -> bool {
    let exe = std::env::current_exe().ok();
    let appimage = std::env::var_os("APPIMAGE").map(std::path::PathBuf::from);
    let appdir = std::env::var_os("APPDIR").map(std::path::PathBuf::from);
    uses_installer_for(pkg, exe.as_deref(), appimage.as_deref(), appdir.as_deref())
}

fn uses_installer_for(
    pkg: &Package,
    exe: Option<&std::path::Path>,
    appimage: Option<&std::path::Path>,
    appdir: Option<&std::path::Path>,
) -> bool {
    pkg.uses_installer()
        || exe.is_some_and(|path| {
            mygui_update::is_system_package(path) || mygui_update::is_appimage(path, appimage, appdir)
        })
}

pub enum Phase {
    Idle,
    /// Pacote mais novo pronto para instalar.
    Available(Package),
    /// Em andamento; o texto diz em que pé está.
    Installing(&'static str),
}

/// Recado curto ao lado da versão: "verificando…", "já está na versão mais recente", erro.
pub struct Note {
    pub text: SharedString,
    pub error: bool,
}

pub struct Updater {
    pub phase: Phase,
    pub note: Option<Note>,
    /// Há uma checagem em voo.
    pub checking: bool,
    current: Version,
    /// Devolvido ao fim de cada checagem (guarda o ETag e as releases).
    checker: Option<Checker>,
    /// Geração da checagem: incrementada ao iniciar checagem ou instalação para impedir que uma
    /// checagem anterior em voo sobrescreva o estado ou erro da instalação.
    check_gen: u64,
    relaunch: Relaunch,
    _timer: Task<()>,
    _check: Task<()>,
    _install: Task<()>,
}

impl Updater {
    pub fn new(relaunch: Relaunch, cx: &mut Context<Self>) -> Self {
        let mut this = Updater {
            phase: Phase::Idle,
            note: None,
            checking: false,
            current: Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_default(),
            checker: Some(Checker::default()),
            check_gen: 0,
            relaunch,
            _timer: Task::ready(()),
            _check: Task::ready(()),
            _install: Task::ready(()),
        };
        if store_updates() {
            return this;
        }
        this._timer = cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |u, cx| u.check(false, cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(CHECK_EVERY).await;
            }
        });
        this
    }

    #[cfg(test)]
    pub(crate) fn idle() -> Self {
        Updater {
            phase: Phase::Idle,
            note: None,
            checking: false,
            current: Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_default(),
            checker: Some(Checker::default()),
            check_gen: 0,
            relaunch: Relaunch { args: Vec::new(), dsn: None },
            _timer: Task::ready(()),
            _check: Task::ready(()),
            _install: Task::ready(()),
        }
    }

    /// Consulta as releases em segundo plano. `manual` mostra o resultado no cabeçalho.
    pub fn check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.checking || matches!(self.phase, Phase::Installing(_)) {
            return;
        }
        if store_updates() {
            if manual {
                self.note = Some(Note {
                    text: "a loja (Snap Store ou Flatpak) atualiza este app sozinha".into(),
                    error: false,
                });
                cx.notify();
            }
            return;
        }
        let Some(mut checker) = self.checker.take() else { return };
        self.checking = true;
        self.check_gen = self.check_gen.wrapping_add(1);
        let check_gen = self.check_gen;
        if manual {
            self.note = Some(Note { text: "verificando…".into(), error: false });
        }
        let current = self.current.clone();
        let work = cx.background_executor().spawn(async move {
            let result = match PLATFORM {
                Some(platform) => checker.check(&current, platform),
                None => Ok(None),
            };
            (checker, result)
        });
        self._check = cx.spawn(async move |this, cx| {
            let (checker, result) = work.await;
            _ = this.update(cx, |u, cx| {
                u.finish_check(check_gen, checker, manual, result);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn finish_check(
        &mut self,
        check_gen: u64,
        checker: Checker,
        manual: bool,
        result: Result<Option<Package>, mygui_update::Error>,
    ) {
        self.checker = Some(checker);
        self.checking = false;
        if self.check_gen != check_gen || matches!(self.phase, Phase::Installing(_)) {
            return;
        }
        match result {
            Ok(Some(pkg)) => {
                self.note = None;
                self.phase = Phase::Available(pkg);
            }
            Ok(None) => {
                if matches!(self.phase, Phase::Available(_)) {
                    self.phase = Phase::Idle;
                }
                if manual {
                    self.note = Some(Note { text: "já está na versão mais recente".into(), error: false });
                }
            }
            // Sem rede ou GitHub fora: só a checagem manual avisa.
            Err(_) if manual => {
                self.note = Some(Note { text: "não foi possível verificar agora".into(), error: true });
            }
            Err(_) => {}
        }
    }

    fn begin_install(&mut self) -> Option<(Package, Package, Relaunch)> {
        let Phase::Available(pkg) = &self.phase else { return None };
        let (pkg, retry) = (pkg.clone(), pkg.clone());
        let relaunch = self.relaunch.clone();
        self.check_gen = self.check_gen.wrapping_add(1);
        self.phase = Phase::Installing("atualizando…");
        self.note = None;
        Some((pkg, retry, relaunch))
    }

    /// Baixa e instala a versão oferecida. Chamar só depois de confirmar edições pendentes. `antes_de_sair`
    /// roda logo antes do `cx.quit()` de sucesso: a saída não passa pelo fechamento da janela.
    pub fn install(&mut self, cx: &mut Context<Self>, antes_de_sair: impl FnOnce(&mut App) + 'static) {
        let Some((pkg, retry, relaunch)) = self.begin_install() else { return };
        let work = cx.background_executor().spawn(async move {
            let exe = std::env::current_exe().map_err(mygui_update::Error::from)?;
            mygui_update::install(&pkg, &exe, &relaunch)
        });
        self._install = cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |u, cx| {
                match result {
                    // O processo novo já está de pé: esta janela sai.
                    Ok(()) => {
                        let app: &mut App = cx;
                        antes_de_sair(app);
                        cx.quit();
                    }
                    Err(e) => {
                        u.phase = Phase::Available(retry);
                        u.note = Some(Note { text: format!("falha ao atualizar: {e}").into(), error: true });
                    }
                }
                cx.notify();
            });
        });
        cx.notify();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use mygui_update::release::Asset;
    use mygui_update::{Checker, Error, Package, Relaunch, Version};

    use super::{Note, Phase, Updater, uses_installer_for};

    pub(crate) fn sample_pkg() -> Package {
        Package {
            tag: "v2.0.0-alpha.6".into(),
            version: Version::parse("2.0.0-alpha.6").unwrap(),
            archive: Asset {
                name: "my-gui-v2.0.0-alpha.6-linux-x86_64.tar.xz".into(),
                url: "https://github.com/o/r/releases/download/v2.0.0-alpha.6/a.tar.xz".into(),
            },
            checksum: Asset {
                name: "my-gui-v2.0.0-alpha.6-linux-x86_64.tar.xz.sha256".into(),
                url: "https://github.com/o/r/releases/download/v2.0.0-alpha.6/a.sha256".into(),
            },
            signature: None,
        }
    }

    fn test_updater(phase: Phase) -> Updater {
        Updater {
            phase,
            note: None,
            checking: false,
            current: Version::parse("2.0.0-alpha.5").unwrap(),
            checker: Some(Checker::default()),
            check_gen: 0,
            relaunch: Relaunch { args: vec![], dsn: None },
            _timer: gpui_kit::Task::ready(()),
            _check: gpui_kit::Task::ready(()),
            _install: gpui_kit::Task::ready(()),
        }
    }

    #[test]
    fn appimage_usa_pagina_da_release_em_vez_de_instalar() {
        let pkg = sample_pkg();
        let image = std::path::Path::new("/home/u/Apps/my-gui.AppImage");
        let dir = std::path::Path::new("/tmp/.mount_myguiX");
        let inside = std::path::Path::new("/tmp/.mount_myguiX/usr/bin/my-gui");
        assert!(
            uses_installer_for(&pkg, Some(inside), Some(image), Some(dir)),
            "AppImage deve mostrar Baixar e abrir a página da release"
        );
        assert!(
            !uses_installer_for(&pkg, Some(std::path::Path::new("/home/u/bin/my-gui")), Some(image), Some(dir)),
            "fora do APPDIR a variável herdada não muda o fluxo"
        );
        assert!(uses_installer_for(&pkg, Some(std::path::Path::new("/usr/bin/my-gui")), None, None));
    }

    #[test]
    fn install_nao_e_ignorado_durante_checagem_e_checagem_antiga_nao_sobrescreve_instalacao() {
        let pkg = sample_pkg();
        let mut updater = test_updater(Phase::Available(pkg.clone()));
        // Simula uma checagem em voo enquanto há atualização disponível
        let checker = updater.checker.take().unwrap();
        updater.checking = true;
        updater.check_gen = 1;

        // Confirmar atualização deve iniciar imediatamente (sem no-op silencioso)
        let started = updater.begin_install();
        assert!(started.is_some(), "install não deve ser ignorado quando checking == true");
        assert!(matches!(updater.phase, Phase::Installing(_)));

        // Checagem anterior termina enquanto instala: devolve checker/checking mas não derruba Installing
        updater.finish_check(1, checker, true, Ok(None));
        assert!(!updater.checking);
        assert!(updater.checker.is_some());
        assert!(matches!(updater.phase, Phase::Installing(_)));
        assert!(updater.note.is_none());

        // Mesmo se a instalação falhar antes da checagem antiga retornar, o erro da instalação é preservado
        let checker2 = updater.checker.take().unwrap();
        updater.checking = true;
        updater.phase = Phase::Available(pkg);
        updater.note = Some(Note { text: "falha ao atualizar: erro".into(), error: true });
        updater.finish_check(1, checker2, true, Err(Error::Network("offline".into())));
        assert!(!updater.checking);
        assert!(updater.checker.is_some());
        assert_eq!(updater.note.as_ref().map(|n| n.text.as_ref()), Some("falha ao atualizar: erro"));
    }
}
