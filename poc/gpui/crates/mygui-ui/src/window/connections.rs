//! Gerenciador de conexões (#71): a janela "Nova conexão" / "Editar conexão" (nome, host, porta,
//! usuário, senha, modo TLS com CA/certificado/chave (#23) e "Testar conexão") e a confirmação de apagar. As regras de validação e a
//! gravação atômica do `~/.myclirc` estão em `mygui-db` (`ConnDraft`, `saved::save`).
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Task, WeakEntity, Window, div, px,
};
use mygui_db::{ConnDraft, SavedConnection, SslMode, beekeeper, dbeaver, saved, state_file, vault};

use super::MainWindow;
use super::vault::{forget_secret, read_secret, unavailable, write_secret};
use crate::theme::Palette;
use crate::widgets::{MenuTrigger, button, primary, select_box};
use mygui_db::state_file::Environment;

/// Resultado do "Testar conexão".
enum Probe {
    Idle,
    Running,
    Ok(String),
    /// Aviso neutro (ex.: frase esquecida), sem cor de erro nem de sucesso.
    Aviso(String),
    Failed(String),
}

pub struct ConnectionForm {
    win: WeakEntity<MainWindow>,
    /// A conexão que está sendo editada; `None` = nova.
    editing: Option<SavedConnection>,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    ssl_mode: SslMode,
    ssl_ca: Entity<InputState>,
    ssl_cert: Entity<InputState>,
    ssl_key: Entity<InputState>,
    ssh_host: Entity<InputState>,
    allow_public_key_retrieval: bool,
    server_key_path: Entity<InputState>,
    ask_password: bool,
    /// Somente leitura (#30): fica no `state.json`, não no `~/.myclirc`.
    read_only: bool,
    environment: Environment,
    probe: Probe,
    error: Option<SharedString>,
    _probe: Task<()>,
    /// Gravando (o cofre responde em segundo plano): um segundo "Salvar" espera este.
    saving: bool,
    /// Nome já gravado por este formulário; permite repetir após falha do fallback.
    saved_alias: Option<String>,
    _save: Task<()>,
    /// Leitura da senha guardada no cofre, ao editar.
    _vault: Task<()>,
    /// O que se sabe da senha no cofre. Enquanto a leitura não volta, "Salvar" espera por ela; se
    /// ela falhar, salvar não apaga nem troca a senha guardada sem uma escolha explícita.
    lookup: vault::Lookup,
    /// "Salvar" clicado durante a leitura do cofre: salva quando ela voltar.
    save_queued: bool,
    /// O usuário mexeu em "perguntar ao conectar": a leitura do cofre não troca a escolha dele.
    ask_touched: bool,
}

