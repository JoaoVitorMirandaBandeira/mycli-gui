//! Atualizador na janela (#91): checa ao abrir, a cada 6 h e quando se clica na versão. Rede e
//! instalação rodam em segundo plano; a janela segue responsiva. Offline não incomoda ninguém:
//! só a checagem manual diz que não deu.
use std::time::Duration;

use gpui_kit::{Context, SharedString, Task};
use mygui_update::release::PLATFORM;
use mygui_update::{Checker, Package, Relaunch, Version};

const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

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
    relaunch: Relaunch,
    _timer: Task<()>,
    _work: Task<()>,
}

impl Updater {
    pub fn new(relaunch: Relaunch, cx: &mut Context<Self>) -> Self {
        let mut this = Updater {
            phase: Phase::Idle,
            note: None,
            checking: false,
            current: Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_default(),
            checker: Some(Checker::default()),
            relaunch,
            _timer: Task::ready(()),
            _work: Task::ready(()),
        };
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

    /// Consulta as releases em segundo plano. `manual` mostra o resultado no cabeçalho.
    pub fn check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.checking || matches!(self.phase, Phase::Installing(_)) {
            return;
        }
        let Some(mut checker) = self.checker.take() else { return };
        self.checking = true;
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
        self._work = cx.spawn(async move |this, cx| {
            let (checker, result) = work.await;
            _ = this.update(cx, |u, cx| {
                u.checker = Some(checker);
                u.checking = false;
                match result {
                    Ok(Some(pkg)) => {
                        u.note = None;
                        u.phase = Phase::Available(pkg);
                    }
                    Ok(None) => {
                        if matches!(u.phase, Phase::Available(_)) {
                            u.phase = Phase::Idle;
                        }
                        if manual {
                            u.note = Some(Note { text: "já está na versão mais recente".into(), error: false });
                        }
                    }
                    // Sem rede ou GitHub fora: só a checagem manual avisa.
                    Err(_) if manual => {
                        u.note = Some(Note { text: "não foi possível verificar agora".into(), error: true });
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Baixa e instala a versão oferecida. Chamar só depois de confirmar edições pendentes.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        let Phase::Available(pkg) = &self.phase else { return };
        let (pkg, retry) = (pkg.clone(), pkg.clone());
        let relaunch = self.relaunch.clone();
        self.phase = Phase::Installing("atualizando…");
        self.note = None;
        let work = cx.background_executor().spawn(async move {
            let exe = std::env::current_exe().map_err(mygui_update::Error::from)?;
            mygui_update::install(&pkg, &exe, &relaunch)
        });
        self._work = cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |u, cx| {
                match result {
                    // O processo novo já está de pé: esta janela sai.
                    Ok(()) => cx.quit(),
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
