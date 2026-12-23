//! Gerenciador de conexões (#71): a janela "Nova conexão" / "Editar conexão" (nome, host, porta,
//! usuário, senha, modo TLS com CA/certificado/chave (#23) e "Testar conexão") e a confirmação de apagar. As regras de validação e a
//! gravação atômica do `~/.myclirc` estão em `mygui-db` (`ConnDraft`, `saved::save`).
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::pin::Pin;
use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Task, WeakEntity, Window, div, px,
};
use mygui_db::{ConnDraft, ConnInfo, SavedConnection, SslMode, beekeeper, dbeaver, saved, state_file, vault};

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
        // guardar ou apagar a senha pelo formulário vale sobre a da importação que espera o cofre (#22)
        if action != vault::OnSave::Keep {
            let senha = (action == vault::OnSave::Write).then(|| gravacao.info.clone());
            _ = self.win.update(cx, |w, _| w.marca_senha_tocada(&gravacao.nome, senha));
        }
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
    /// que já existem, e mostra o resumo. As senhas vão para o cofre do sistema (#22).
    pub fn import_dbeaver(&mut self, cx: &mut Context<Self>) {
        let r = self.importar_de("DBeaver", import_dbeaver_found(), String::new(), cx);
        self.mostra_importacao(r, cx);
    }

    /// Importa as conexões MySQL/MariaDB do Beekeeper Studio, do mesmo jeito que o DBeaver.
    pub fn import_beekeeper(&mut self, cx: &mut Context<Self>) {
        let r = self.importar_de("Beekeeper Studio", import_beekeeper_found(), String::new(), cx);
        self.mostra_importacao(r, cx);
    }

    /// Mostra o erro da importação, ou o resumo quando ele já saiu (sem senha para o cofre).
    fn mostra_importacao(&mut self, r: Result<Option<String>, String>, cx: &mut Context<Self>) {
        match r {
            Ok(Some(texto)) => self.show_connection_error(&texto, cx),
            Ok(None) => {}
            Err(e) => self.show_connection_error(&e, cx),
        }
    }

    /// Grava `found` no `~/.myclirc` sem as senhas e leva cada uma ao cofre do sistema (#22). Enquanto o cofre
    /// responde, a conexão nova já abre com a senha (só nesta sessão). Volta ao arquivo só a senha que o cofre
    /// recusou, ou que ficou sem tentativa depois de uma recusa, e só onde a linha segue como a importação
    /// gravou. `Err` só para o que impede de começar (sem HOME, sem conexões, arquivo ilegível, outra operação
    /// de senhas em andamento). `sufixo` vai no fim do resumo (o DataGrip avisa aqui as conexões sem túnel).
    /// `Ok(Some(resumo))` quando o resumo já pode sair (nenhuma senha foi para o cofre); `Ok(None)` quando ele
    /// sai depois que o cofre responde.
    pub(super) fn importar_de(
        &mut self,
        origem: &str,
        found: Result<Vec<SavedConnection>, String>,
        sufixo: String,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, String> {
        let found = found?;
        if self.moving_to_vault {
            return Err("Outra operação de senhas está em andamento: espere ela terminar.".into());
        }
        if found.is_empty() {
            return Err(format!("O {origem} não tem conexões MySQL/MariaDB para importar."));
        }
        let path = saved::myclirc_path().ok_or("sem HOME")?;
        // o arquivo recebe os aliases novos sem a senha, e cada senha vai ao cofre (#22)
        let (merged, pendentes) =
            vault::preparar_importacao(&path, &found).map_err(|e| format!("{}: {e}", path.display()))?;
        let sem_senha = found.iter().filter(|s| merged.added.contains(&s.alias) && s.info.password.is_none()).count();
        // enquanto o cofre responde, a conexão nova já abre com a senha da origem (só nesta sessão)
        for s in &pendentes {
            self.remember_password(&s.alias, &s.info);
        }
        self.saved_changed(cx);
        let senhas = pendentes.iter().filter_map(|s| Some((s.alias.clone(), s.info.password.clone()?))).collect();
        let imp = Importacao { origem: origem.to_string(), merged, sem_senha, path, sufixo, senhas };
        if pendentes.is_empty() {
            return Ok(Some(imp.resumo(&Cofre::default())));
        }
        self.moving_to_vault = true;
        let tocadas = self.senhas_tocadas.clone();
        tocadas.borrow_mut().clear();
        cx.spawn(async move |this, cx| {
            let plano = levar_ao_cofre(&imp.path, &pendentes, &tocadas, |alias, info| -> Escrita {
                match info {
                    Some(info) => {
                        let gravacao = cx.update(|cx| write_secret(alias, info, cx));
                        Box::pin(gravacao)
                    }
                    None => {
                        cx.update(|cx| forget_secret(alias, cx));
                        Box::pin(std::future::ready(Ok(())))
                    }
                }
            })
            .await;
            // a devolução roda aqui, e não dentro de `this.update`: acontece mesmo se a janela fechou enquanto
            // o cofre respondia (senão a senha ficaria sem lugar)
            let cofre = fechar_importacao(&imp.path, &pendentes, plano, &tocadas);
            _ = this.update(cx, |w, cx| w.finish_import(&imp, &cofre, cx));
        })
        .detach();
        Ok(None)
    }

    /// Mostra o resumo da importação e libera a operação de senhas. A senha que o cofre não guardou segue
    /// valendo na sessão até o app fechar; só a das conexões apagadas durante a espera sai (ver
    /// `esquece_senhas_importadas`).
    fn finish_import(&mut self, imp: &Importacao, cofre: &Cofre, cx: &mut Context<Self>) {
        self.moving_to_vault = false;
        esquece_senhas_importadas(&mut self.session_passwords, &imp.senhas, cofre);
        self.saved_changed(cx);
        self.show_connection_error(&imp.resumo(cofre), cx);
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

/// As conexões do DBeaver (lidas, sem gravar). Sem a pasta do DBeaver, o erro diz onde procurou.
fn import_dbeaver_found() -> Result<Vec<SavedConnection>, String> {
    let home = saved::user_home().ok_or("sem HOME")?;
    let dirs = dbeaver::find_dirs(&home);
    let Some(dir) = dirs.first() else {
        return Err("Não achei o data-sources.json do DBeaver (snap, instalação comum ou flatpak).".into());
    };
    dbeaver::read_dir(dir)
}

/// As conexões do Beekeeper Studio (lidas, sem gravar).
fn import_beekeeper_found() -> Result<Vec<SavedConnection>, String> {
    let home = saved::user_home().ok_or("sem HOME")?;
    let dirs = beekeeper::find_dirs(&home);
    let Some(dir) = dirs.first() else {
        return Err("Não achei o app.db do Beekeeper Studio (instalação comum, flatpak ou snap).".into());
    };
    beekeeper::read_dir(dir)
}

/// O que a importação gravou: a origem (DBeaver, DataGrip…), o que entrou, quantas conexões não traziam
/// senha e o caminho do `~/.myclirc` (onde a senha volta, se o cofre recusar).
struct Importacao {
    origem: String,
    merged: dbeaver::Merged,
    sem_senha: usize,
    path: std::path::PathBuf,
    sufixo: String,
    /// As senhas que a importação levou ao cofre, por alias. `esquece_senhas_importadas` as compara com as da
    /// sessão, para tirar só a importada e não a que o usuário digitou no lugar.
    senhas: HashMap<String, String>,
}

/// As senhas que o usuário guardou (`Some`) ou apagou (`None`) enquanto uma importação espera o cofre, por
/// alias. A importação não grava por cima delas nem as devolve ao arquivo (#22). Fica compartilhado com a
/// tarefa da importação, que roda mesmo se a janela fechar.
pub(super) type SenhasTocadas = Rc<RefCell<HashMap<String, Option<ConnInfo>>>>;

/// Uma escrita no cofre (ou a remoção, sem senha), já em andamento.
type Escrita = Pin<Box<dyn Future<Output = Result<(), String>>>>;

/// O que a importação fez com cada senha que levou ao cofre.
#[derive(Default)]
struct Plano {
    /// Aceitas pelo cofre: a senha saiu da importação e está só no cofre.
    guardadas: Vec<SavedConnection>,
    /// Recusadas, ou sem tentativa depois de uma recusa: a senha volta ao arquivo, se a linha ainda é a gravada.
    devolver: Vec<SavedConnection>,
    /// A linha mudou ou sumiu antes da tentativa: a senha não tem para onde ir, e fica só na sessão.
    sem_linha: Vec<String>,
    /// Os erros do cofre que pararam a importação.
    motivos: Vec<String>,
}

/// O que aconteceu com as senhas da importação, depois do cofre e da devolução ao arquivo (#22).
#[derive(Default)]
struct Cofre {
    /// Quantas senhas o cofre aceitou.
    guardadas: usize,
    /// Conexões cuja senha voltou ao `~/.myclirc` (o cofre recusou, ou a tentativa não foi feita).
    no_arquivo: Vec<String>,
    /// Conexões cuja senha não foi guardada em lugar nenhum e segue só na sessão: vale até o app fechar.
    nao_guardadas: Vec<String>,
    /// Conexões que o usuário apagou, renomeou ou salvou sem senha durante a espera do cofre (marca `None`):
    /// a senha importada sai da sessão, e o resumo diz que será pedida ao conectar. Não entram em `nao_guardadas`.
    apagadas: Vec<String>,
    /// Conexões guardadas no cofre que ainda têm senha em outra linha do `~/.myclirc` (linha repetida).
    sobras: Vec<String>,
    /// Por que alguma coisa ficou de fora (o cofre, a regravação do arquivo, a linha que mudou).
    motivos: Vec<String>,
}

impl Importacao {
    fn resumo(&self, cofre: &Cofre) -> String {
        resumo_importacao(&self.origem, &self.merged, self.sem_senha, cofre) + &self.sufixo
    }
}

/// Leva as senhas da importação ao cofre, uma a uma, e para na primeira recusa: as seguintes não são
/// tentadas e voltam ao arquivo. Antes de cada uma, confere a linha (ela pode ter mudado enquanto o cofre
/// respondia) e se o usuário já mexeu na senha dela (então ela não entra). Se ele mexe enquanto o cofre
/// responde, a escrita dele é refeita por último, para ser a que vale.
async fn levar_ao_cofre<F>(path: &Path, pendentes: &[SavedConnection], tocadas: &SenhasTocadas, mut gravar: F) -> Plano
where
    F: FnMut(&str, Option<&ConnInfo>) -> Escrita,
{
    let mut plano = Plano::default();
    let mut recusou = false;
    for s in pendentes {
        if tocadas.borrow().contains_key(&s.alias) {
            continue;
        }
        let gravada = vault::without_secret(&s.info);
        if !saved::load(path).iter().any(|x| x.alias == s.alias && x.info == gravada) {
            plano.sem_linha.push(s.alias.clone());
            continue;
        }
        if recusou {
            plano.devolver.push(s.clone());
            continue;
        }
        match gravar(&s.alias, Some(&s.info)).await {
            Ok(()) => {
                // o usuário pode ter mexido de novo enquanto o cofre respondia: a última marca é a que fica no cofre
                let mut feita = tocadas.borrow().get(&s.alias).cloned();
                if feita.is_none() {
                    plano.guardadas.push(s.clone());
                }
                while let Some(valor) = feita.take() {
                    if let Err(e) = gravar(&s.alias, valor.as_ref()).await {
                        plano.motivos.push(format!(
                            "Não deu para regravar a senha que você guardou em {} ({e}): confira-a no cofre.",
                            s.alias
                        ));
                        break;
                    }
                    let agora = tocadas.borrow().get(&s.alias).cloned();
                    if agora == Some(valor) {
                        break;
                    }
                    feita = agora;
                }
            }
            Err(e) => {
                // a recusa para a importação; o motivo sai sempre, mesmo se o usuário já mexeu nesta conexão
                recusou = true;
                plano.motivos.push(format!("Cofre de senhas do sistema indisponível ({e})."));
                if !tocadas.borrow().contains_key(&s.alias) {
                    plano.devolver.push(s.clone());
                }
            }
        }
    }
    plano
}

/// Depois do cofre: devolve ao arquivo a senha das recusadas, numa única escrita atômica, e monta o que
/// ficou. Não há `await` entre conferir as marcas do usuário e escrever: a senha que ele guardou não é
/// trocada pela da importação. Roda fora da janela (ver `importar_de`).
///
/// Quem o usuário apagou, renomeou ou deixou sem senha (marca `None`) não volta ao arquivo e não vai ao
/// cofre: entra em `apagadas`, para o resumo dizer que a senha será pedida ao conectar.
fn fechar_importacao(path: &Path, pendentes: &[SavedConnection], plano: Plano, tocadas: &SenhasTocadas) -> Cofre {
    let tocadas = tocadas.borrow();
    let apagada = |alias: &str| tocadas.get(alias) == Some(&None);
    let guardadas: Vec<&SavedConnection> = plano.guardadas.iter().filter(|s| !apagada(&s.alias)).collect();
    let mut cofre = Cofre { guardadas: guardadas.len(), motivos: plano.motivos, ..Cofre::default() };
    // o usuário pode ter mexido na conexão enquanto o cofre respondia a outra: a marca dele vale, não a linha mudada
    let sem_linha: Vec<String> = plano.sem_linha.into_iter().filter(|alias| !tocadas.contains_key(alias)).collect();
    if !sem_linha.is_empty() {
        cofre.motivos.push("A linha do ~/.myclirc mudou ou sumiu durante a importação.".into());
    }
    cofre.nao_guardadas = sem_linha;
    cofre.apagadas = pendentes.iter().filter(|s| apagada(&s.alias)).map(|s| s.alias.clone()).collect();
    let devolver: Vec<&SavedConnection> = plano.devolver.iter().filter(|s| !tocadas.contains_key(&s.alias)).collect();
    let semsenha: Vec<ConnInfo> = devolver.iter().map(|s| vault::without_secret(&s.info)).collect();
    let pares: Vec<(&str, &ConnInfo, &ConnInfo)> =
        devolver.iter().zip(&semsenha).map(|(s, sem)| (s.alias.as_str(), sem, &s.info)).collect();
    match devolver_com_nova_tentativa(|| saved::devolve_senhas(path, &pares)) {
        Ok(feitas) => {
            for s in &devolver {
                if feitas.contains(&s.alias) {
                    cofre.no_arquivo.push(s.alias.clone());
                } else {
                    cofre.nao_guardadas.push(s.alias.clone());
                }
            }
        }
        Err(e) => {
            cofre.motivos.push(format!("Não deu para regravar o ~/.myclirc ({e})."));
            cofre.nao_guardadas.extend(devolver.iter().map(|s| s.alias.clone()));
        }
    }
    // outra linha do mesmo alias ainda traz senha (linha repetida ou editada): o resumo avisa, e o arquivo fica
    // como está. Quem voltou ao arquivo fica de fora, e quem o usuário guardou também.
    if let Ok(texto) = std::fs::read_to_string(path) {
        cofre.sobras = pendentes
            .iter()
            .filter(|s| !cofre.no_arquivo.contains(&s.alias) && !matches!(tocadas.get(&s.alias), Some(Some(_))))
            .filter(|s| saved::sobra_senha(&texto, &s.alias))
            .map(|s| s.alias.clone())
            .collect();
    }
    cofre
}

/// Devolve ao arquivo e, se a escrita falhar, tenta mais uma vez (só uma: sem laço e sem espera). A escrita é
/// atômica: com `Err` o arquivo fica como estava, e a segunda tentativa relê as linhas.
fn devolver_com_nova_tentativa(
    mut devolver: impl FnMut() -> std::io::Result<Vec<String>>,
) -> std::io::Result<Vec<String>> {
    devolver().or_else(|_| devolver())
}

/// Tira da sessão a senha importada das conexões que o usuário apagou, renomeou ou salvou sem senha durante a
/// espera (`apagadas`): o resumo diz que ela será pedida ao conectar. Só sai se a senha da sessão ainda é a
/// importada, então a que o usuário digitou no lugar fica. As outras (`nao_guardadas`) seguem na sessão.
fn esquece_senhas_importadas(
    sessao: &mut HashMap<String, (String, String)>,
    senhas: &HashMap<String, String>,
    cofre: &Cofre,
) {
    for alias in &cofre.apagadas {
        if let Some(importada) = senhas.get(alias)
            && sessao.get(alias).is_some_and(|(_, senha)| senha == importada)
        {
            sessao.remove(alias);
        }
    }
}

/// O resumo da importação: o que entrou, o que já existia, o que pediu senha e o que aconteceu com as senhas
/// (guardadas no cofre, de volta ao `~/.myclirc`, só na sessão, apagadas durante a espera, sobras de linha
/// repetida), com o motivo.
/// Sem senha levada ao cofre, não fala de senha.
fn resumo_importacao(origem: &str, merged: &dbeaver::Merged, sem_senha: usize, cofre: &Cofre) -> String {
    let mut text = format!("{} conexão(ões) importada(s) do {origem}.", merged.added.len());
    if !merged.kept.is_empty() {
        text.push_str(&format!(" Já existiam e foram mantidas: {}.", merged.kept.join(", ")));
    }
    if sem_senha > 0 {
        text.push_str(&format!(" {sem_senha} sem senha salva no {origem}: a senha é pedida ao conectar."));
    }
    if cofre.guardadas > 0 {
        text.push_str(&format!(" {} senha(s) guardada(s) no cofre do sistema.", cofre.guardadas));
    }
    if !cofre.no_arquivo.is_empty() {
        text.push_str(&format!(
            " {} conexão(ões) ficaram com a senha no ~/.myclirc: {}.",
            cofre.no_arquivo.len(),
            cofre.no_arquivo.join(", ")
        ));
    }
    if !cofre.nao_guardadas.is_empty() {
        // só a sessão a guarda: vale até fechar o app. Para guardá-la, é preciso digitar a senha no formulário:
        // ele não lê a da sessão, e salvar sem digitar apaga a cópia da sessão ("Forget")
        text.push_str(&format!(
            " A senha de {} conexão(ões) vale só até fechar o my-gui; para guardá-la, abra Editar, digite a senha e salve: {}.",
            cofre.nao_guardadas.len(),
            cofre.nao_guardadas.join(", ")
        ));
    }
    if !cofre.apagadas.is_empty() {
        text.push_str(&format!(
            " A senha de {} conexão(ões) será pedida ao conectar (apagada, renomeada ou salva sem senha durante a importação): {}.",
            cofre.apagadas.len(),
            cofre.apagadas.join(", ")
        ));
    }
    if !cofre.sobras.is_empty() {
        text.push_str(&format!(
            " Ainda há senha no ~/.myclirc de {} (linha repetida ou editada com senha); ficou como estava.",
            cofre.sobras.join(", ")
        ));
    }
    for motivo in &cofre.motivos {
        text.push(' ');
        text.push_str(motivo);
    }
    text
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn merged(added: &[&str], kept: &[&str]) -> dbeaver::Merged {
        dbeaver::Merged {
            added: added.iter().map(|s| s.to_string()).collect(),
            kept: kept.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn cofre_que_aceitou_nao_fala_de_senha_no_arquivo() {
        let cofre = Cofre { guardadas: 2, ..Cofre::default() };
        let text = resumo_importacao("DBeaver", &merged(&["a", "b"], &["local"]), 1, &cofre);
        assert_eq!(
            text,
            "2 conexão(ões) importada(s) do DBeaver. Já existiam e foram mantidas: local. 1 sem senha salva no DBeaver: \
             a senha é pedida ao conectar. 2 senha(s) guardada(s) no cofre do sistema."
        );
        assert!(!text.contains("ficaram com a senha"));
    }

    #[test]
    fn cofre_que_recusou_lista_quem_voltou_ao_arquivo_e_o_motivo() {
        let cofre = Cofre {
            guardadas: 0,
            no_arquivo: vec!["prod".into(), "homolog".into()],
            motivos: vec![format!("Cofre de senhas do sistema indisponível ({}).", "sem Secret Service")],
            ..Cofre::default()
        };
        let text = resumo_importacao("DataGrip", &merged(&["prod", "homolog"], &[]), 0, &cofre);
        assert!(text.contains("2 conexão(ões) ficaram com a senha no ~/.myclirc: prod, homolog."), "{text}");
        assert!(text.contains("sem Secret Service"), "{text}");
        assert!(!text.contains("guardada(s) no cofre"), "{text}");
    }

    #[test]
    fn senha_que_so_a_sessao_guarda_diz_como_guardar() {
        let cofre = Cofre {
            nao_guardadas: vec!["prod".into()],
            motivos: vec!["A linha do ~/.myclirc mudou ou sumiu durante a importação.".into()],
            ..Cofre::default()
        };
        let text = resumo_importacao("DBeaver", &merged(&["prod"], &[]), 0, &cofre);
        assert!(
            text.contains(
                "A senha de 1 conexão(ões) vale só até fechar o my-gui; para guardá-la, abra Editar, digite a senha e salve: prod."
            ),
            "{text}"
        );
        assert!(!text.contains("será pedida"), "{text}");
        assert!(text.ends_with("mudou ou sumiu durante a importação."), "{text}");
        let sem = resumo_importacao("DBeaver", &merged(&["a"], &[]), 0, &Cofre::default());
        assert!(
            !sem.contains("vale só até fechar") && !sem.contains("será pedida") && !sem.contains("ficaram"),
            "{sem}"
        );
    }

    #[test]
    fn senha_apagada_durante_a_importacao_diz_que_sera_pedida_ao_conectar() {
        let cofre = Cofre { apagadas: vec!["prod".into()], ..Cofre::default() };
        let text = resumo_importacao("DBeaver", &merged(&["prod"], &[]), 0, &cofre);
        assert!(
            text.contains(
                "A senha de 1 conexão(ões) será pedida ao conectar (apagada, renomeada ou salva sem senha durante a importação): prod."
            ),
            "{text}"
        );
        assert!(!text.contains("vale só até fechar"), "{text}");
    }

    #[test]
    fn resumo_separa_as_duas_listas() {
        let cofre = Cofre { nao_guardadas: vec!["a".into()], apagadas: vec!["b".into()], ..Cofre::default() };
        let text = resumo_importacao("DBeaver", &merged(&["a", "b"], &[]), 0, &cofre);
        assert!(
            text.contains("vale só até fechar o my-gui; para guardá-la, abra Editar, digite a senha e salve: a."),
            "{text}"
        );
        assert!(
            text.contains("será pedida ao conectar (apagada, renomeada ou salva sem senha durante a importação): b."),
            "{text}"
        );
    }

    #[test]
    fn sobra_de_linha_repetida_aparece_no_resumo() {
        let cofre = Cofre { guardadas: 1, sobras: vec!["a".into()], ..Cofre::default() };
        let text = resumo_importacao("DBeaver", &merged(&["a"], &[]), 0, &cofre);
        assert!(text.contains("Ainda há senha no ~/.myclirc de a"), "{text}");
    }

    /// Uma escrita já pronta: o cofre de teste responde na hora, sem tocar no cofre do sistema.
    fn pronta(r: Result<(), String>) -> Escrita {
        Box::pin(std::future::ready(r))
    }

    fn tocadas_vazias() -> SenhasTocadas {
        Rc::new(RefCell::new(HashMap::new()))
    }

    /// A linha que a importação grava para `url`, sem a senha (a forma exata que `edit_text` escreve).
    fn linha_sem_senha(alias: &str, url: &str) -> String {
        let sem = vault::without_secret(&ConnInfo::from_url(url).unwrap());
        format!("{alias} = {}\n", sem.to_url())
    }

    /// A linha como fica depois da devolução: a mesma conexão, com a senha de `url`.
    fn linha_com_senha(alias: &str, url: &str) -> String {
        format!("{alias} = {}\n", ConnInfo::from_url(url).unwrap().to_url())
    }

    /// Um `~/.myclirc` só com as linhas dadas, depois do cabeçalho da seção.
    fn arquivo_com(pasta: &tempfile::TempDir, linhas: &str) -> std::path::PathBuf {
        let path = pasta.path().join("myclirc");
        std::fs::write(&path, format!("[alias_dsn]\n{linhas}")).unwrap();
        path
    }

    fn sc(alias: &str, url: &str) -> SavedConnection {
        SavedConnection { alias: alias.into(), info: ConnInfo::from_url(url).unwrap() }
    }

    /// Espera uma future que já está pronta (as dos testes, sem executor): nunca fica pendente.
    fn bloqueia<T>(fut: impl Future<Output = T>) -> T {
        let mut fut = std::pin::pin!(fut);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    #[test]
    fn cofre_aceita_todas_e_o_arquivo_nunca_tem_senha() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, "");
        // as senhas saem de `found` como na importação: o cofre recebe a senha, e o arquivo, só a linha
        let found = [sc("a", "mysql://u:s3nha-a@h/"), sc("b", "mysql://u:s3nha-b@h/")];
        let (_merged, pendentes) = vault::preparar_importacao(&path, &found).unwrap();
        let mut no_cofre: HashMap<String, String> = HashMap::new();
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |alias, info| {
            // durante a espera do cofre, nenhuma senha está no arquivo
            let texto = std::fs::read_to_string(&path).unwrap();
            assert!(!texto.contains("s3nha-a") && !texto.contains("s3nha-b"), "{texto}");
            no_cofre.insert(alias.to_string(), info.and_then(|i| i.password.clone()).unwrap_or_default());
            pronta(Ok(()))
        }));
        assert_eq!(no_cofre.get("a").map(String::as_str), Some("s3nha-a"));
        assert_eq!(no_cofre.get("b").map(String::as_str), Some("s3nha-b"));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
        assert_eq!((cofre.guardadas, cofre.no_arquivo.len(), cofre.nao_guardadas.len()), (2, 0, 0));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!(
                "[alias_dsn]\n{}{}",
                linha_sem_senha("a", "mysql://u:s3nha-a@h/"),
                linha_sem_senha("b", "mysql://u:s3nha-b@h/")
            )
        );
    }

    #[test]
    fn recusa_no_segundo_de_tres_devolve_o_resto_ao_arquivo() {
        let pasta = tempfile::tempdir().unwrap();
        let linhas = [
            linha_sem_senha("a", "mysql://u:1@h/"),
            linha_sem_senha("b", "mysql://u:2@h/"),
            linha_sem_senha("c", "mysql://u:3@h/"),
        ];
        let path = arquivo_com(&pasta, &linhas.concat());
        let pendentes = [sc("a", "mysql://u:1@h/"), sc("b", "mysql://u:2@h/"), sc("c", "mysql://u:3@h/")];
        let mut chamadas = Vec::new();
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |alias, _| {
            chamadas.push(alias.to_string());
            pronta(if alias == "b" { Err("cofre trancado".to_string()) } else { Ok(()) })
        }));
        // o cofre não é chamado para `c`: para na primeira recusa
        assert_eq!(chamadas, ["a", "b"]);
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
        assert_eq!((cofre.guardadas, cofre.no_arquivo.as_slice()), (1, &["b".to_string(), "c".to_string()][..]));
        assert!(cofre.motivos.iter().any(|m| m.contains("cofre trancado")), "{:?}", cofre.motivos);
        // a senha de `a` ficou no cofre; as de `b` e `c` voltaram ao arquivo (na forma que o app grava)
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!(
                "[alias_dsn]\n{}{}{}",
                linha_sem_senha("a", "mysql://u:1@h/"),
                linha_com_senha("b", "mysql://u:2@h/"),
                linha_com_senha("c", "mysql://u:3@h/")
            )
        );
    }

    #[test]
    fn linha_mudada_durante_a_recusa_nao_e_sobrescrita() {
        // o usuário troca a linha, ou apaga o alias, enquanto o cofre recusa a senha
        for editada in ["a = mysql://u@outro/\n", ""] {
            let pasta = tempfile::tempdir().unwrap();
            let path = arquivo_com(&pasta, &linha_sem_senha("a", "mysql://u:1@h/"));
            let pendentes = [sc("a", "mysql://u:1@h/")];
            let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |_, _| {
                std::fs::write(&path, format!("[alias_dsn]\n{editada}")).unwrap();
                pronta(Err("cofre trancado".to_string()))
            }));
            let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
            assert_eq!(cofre.nao_guardadas, ["a"], "{editada:?}");
            assert!(cofre.no_arquivo.is_empty());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("[alias_dsn]\n{editada}"));
        }
    }

    #[test]
    fn linha_que_o_arquivo_nao_le_vira_nao_guardada_sem_chamar_o_cofre() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, "outra = mysql://u@h/\n");
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let mut chamadas = 0;
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |_, _| {
            chamadas += 1;
            pronta(Ok(()))
        }));
        assert_eq!(chamadas, 0);
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
        assert_eq!(cofre.nao_guardadas, ["a"]);
    }

    #[test]
    fn falha_de_escrita_na_devolucao_vira_nao_guardada() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, &linha_sem_senha("a", "mysql://u:1@h/"));
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let plano =
            bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |_, _| pronta(Err("recusado".to_string()))));
        std::fs::create_dir(pasta.path().join("myclirc.tmp")).unwrap();
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
        assert_eq!(cofre.nao_guardadas, ["a"]);
        assert!(cofre.motivos.iter().any(|m| m.contains("Não deu para regravar")), "{:?}", cofre.motivos);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("[alias_dsn]\n{}", linha_sem_senha("a", "mysql://u:1@h/"))
        );
    }

    #[test]
    fn linha_repetida_com_senha_aparece_como_sobra() {
        let pasta = tempfile::tempdir().unwrap();
        // a última linha do alias (a que vale) é a gravada; a primeira ainda traz senha
        let path = arquivo_com(&pasta, "a = mysql://u:outra@h/\na = mysql://u@h/\n");
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |_, _| pronta(Ok(()))));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
        assert_eq!((cofre.guardadas, cofre.sobras.as_slice()), (1, &["a".to_string()][..]));
        // o arquivo fica como estava; o resumo é que avisa
        assert!(std::fs::read_to_string(&path).unwrap().contains("a = mysql://u:outra@h/"));
    }

    #[test]
    fn renomear_ou_apagar_durante_a_espera_do_cofre_manda_remover_a_senha() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, &linha_sem_senha("a", "mysql://u:1@h/"));
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        let mut escritas: Vec<Option<String>> = Vec::new();
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |alias, info| {
            escritas.push(info.and_then(|i| i.password.clone()));
            // o usuário renomeia (ou apaga) a conexão enquanto o cofre aceita a senha da importação
            if escritas.len() == 1 {
                tocadas.borrow_mut().insert(alias.to_string(), None);
            }
            pronta(Ok(()))
        }));
        // a remoção vem depois da gravação da importação: é ela que fica no cofre, então a senha não foi guardada
        assert_eq!(escritas, [Some("1".to_string()), None]);
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        assert_eq!((cofre.guardadas, cofre.no_arquivo.len()), (0, 0));
        assert_eq!(cofre.apagadas, ["a"]);
        assert!(cofre.nao_guardadas.is_empty());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("[alias_dsn]\n{}", linha_sem_senha("a", "mysql://u:1@h/"))
        );
    }

    #[test]
    fn regravacao_do_usuario_que_falha_aparece_no_resumo() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, &linha_sem_senha("a", "mysql://u:1@h/"));
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        let mut chamadas = 0;
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |alias, _| {
            chamadas += 1;
            if chamadas == 1 {
                tocadas.borrow_mut().insert(alias.to_string(), Some(ConnInfo::from_url("mysql://u:dele@h/").unwrap()));
                pronta(Ok(()))
            } else {
                pronta(Err("cofre trancado".to_string()))
            }
        }));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        assert!(
            cofre.motivos.iter().any(|m| m.contains("regravar a senha que você guardou em a")),
            "{:?}",
            cofre.motivos
        );
        assert_eq!((cofre.guardadas, cofre.no_arquivo.len()), (0, 0));
    }

    #[test]
    fn senha_guardada_pelo_usuario_antes_da_importacao_chegar_nao_e_trocada() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, "a = mysql://u@h/\nb = mysql://u@h/\n");
        let pendentes = [sc("a", "mysql://u:1@h/"), sc("b", "mysql://u:2@h/")];
        let tocadas = tocadas_vazias();
        tocadas.borrow_mut().insert("a".into(), Some(ConnInfo::from_url("mysql://u:dele@h/").unwrap()));
        let mut chamadas = Vec::new();
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |alias, _| {
            chamadas.push(alias.to_string());
            pronta(Ok(()))
        }));
        // o cofre nem é chamado para `a`
        assert_eq!(chamadas, ["b"]);
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        // `a` não entra nem como guardada nem como não guardada: a senha dela é a que o usuário guardou
        assert_eq!((cofre.guardadas, cofre.nao_guardadas.len(), cofre.no_arquivo.len()), (1, 0, 0));
        assert!(cofre.sobras.is_empty(), "{:?}", cofre.sobras);
    }

    #[test]
    fn usuario_que_guarda_enquanto_o_cofre_aceita_fica_com_a_senha_dele() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, "a = mysql://u@h/\n");
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        let mut escritas: Vec<(String, Option<String>)> = Vec::new();
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |alias, info| {
            escritas.push((alias.to_string(), info.and_then(|i| i.password.clone())));
            // o usuário guarda a senha dele enquanto o cofre responde à da importação
            if escritas.len() == 1 {
                tocadas.borrow_mut().insert("a".into(), Some(ConnInfo::from_url("mysql://u:dele@h/").unwrap()));
            }
            pronta(Ok(()))
        }));
        // a da importação foi pedida, e a do usuário é refeita por último: é a que fica no cofre
        assert_eq!(escritas, [("a".to_string(), Some("1".to_string())), ("a".to_string(), Some("dele".to_string()))]);
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        assert_eq!((cofre.guardadas, cofre.nao_guardadas.len(), cofre.no_arquivo.len()), (0, 0, 0));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[alias_dsn]\na = mysql://u@h/\n");
    }

    #[test]
    fn usuario_que_guarda_enquanto_o_cofre_recusa_nao_recebe_a_senha_de_volta() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, "a = mysql://u@h/\n");
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |alias, _| {
            tocadas.borrow_mut().insert(alias.to_string(), Some(ConnInfo::from_url("mysql://u:dele@h/").unwrap()));
            pronta(Err("cofre trancado".to_string()))
        }));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        // a senha da importação não volta ao arquivo por cima da que o usuário guardou
        assert_eq!((cofre.no_arquivo.len(), cofre.nao_guardadas.len()), (0, 0));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[alias_dsn]\na = mysql://u@h/\n");
    }

    #[test]
    fn linha_editada_durante_o_cofre_fica_como_esta_e_o_cofre_nao_e_chamado_para_ela() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, "a = mysql://u@h/\nb = mysql://u@h/\nc = mysql://u@h/\n");
        let pendentes = [sc("a", "mysql://u:1@h/"), sc("b", "mysql://u:2@h/")];
        let mut chamadas = Vec::new();
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |alias, _| {
            chamadas.push(alias.to_string());
            if alias == "a" {
                // o usuário troca a senha de `b` enquanto o cofre responde a `a`
                std::fs::write(&path, "[alias_dsn]\na = mysql://u@h/\nb = mysql://u:nova@h/\nc = mysql://u@h/\n")
                    .unwrap();
            }
            pronta(Ok(()))
        }));
        assert_eq!(chamadas, ["a"]);
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
        assert_eq!(cofre.guardadas, 1);
        // a senha nova de `b` não foi tocada, e a de `a` foi para o cofre
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[alias_dsn]\na = mysql://u@h/\nb = mysql://u:nova@h/\nc = mysql://u@h/\n"
        );
    }

    #[test]
    fn senha_apagada_antes_da_importacao_chegar_vai_a_apagadas() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, &linha_sem_senha("a", "mysql://u:1@h/"));
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        // o usuário abriu "Editar" e salvou sem senha (ou renomeou) antes de o cofre responder
        tocadas.borrow_mut().insert("a".into(), None);
        let mut chamadas = 0;
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |_, _| {
            chamadas += 1;
            pronta(Ok(()))
        }));
        assert_eq!(chamadas, 0);
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        // a senha da importação não volta ao arquivo, e o resumo diz que ela será pedida ao conectar
        assert_eq!((cofre.guardadas, cofre.no_arquivo.len()), (0, 0));
        assert_eq!(cofre.apagadas, ["a"]);
        assert!(cofre.nao_guardadas.is_empty());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("[alias_dsn]\n{}", linha_sem_senha("a", "mysql://u:1@h/"))
        );
    }

    #[test]
    fn usuario_que_apaga_enquanto_o_cofre_recusa_vai_a_apagadas_sem_voltar_ao_arquivo() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, "a = mysql://u@h/\n");
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |alias, _| {
            tocadas.borrow_mut().insert(alias.to_string(), None);
            pronta(Err("cofre trancado".to_string()))
        }));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        assert_eq!((cofre.guardadas, cofre.no_arquivo.len()), (0, 0));
        assert_eq!(cofre.apagadas, ["a"]);
        assert!(cofre.nao_guardadas.is_empty());
        assert!(cofre.motivos.iter().any(|m| m.contains("cofre trancado")), "{:?}", cofre.motivos);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[alias_dsn]\na = mysql://u@h/\n");
    }

    #[test]
    fn recusa_com_linha_repetida_com_senha_vai_a_nao_guardadas_e_sobras() {
        let pasta = tempfile::tempdir().unwrap();
        let texto = "[alias_dsn]\na = mysql://u:outra@h/\na = mysql://u@h/\n";
        let path = pasta.path().join("myclirc");
        std::fs::write(&path, texto).unwrap();
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |_, _| {
            pronta(Err("cofre trancado".to_string()))
        }));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
        // a devolução não mexe em alias com mais de uma linha: a senha fica como estava, e o resumo avisa
        assert_eq!((cofre.guardadas, cofre.no_arquivo.len()), (0, 0));
        assert_eq!(cofre.nao_guardadas, ["a"]);
        assert_eq!(cofre.sobras, ["a"]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), texto);
    }

    /// A sessão como `finish_import` a vê: uma senha, de `alias`, com a identidade `u@h`.
    fn sessao_com(alias: &str, senha: &str) -> HashMap<String, (String, String)> {
        HashMap::from([(alias.to_string(), ("u@h".to_string(), senha.to_string()))])
    }

    #[test]
    fn cofre_recusa_e_escrita_falha_deixa_a_senha_na_sessao() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, &linha_sem_senha("a", "mysql://u:1@h/"));
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let plano =
            bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas_vazias(), |_, _| pronta(Err("recusado".to_string()))));
        // a devolução falha nas duas tentativas
        std::fs::create_dir(pasta.path().join("myclirc.tmp")).unwrap();
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas_vazias());
        assert_eq!(cofre.nao_guardadas, ["a"]);
        assert!(cofre.apagadas.is_empty());
        let mut sessao = sessao_com("a", "1");
        esquece_senhas_importadas(&mut sessao, &HashMap::from([("a".to_string(), "1".to_string())]), &cofre);
        assert_eq!(sessao.get("a").map(|(_, s)| s.as_str()), Some("1"));
    }

    #[test]
    fn marca_none_tira_a_senha_importada_da_sessao() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, &linha_sem_senha("a", "mysql://u:1@h/"));
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        tocadas.borrow_mut().insert("a".into(), None);
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |_, _| pronta(Ok(()))));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        assert_eq!(cofre.apagadas, ["a"]);
        assert!(cofre.nao_guardadas.is_empty());
        let mut sessao = sessao_com("a", "1");
        esquece_senhas_importadas(&mut sessao, &HashMap::from([("a".to_string(), "1".to_string())]), &cofre);
        assert!(!sessao.contains_key("a"));
    }

    #[test]
    fn senha_digitada_no_lugar_da_importada_fica_na_sessao() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com(&pasta, &linha_sem_senha("a", "mysql://u:1@h/"));
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        // o usuário salvou sem senha e depois digitou outra no pedido de senha, sem "Guardar"
        tocadas.borrow_mut().insert("a".into(), None);
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |_, _| pronta(Ok(()))));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        let mut sessao = sessao_com("a", "dele");
        esquece_senhas_importadas(&mut sessao, &HashMap::from([("a".to_string(), "1".to_string())]), &cofre);
        assert_eq!(sessao.get("a").map(|(_, s)| s.as_str()), Some("dele"));
    }

    #[test]
    fn senha_guardada_pelo_usuario_nao_entra_em_nenhuma_lista() {
        let pasta = tempfile::tempdir().unwrap();
        // a linha mudou enquanto o usuário guardava a senha dele: a importação não a mexe nem a devolve
        let path = arquivo_com(&pasta, "a = mysql://u@outro/\n");
        let pendentes = [sc("a", "mysql://u:1@h/")];
        let tocadas = tocadas_vazias();
        tocadas.borrow_mut().insert("a".into(), Some(ConnInfo::from_url("mysql://u:dele@h/").unwrap()));
        let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |_, _| pronta(Ok(()))));
        let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
        assert!(cofre.nao_guardadas.is_empty() && cofre.apagadas.is_empty());
        assert!(cofre.no_arquivo.is_empty() && cofre.motivos.is_empty());
    }

    #[test]
    fn linha_mudada_e_marcada_durante_a_espera_nao_entra_em_nenhuma_lista() {
        // `a` já tem a linha mudada quando a importação chega a ela; o usuário mexe nela enquanto o cofre responde a `b`
        for marca in [None, Some(ConnInfo::from_url("mysql://u:dele@h/").unwrap())] {
            let pasta = tempfile::tempdir().unwrap();
            let path =
                arquivo_com(&pasta, &format!("a = mysql://u@outro/\n{}", linha_sem_senha("b", "mysql://u:2@h/")));
            let pendentes = [sc("a", "mysql://u:1@h/"), sc("b", "mysql://u:2@h/")];
            let tocadas = tocadas_vazias();
            let plano = bloqueia(levar_ao_cofre(&path, &pendentes, &tocadas, |alias, _| {
                if alias == "b" {
                    tocadas.borrow_mut().insert("a".into(), marca.clone());
                }
                pronta(Ok(()))
            }));
            let cofre = fechar_importacao(&path, &pendentes, plano, &tocadas);
            let apagada = marca.is_none();
            let esperadas: Vec<String> = if apagada { vec!["a".into()] } else { vec![] };
            assert_eq!(cofre.guardadas, 1, "apagada: {apagada}");
            assert!(cofre.nao_guardadas.is_empty(), "apagada: {apagada}");
            assert_eq!(cofre.apagadas, esperadas, "apagada: {apagada}");
            assert!(cofre.motivos.is_empty(), "apagada: {apagada}: {:?}", cofre.motivos);
        }
    }

    #[test]
    fn devolucao_tenta_de_novo_uma_vez_e_so_uma() {
        let mut chamadas = 0;
        let feitas = devolver_com_nova_tentativa(|| {
            chamadas += 1;
            if chamadas == 1 { Err(std::io::Error::other("falhou uma vez")) } else { Ok(vec!["a".to_string()]) }
        });
        assert_eq!((chamadas, feitas.unwrap()), (2, vec!["a".to_string()]));
        let mut chamadas = 0;
        let feitas = devolver_com_nova_tentativa(|| {
            chamadas += 1;
            Err(std::io::Error::other("falhou sempre"))
        });
        assert!(feitas.is_err());
        assert_eq!(chamadas, 2);
    }

    #[test]
    fn motivo_aparece_no_fim_do_resumo_so_quando_ha_motivo() {
        let sem = resumo_importacao("DBeaver", &merged(&["a"], &[]), 0, &Cofre::default());
        assert!(!sem.contains("ficaram") && !sem.contains("regravar"), "{sem}");
        let cofre = Cofre {
            no_arquivo: vec!["a".into()],
            motivos: vec!["Não deu para regravar o ~/.myclirc (x).".into()],
            ..Cofre::default()
        };
        let com = resumo_importacao("DBeaver", &merged(&["a"], &[]), 0, &cofre);
        assert!(com.ends_with("Não deu para regravar o ~/.myclirc (x)."), "{com}");
    }
}