impl ConnectionForm {
    fn new(
        win: WeakEntity<MainWindow>,
        editing: Option<SavedConnection>,
        read_only: bool,
        environment: Environment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = editing.as_ref().map_or_else(ConnDraft::new, ConnDraft::from_saved);
        let field = |window: &mut Window, cx: &mut Context<Self>, text: &str, hint: &str| {
            let (text, hint) = (text.to_string(), hint.to_string());
            cx.new(|cx| InputState::new(window, cx).default_value(text).placeholder(hint))
        };
        let name = field(window, cx, &draft.name, "ex.: producao");
        let host = field(window, cx, &draft.host, "ex.: 127.0.0.1");
        let port = field(window, cx, &draft.port, "3306");
        let user = field(window, cx, &draft.user, "usuário");
        let hint = if editing.is_some() { "em branco mantém a atual" } else { "senha" };
        let password = cx.new(|cx| InputState::new(window, cx).placeholder(hint).masked(true));
        let ssl_ca = field(window, cx, &draft.ssl_ca, "em branco usa as CAs do sistema");
        let ssl_cert = field(window, cx, &draft.ssl_cert, "opcional (mTLS)");
        let ssl_key = field(window, cx, &draft.ssl_key, "opcional (mTLS)");
        // editar uma conexão sem senha no arquivo: a senha pode estar no cofre (#22); achando,
        // ela passa a ser a senha atual (em branco mantém) e "perguntar ao conectar" desmarca
        let vault = editing.as_ref().filter(|s| s.info.password.is_none()).map(|s| {
            let read = read_secret(&s.alias, s.info.clone(), cx);
            cx.spawn_in(window, async move |this, cx| {
                let found = read.await;
                _ = this.update_in(cx, |f, window, cx| {
                    f.lookup = match found {
                        Ok(Some(password)) => {
                            if let Some(e) = f.editing.as_mut() {
                                e.info.password = Some(password);
                            }
                            if !f.ask_touched {
                                f.ask_password = false;
                            }
                            vault::Lookup::Found
                        }
                        Ok(None) => vault::Lookup::Missing,
                        Err(e) => {
                            f.error = Some(
                                format!(
                                    "Não deu para ler a senha no cofre do sistema ({e}). Salvar mantém a senha \
                                     guardada; para trocá-la, digite a nova."
                                )
                                .into(),
                            );
                            vault::Lookup::Failed
                        }
                    };
                    if std::mem::take(&mut f.save_queued) {
                        f.save(window, cx);
                    }
                    cx.notify();
                });
            })
        });
        let ssh_host = field(window, cx, &draft.ssh_host, "em branco = direto; ex.: bastion-prod do ~/.ssh/config");
        let server_key_path = field(window, cx, &draft.server_key_path, "opcional (.pem, sem buscar pela rede)");
        ConnectionForm {
            win,
            editing,
            name,
            host,
            port,
            user,
            password,
            ssl_mode: draft.ssl_mode,
            ssl_ca,
            ssl_cert,
            ssl_key,
            ssh_host,
            allow_public_key_retrieval: draft.allow_public_key_retrieval,
            server_key_path,
            ask_password: draft.ask_password,
            read_only,
            environment,
            probe: Probe::Idle,
            error: None,
            _probe: Task::ready(()),
            saving: false,
            saved_alias: None,
            _save: Task::ready(()),
            lookup: if vault.is_some() { vault::Lookup::Loading } else { vault::Lookup::NotNeeded },
            save_queued: false,
            ask_touched: false,
            _vault: vault.unwrap_or_else(|| Task::ready(())),
        }
    }

    fn draft(&self, cx: &App) -> ConnDraft {
        let text = |e: &Entity<InputState>| e.read(cx).value().to_string();
        ConnDraft {
            name: text(&self.name),
            host: text(&self.host),
            port: text(&self.port),
            user: text(&self.user),
            password: text(&self.password),
            ask_password: self.ask_password,
            ssl_mode: self.ssl_mode,
            ssl_ca: text(&self.ssl_ca),
            ssl_cert: text(&self.ssl_cert),
            ssl_key: text(&self.ssl_key),
            ssh_host: text(&self.ssh_host),
            allow_public_key_retrieval: self.allow_public_key_retrieval,
            server_key_path: text(&self.server_key_path),
        }
    }

    /// "Testar conexão": conecta em segundo plano e mostra a versão e a latência (ou o erro).
    fn test(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        let info = match self.draft(cx).conn_info(self.editing.as_ref().map(|s| &s.info)) {
            Ok(info) => info,
            Err(e) => {
                self.error = Some(e.into());
                cx.notify();
                return;
            }
        };
        self.probe = Probe::Running;
        let work = cx.background_spawn(async move { mygui_db::test_connection(&info) });
        self._probe = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |this, cx| {
                this.probe = match r {
                    Ok(t) => Probe::Ok(format!("{} · {} ms", t.server, t.latency.as_millis().max(1))),
                    Err(e) => Probe::Failed(e.to_string()),
                };
                cx.notify();
            });
        });
        cx.notify();
    }

    /// "Esquecer a frase da chave SSH guardada": tira a frase do destino digitado no túnel, da sessão e
    /// do cofre do sistema (#29). Não mexe na conexão salva. Mostra o aviso embaixo do botão.
    fn esquecer_frase_ssh(&mut self, cx: &mut Context<Self>) {
        let destino = self.ssh_host.read(cx).value().trim().to_string();
        if destino.is_empty() {
            return;
        }
        mygui_db::tunnel::esquecer_frase(&destino);
        let apagar = super::vault::forget_passphrase(&destino, cx);
        // o aviso de "esquecida" só sai quando o cofre confirma: uma falha do cofre não pode parecer apagada
        self._probe = cx.spawn(async move |this, cx| {
            let r = apagar.await;
            _ = this.update(cx, |this, cx| {
                this.probe = match r {
                    Ok(()) => Probe::Aviso(format!("Frase de {destino} esquecida: a próxima conexão pede de novo.")),
                    Err(e) => {
                        Probe::Failed(format!("a frase saiu desta sessão, mas o cofre do sistema não a apagou ({e})."))
                    }
                };
                cx.notify();
            });
        });
        cx.notify();
    }

    /// "Salvar": valida e ocupa o nome no arquivo antes de guardar a senha no cofre (#22).
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if self.lookup == vault::Lookup::Loading {
            self.save_queued = true;
            return;
        }
        let Some(path) = saved::myclirc_path() else {
            self.error = Some("Não achei a pasta pessoal (HOME) para gravar o ~/.myclirc.".into());
            cx.notify();
            return;
        };
        // os nomes ocupados vêm do arquivo agora, legíveis ou não: um alias que o app não lê também
        // não pode ser tomado em silêncio (e, se o arquivo não se lê, nada é gravado)
        let taken = match saved::read_taken_aliases(&path) {
            Ok(taken) => taken,
            Err(e) => {
                self.error = Some(format!("Não deu para ler {}: {e}", path.display()).into());
                cx.notify();
                return;
            }
        };
        let old = self.saved_alias.as_deref().or_else(|| self.editing.as_ref().map(|s| s.alias.as_str()));
        let draft = self.draft(cx);
        let (name, mut info) = match draft.validate(self.editing.as_ref().map(|s| &s.info), &taken, old) {
            Ok(ok) => ok,
            Err(e) => {
                self.error = Some(e.into());
                cx.notify();
                return;
            }
        };
        let action =
            vault::on_save(&info, self.lookup, !draft.password.is_empty(), draft.ask_password && self.ask_touched);
        if action == vault::OnSave::Keep {
            // a senha do cofre não foi lida: a linha fica `usuário@host` e o cofre como está
            if old.is_some_and(|o| o != name) {
                self.error = Some(
                    "Para renomear sem ler o cofre, digite a senha de novo (ou marque “perguntar ao conectar”).".into(),
                );
                cx.notify();
                return;
            }
            info.password = None;
        }
        let gravacao = match vault::Gravacao::iniciar(&path, old, name, info, action) {
            Ok(gravacao) => gravacao,
            Err(e) => {
                self.error = Some(erro_gravacao(&e).into());
                cx.notify();
                return;
            }
        };
        self.saved_alias = Some(gravacao.nome.clone());
        let write = (action == vault::OnSave::Write).then(|| write_secret(&gravacao.nome, &gravacao.info, cx));
        self.saving = true;
        self._save = cx.spawn_in(window, async move |this, cx| {
            let stored = match write {
                Some(w) => w.await.map(|()| true),
                None => Ok(false),
            };
            _ = this.update_in(cx, |f, window, cx| f.finish_save(gravacao, stored, window, cx));
        });
        cx.notify();
    }

    /// Conclui o arquivo; só depois retira senhas antigas e fecha o formulário.
    fn finish_save(
        &mut self,
        gravacao: vault::Gravacao,
        stored: Result<bool, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saving = false;
        if let Err(e) = gravacao.concluir(stored == Ok(true)) {
            self.error = Some(erro_gravacao(&e).into());
            cx.notify();
            return;
        }
        let vault::Gravacao { nome: name, info, acao: action, .. } = gravacao;
        let old = self.editing.as_ref().map(|s| s.alias.as_str());
        // gravado: renomeada, a senha do nome antigo sai do cofre (e da memória); sem senha a
        // guardar ("perguntar ao conectar" ou senha vazia), a do nome atual também
        let renamed = old.filter(|o| *o != name).map(str::to_string);
        if let Some(old) = &renamed {
            forget_secret(old, cx);
            _ = self.win.update(cx, |w, _| w.forget_password(old));
        }
        if action == vault::OnSave::Forget {
            forget_secret(&name, cx);
        }
        // `Keep`: a senha continua no cofre, sem ter sido lida; a da memória (se houver) segue valendo
        let remember = action != vault::OnSave::Keep;
        // a marca vai para o `state.json`; falhar aqui não desfaz a conexão já gravada
        let marked = state_file::path().ok_or_else(|| "sem HOME".to_string()).and_then(|p| {
            state_file::set_protection(&p, old, &name, self.read_only, self.environment).map_err(|e| e.to_string())
        });
        if let Err(e) = marked {
            self.error = Some(format!("Conexão salva, mas não deu para gravar as proteções: {e}").into());
            _ = self.win.update(cx, |w, cx| {
                if remember {
                    w.remember_password(&name, &info);
                }
                // a conexão foi salva no `~/.myclirc`, só a marca falhou: o alerta dispensado também volta (#274)
                w.conexao_gravada();
                w.saved_changed(cx);
            });
            cx.notify();
            return;
        }
        let is_new = self.editing.is_none();
        let (read_only, environment) = (self.read_only, self.environment);
        _ = self.win.update(cx, |w, cx| {
            if remember {
                w.remember_password(&name, &info);
            }
            // a marca gravada vale na tela também, mesmo com a pendência de recuperação (#274)
            w.protecao_editada(old, &name, read_only, environment);
            w.conexao_gravada();
            w.saved_changed(cx);
            if is_new {
                w.choose_alias(&name, window, cx);
            }
            if let Err(e) = &stored {
                w.show_connection_error(&unavailable(e), cx);
            }
        });
        window.close_dialog(cx);
    }
}

fn erro_gravacao(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::AlreadyExists => e.to_string(),
        _ => format!("Não deu para gravar o ~/.myclirc: {e}"),
    }
}

fn row(label: &'static str, p: &Palette, input: impl IntoElement) -> impl IntoElement {
    div().flex().flex_col().gap(px(3.)).child(div().text_size(px(12.5)).text_color(p.mut_).child(label)).child(input)
}

impl Render for ConnectionForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let status = match &self.probe {
            Probe::Idle => None,
            Probe::Running => Some((p.mut_, "Testando…".to_string())),
            Probe::Ok(text) => Some((p.ok, format!("✓ Conectou: {text}"))),
            Probe::Failed(text) => Some((p.err, format!("✗ {text}"))),
            Probe::Aviso(text) => Some((p.mut_, text.clone())),
        };
        let (form, current) = (cx.entity(), self.ssl_mode);
        let ssl =
            MenuTrigger::new(select_box("conn-ssl-mode", current.label(), &p)).dropdown_menu(move |menu, _, _| {
                SslMode::ALL.into_iter().fold(menu, |menu, mode| {
                    let form = form.clone();
                    menu.item(PopupMenuItem::new(mode.label()).checked(mode == current).on_click(
                        move |_, _: &mut Window, cx: &mut App| {
                            form.update(cx, |f, cx| {
                                f.ssl_mode = mode;
                                cx.notify();
                            })
                        },
                    ))
                })
            });
        let ask = Checkbox::new("conn-ask-password")
            .label("Perguntar a senha ao conectar (não fica guardada)")
            .checked(self.ask_password)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.ask_password = *checked;
                this.ask_touched = true;
                cx.notify();
            }));
        let (form, current) = (cx.entity(), self.environment);
        let environment =
            MenuTrigger::new(select_box("conn-environment", current.label(), &p)).dropdown_menu(move |menu, _, _| {
                Environment::ALL.into_iter().fold(menu, |menu, value| {
                    let form = form.clone();
                    menu.item(PopupMenuItem::new(value.label()).checked(value == current).on_click(
                        move |_, _: &mut Window, cx: &mut App| {
                            form.update(cx, |f, cx| {
                                f.environment = value;
                                cx.notify();
                            });
                        },
                    ))
                })
            });
        let read_only = Checkbox::new("conn-read-only")
            .label("Somente leitura na interface e na sessão do banco")
            .checked(self.read_only)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.read_only = *checked;
                cx.notify();
            }));
        let allow_public_key_retrieval = Checkbox::new("conn-allow-public-key-retrieval")
            .label("Permitir buscar chave pública do servidor (sem TLS)")
            .checked(self.allow_public_key_retrieval)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.allow_public_key_retrieval = *checked;
                cx.notify();
            }));
        // o "Esquecer" da frase só aparece com um destino de túnel digitado
        let tem_destino_ssh = !self.ssh_host.read(cx).value().trim().is_empty();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(row("Nome", &p, Input::new(&self.name).disabled(self.saved_alias.is_some())))
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(div().flex_1().child(row("Host", &p, Input::new(&self.host))))
                    .child(div().w(px(90.)).child(row("Porta", &p, Input::new(&self.port)))),
            )
            .child(row("Usuário", &p, Input::new(&self.user)))
            .child(row("Senha", &p, Input::new(&self.password).mask_toggle()))
            .child(ask)
            .when(!self.ask_password, |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.mut_)
                        .child("A senha vai para o cofre do sistema; sem cofre, fica no ~/.myclirc (com aviso)."),
                )
            })
            .child(row("Túnel SSH (host ou usuário@bastion)", &p, Input::new(&self.ssh_host)))
            .when(tem_destino_ssh, |d| {
                d.child(
                    button("conn-esquecer-frase", &p)
                        .child("Esquecer a frase da chave SSH guardada")
                        .on_click(cx.listener(|this, _, _, cx| this.esquecer_frase_ssh(cx))),
                )
            })
            .child(row("SSL/TLS (--ssl-mode)", &p, ssl))
            .children(self.ssl_mode.risk().map(|risk| {
                let color = if self.ssl_mode.verifies_cert() { p.mut_ } else { p.warn };
                div().text_size(px(12.)).text_color(color).child(risk)
            }))
            .when(self.ssl_mode != SslMode::Disabled, |d| {
                d.child(row("CA (arquivo .pem)", &p, Input::new(&self.ssl_ca)))
                    .child(row("Certificado do cliente", &p, Input::new(&self.ssl_cert)))
                    .child(row("Chave do cliente", &p, Input::new(&self.ssl_key)))
            })
            .when(!self.ssl_mode.requires_tls(), |d| {
                d.child(allow_public_key_retrieval).child(row(
                    "Chave pública do servidor (arquivo .pem)",
                    &p,
                    Input::new(&self.server_key_path),
                ))
            })
            .child(row("Ambiente", &p, environment))
            .child(read_only)
            .children(status.map(|(color, text)| div().text_size(px(13.)).text_color(color).child(text)))
            .children(self.error.clone().map(|e| div().text_size(px(13.)).text_color(p.err).child(e)))
    }
}

impl MainWindow {
    /// Abre "Nova conexão" (`None`) ou "Editar conexão" (o nome de uma conexão salva).
    pub fn open_connection_form(&mut self, editing: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let current = editing.and_then(|a| self.saved().iter().find(|s| s.alias == a).cloned());
        let read_only = current.as_ref().is_some_and(|s| self.is_read_only(&s.alias));
        let environment = current.as_ref().map(|s| self.environment(&s.alias)).unwrap_or_default();
        let title = if current.is_some() { "Editar conexão" } else { "Nova conexão" };
        let win = cx.entity().downgrade();
        let form = cx.new(|cx| ConnectionForm::new(win, current, read_only, environment, window, cx));
        let first = form.read(cx).name.read(cx).focus_handle(cx);
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (test, save, enter) = (form.clone(), form.clone(), form.clone());
            // Enter salva; o formulário fecha o diálogo sozinho quando dá certo (devolver `false`
            // evita que ele feche com erro de validação na tela)
            dialog
                .title(title)
                .w(px(480.))
                .on_ok(move |_, window, cx| {
                    enter.update(cx, |f, cx| f.save(window, cx));
                    false
                })
                .child(form.clone())
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            button("conn-test", &p)
                                .child("Testar conexão")
                                .on_click(move |_, _, cx| test.update(cx, |f, cx| f.test(cx))),
                        )
                        .child(
                            button("conn-cancel", &p)
                                .child("Cancelar")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            primary("conn-save", &p)
                                .child("Salvar")
                                .on_click(move |_, window, cx| save.update(cx, |f, cx| f.save(window, cx))),
                        ),
                )
        });
        window.focus(&first, cx);
    }

    /// Importa as conexões MySQL/MariaDB do DBeaver para o `~/.myclirc`, sem sobrescrever aliases
    /// que já existem, e mostra o resumo.
    pub fn import_dbeaver(&mut self, cx: &mut Context<Self>) {
        self.show_import(import_dbeaver_summary(), cx);
    }

    /// Importa as conexões MySQL/MariaDB do Beekeeper Studio, do mesmo jeito que o DBeaver.
    pub fn import_beekeeper(&mut self, cx: &mut Context<Self>) {
        self.show_import(import_beekeeper_summary(), cx);
    }

    fn show_import(&mut self, summary: Result<String, String>, cx: &mut Context<Self>) {
        if summary.is_ok() {
            self.saved_changed(cx);
        }
        self.show_connection_error(&summary.unwrap_or_else(|e| e), cx);
    }

    /// Pede confirmação e apaga a conexão do `~/.myclirc`.
    pub fn confirm_delete_connection(&mut self, alias: String, window: &mut Window, cx: &mut Context<Self>) {
        let win = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (win, name) = (win.clone(), alias.clone());
            alert
                .title(format!("Apagar a conexão “{alias}”?"))
                .description(
                    "A linha sai do ~/.myclirc e a senha, do cofre. As abas abertas nela continuam funcionando até serem fechadas.",
                )
                .ok_text("Apagar")
                .cancel_text("Voltar")
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let result = saved::myclirc_path()
                        .ok_or_else(|| "sem HOME".to_string())
                        .and_then(|path| saved::delete(&path, &name).map_err(|e| format!("{}: {e}", path.display())));
                    if result.is_ok()
                        && let Some(state) = state_file::path()
                    {
                        // a marca de somente leitura sai junto (best effort: a conexão já foi)
                        _ = state_file::set_protection(&state, None, &name, false, Environment::Unspecified);
                    }
                    _ = win.update(cx, |w, cx| match result {
                        Ok(()) => {
                            forget_secret(&name, cx);
                            w.forget_password(&name);
                            // a conexão sumiu: a marca dela sai da memória, senão o alerta a regravaria (#274)
                            w.protecao_editada(None, &name, false, Environment::Unspecified);
                            w.saved_changed(cx);
                        }
                        Err(e) => w.show_connection_error(&format!("Não deu para apagar “{name}”: {e}"), cx),
                    });
                    true
                })
        });
    }
}

/// Faz a importação e devolve o texto do resumo (ou o erro); `Ok` quando o arquivo foi tratado.
fn import_dbeaver_summary() -> Result<String, String> {
    let home = saved::user_home().ok_or("sem HOME")?;
    let path = saved::myclirc_path().ok_or("sem HOME")?;
    let dirs = dbeaver::find_dirs(&home);
    let Some(dir) = dirs.first() else {
        return Err("Não achei o data-sources.json do DBeaver (snap, instalação comum ou flatpak).".into());
    };
    let found = dbeaver::read_dir(dir)?;
    import_summary("DBeaver", &path, &found)
}

/// Importação do Beekeeper Studio: mesmo resumo e mesma gravação do DBeaver.
fn import_beekeeper_summary() -> Result<String, String> {
    let home = saved::user_home().ok_or("sem HOME")?;
    let path = saved::myclirc_path().ok_or("sem HOME")?;
    let dirs = beekeeper::find_dirs(&home);
    let Some(dir) = dirs.first() else {
        return Err("Não achei o app.db do Beekeeper Studio (instalação comum, flatpak ou snap).".into());
    };
    let found = beekeeper::read_dir(dir)?;
    import_summary("Beekeeper Studio", &path, &found)
}

/// Grava as conexões encontradas em `source` sem sobrescrever aliases e monta o resumo.
pub(super) fn import_summary(
    source: &str,
    path: &std::path::Path,
    found: &[SavedConnection],
) -> Result<String, String> {
    if found.is_empty() {
        return Err(format!("O {source} não tem conexões MySQL/MariaDB para importar."));
    }
    let merged = dbeaver::import_into(path, found).map_err(|e| format!("{}: {e}", path.display()))?;
    let asking = found.iter().filter(|s| merged.added.contains(&s.alias) && s.info.password.is_none()).count();
    let mut text = format!("{} conexão(ões) importada(s) do {source}.", merged.added.len());
    if !merged.kept.is_empty() {
        text.push_str(&format!(" Já existiam e foram mantidas: {}.", merged.kept.join(", ")));
    }
    if asking > 0 {
        text.push_str(&format!(" {asking} sem senha salva no {source}: a senha é pedida ao conectar."));
    }
    Ok(text)
}
