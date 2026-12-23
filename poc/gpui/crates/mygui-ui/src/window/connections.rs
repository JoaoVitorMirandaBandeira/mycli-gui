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

    /// Grava `found` no `~/.myclirc` e leva as senhas ao cofre do sistema (#22), na ordem do "Mover
    /// senhas": primeiro o arquivo recebe os aliases novos com a senha, como antes; depois cada senha vai
    /// ao cofre, uma por vez, parando na primeira falha; só então sai do arquivo a das que o cofre
    /// confirmou. Assim a senha nunca some: ou está no arquivo, ou no cofre. `Err` só para o que impede de
    /// começar (sem HOME, sem conexões, arquivo ilegível, outra operação de senhas em andamento).
    /// `sufixo` vai no fim do resumo (o DataGrip avisa aqui as conexões sem túnel). `Ok(Some(resumo))` quando o
    /// resumo já pode sair (nenhuma senha foi para o cofre); `Ok(None)` quando ele sai depois que o cofre responde.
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
        let merged = dbeaver::import_into(&path, &found).map_err(|e| format!("{}: {e}", path.display()))?;
        self.saved_changed(cx);
        // as senhas saem do arquivo como ele as lê agora (o que `strip_passwords` compara)
        let lidas = saved::load(&path);
        let (pendentes, ficou) = vault::plano_do_cofre(&found, &lidas, &merged.added);
        let sem_senha = found.iter().filter(|s| merged.added.contains(&s.alias) && s.info.password.is_none()).count();
        let imp = Importacao { origem: origem.to_string(), merged, sem_senha, path, sufixo };
        if pendentes.is_empty() {
            let motivo = (!ficou.is_empty()).then(|| MOTIVO_ARQUIVO.to_string());
            let cofre = Cofre { no_arquivo: ficou, motivo, ..Cofre::default() };
            return Ok(Some(imp.resumo(&cofre)));
        }
        self.moving_to_vault = true;
        cx.spawn(async move |this, cx| {
            let (guardadas, ficou, motivos) = levar_ao_cofre(&imp.path, &pendentes, ficou, |s| {
                let gravacao = cx.update(|cx| write_secret(&s.alias, &s.info, cx));
                async move { gravacao.await.map_err(|e| unavailable(&e)) }
            })
            .await;
            // a retirada é só o arquivo: roda aqui, e não dentro de `this.update`, para acontecer mesmo se a
            // janela fechou enquanto o cofre respondia (senão a senha ficaria no arquivo e no cofre)
            let cofre = fechar_arquivo(&imp.path, &guardadas, ficou, motivos);
            _ = this.update(cx, |w, cx| w.finish_import(&imp, &cofre, cx));
        })
        .detach();
        Ok(None)
    }

    /// Mostra o resumo da importação, libera a operação de senhas e lembra, nesta sessão, as senhas que
    /// saíram do arquivo (como a migração faz).
    fn finish_import(&mut self, imp: &Importacao, cofre: &Cofre, cx: &mut Context<Self>) {
        self.moving_to_vault = false;
        for s in &cofre.limpas {
            self.remember_password(&s.alias, &s.info);
        }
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
/// senha e o caminho do `~/.myclirc` (onde a retirada das senhas é feita).
struct Importacao {
    origem: String,
    merged: dbeaver::Merged,
    sem_senha: usize,
    path: std::path::PathBuf,
    sufixo: String,
}

/// Motivo de uma senha ficar no `~/.myclirc` sem falha do cofre: a linha não se lê, ou mudou no meio.
const MOTIVO_ARQUIVO: &str =
    "Não deu para tirar a senha dessas do ~/.myclirc: a linha é ilegível ou mudou durante a importação.";

/// O que aconteceu com as senhas da importação no cofre (#22).
#[derive(Default)]
struct Cofre {
    /// Quantas senhas foram para o cofre e saíram do `~/.myclirc`.
    guardadas: usize,
    /// Conexões que ficaram com a senha no `~/.myclirc`, pelo nome.
    no_arquivo: Vec<String>,
    /// Por que alguma ficou no arquivo (o cofre, ou a regravação do arquivo).
    motivo: Option<String>,
    /// As conexões cuja senha saiu do arquivo (com a senha, que segue valendo nesta sessão).
    limpas: Vec<SavedConnection>,
}

impl Importacao {
    fn resumo(&self, cofre: &Cofre) -> String {
        resumo_importacao(&self.origem, &self.merged, self.sem_senha, cofre) + &self.sufixo
    }
}

/// Leva as senhas da importação ao cofre, uma a uma, e para na primeira falha (#22). Antes de cada uma, relê
/// o arquivo: a linha que mudou desde a importação fica como está, e o cofre não é chamado para ela. Devolve
/// as que o cofre aceitou, os aliases que ficaram com a senha no arquivo e os motivos.
async fn levar_ao_cofre<F, Fut>(
    path: &std::path::Path,
    pendentes: &[SavedConnection],
    mut ficou: Vec<String>,
    mut gravar: F,
) -> (Vec<SavedConnection>, Vec<String>, Vec<String>)
where
    F: FnMut(&SavedConnection) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut pulada = !ficou.is_empty();
    let (mut guardadas, mut motivos) = (Vec::new(), Vec::new());
    for (i, s) in pendentes.iter().enumerate() {
        let ainda = saved::load(path).iter().any(|x| x.alias == s.alias && x.info == s.info);
        if !ainda {
            pulada = true;
            ficou.push(s.alias.clone());
            continue;
        }
        match gravar(s).await {
            Ok(()) => guardadas.push(s.clone()),
            Err(motivo) => {
                motivos.push(motivo);
                ficou.extend(pendentes[i..].iter().map(|s| s.alias.clone()));
                break;
            }
        }
    }
    if pulada {
        motivos.insert(0, MOTIVO_ARQUIVO.to_string());
    }
    (guardadas, ficou, motivos)
}

/// Depois do cofre: tira do arquivo as senhas que o cofre confirmou (`guardadas`) e diz o que ficou. Se a
/// regravação falha, as senhas continuam no arquivo (e no cofre), e o motivo sai no resumo.
fn fechar_arquivo(
    path: &std::path::Path,
    guardadas: &[SavedConnection],
    mut ficou: Vec<String>,
    mut motivos: Vec<String>,
) -> Cofre {
    let mut cofre = Cofre::default();
    if !guardadas.is_empty() {
        let entries: Vec<(&str, &ConnInfo)> = guardadas.iter().map(|s| (s.alias.as_str(), &s.info)).collect();
        match saved::strip_passwords(path, &entries) {
            Ok(retirada) => {
                cofre.guardadas = retirada.feitas.len();
                cofre.limpas = guardadas.iter().filter(|s| retirada.feitas.contains(&s.alias)).cloned().collect();
                ficou.extend(guardadas.iter().filter(|s| !retirada.feitas.contains(&s.alias)).map(|s| s.alias.clone()));
            }
            Err(e) => {
                motivos.push(format!("Não deu para regravar o ~/.myclirc ({e}): as senhas continuam nele."));
                ficou.extend(guardadas.iter().map(|s| s.alias.clone()));
            }
        }
    }
    cofre.no_arquivo = ficou;
    cofre.motivo = (!motivos.is_empty()).then(|| motivos.join(" "));
    cofre
}

/// O resumo da importação: o que entrou, o que já existia, o que pediu senha e o que ficou com a senha
/// no `~/.myclirc` (com o motivo). Sem conexão ficando com senha no arquivo, não fala de senha.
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
        if let Some(motivo) = &cofre.motivo {
            text.push(' ');
            text.push_str(motivo);
        }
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
    fn cofre_que_falhou_lista_quem_ficou_com_a_senha_e_o_motivo() {
        let cofre = Cofre {
            guardadas: 0,
            no_arquivo: vec!["prod".into(), "homolog".into()],
            motivo: Some(unavailable("sem Secret Service")),
            ..Cofre::default()
        };
        let text = resumo_importacao("DataGrip", &merged(&["prod", "homolog"], &[]), 0, &cofre);
        assert!(text.contains("2 conexão(ões) ficaram com a senha no ~/.myclirc: prod, homolog."), "{text}");
        assert!(text.contains("sem Secret Service"), "{text}");
        assert!(!text.contains("guardada(s) no cofre"), "{text}");
    }

    #[test]
    fn fechar_arquivo_tira_so_o_que_o_cofre_confirmou() {
        let pasta = tempfile::tempdir().unwrap();
        let path = pasta.path().join("myclirc");
        std::fs::write(&path, "[alias_dsn]\nok = mysql://u:s3nha-sintetica@h/\n").unwrap();
        let guardadas =
            [SavedConnection { alias: "ok".into(), info: ConnInfo::from_url("mysql://u:s3nha-sintetica@h/").unwrap() }];
        // `depois` é um alias que ficou com a senha por outro motivo (ilegível): entra na lista, sem motivo do cofre
        let cofre = fechar_arquivo(&path, &guardadas, vec!["depois".into()], vec![]);
        assert_eq!(
            (cofre.guardadas, cofre.no_arquivo.as_slice(), cofre.motivo),
            (1, &["depois".to_string()][..], None)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[alias_dsn]\nok = mysql://u@h/\n");
        // a regravação falha: a senha continua no arquivo, e o motivo diz isso
        std::fs::write(&path, "[alias_dsn]\nfalhou = mysql://u:outra@h/\n").unwrap();
        std::fs::create_dir(pasta.path().join("myclirc.tmp")).unwrap();
        let pendente =
            [SavedConnection { alias: "falhou".into(), info: ConnInfo::from_url("mysql://u:outra@h/").unwrap() }];
        let cofre = fechar_arquivo(&path, &pendente, vec![], vec![]);
        assert_eq!((cofre.guardadas, cofre.no_arquivo.as_slice()), (0, &["falhou".to_string()][..]));
        let motivo = cofre.motivo.unwrap_or_default();
        assert!(motivo.contains("continuam nele"), "{motivo}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[alias_dsn]\nfalhou = mysql://u:outra@h/\n");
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

    fn arquivo_com_tres(dir: &tempfile::TempDir) -> std::path::PathBuf {
        let path = dir.path().join("myclirc");
        std::fs::write(&path, "[alias_dsn]\na = mysql://u:1@h/\nb = mysql://u:2@h/\nc = mysql://u:3@h/\n").unwrap();
        path
    }

    #[test]
    fn cofre_aceita_todas_e_o_arquivo_fica_sem_senha() {
        let pasta = tempfile::tempdir().unwrap();
        let path = pasta.path().join("myclirc");
        std::fs::write(&path, "[alias_dsn]\na = mysql://u:1@h/\nb = mysql://u:2@h/\n").unwrap();
        let pendentes = [sc("a", "mysql://u:1@h/"), sc("b", "mysql://u:2@h/")];
        let mut no_cofre: HashMap<String, String> = HashMap::new();
        let (guardadas, ficou, motivos) = bloqueia(levar_ao_cofre(&path, &pendentes, vec![], |s| {
            no_cofre.insert(s.alias.clone(), s.info.password.clone().unwrap_or_default());
            std::future::ready(Ok(()))
        }));
        assert!(ficou.is_empty() && motivos.is_empty(), "{ficou:?} {motivos:?}");
        assert_eq!(no_cofre.get("a").map(String::as_str), Some("1"));
        assert_eq!(no_cofre.get("b").map(String::as_str), Some("2"));
        let cofre = fechar_arquivo(&path, &guardadas, ficou, motivos);
        assert_eq!((cofre.guardadas, cofre.limpas.len()), (2, 2));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[alias_dsn]\na = mysql://u@h/\nb = mysql://u@h/\n");
    }

    #[test]
    fn cofre_que_falha_no_segundo_para_e_o_resto_fica_no_arquivo() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com_tres(&pasta);
        let pendentes = [sc("a", "mysql://u:1@h/"), sc("b", "mysql://u:2@h/"), sc("c", "mysql://u:3@h/")];
        let mut chamadas = Vec::new();
        let (guardadas, ficou, motivos) = bloqueia(levar_ao_cofre(&path, &pendentes, vec![], |s| {
            chamadas.push(s.alias.clone());
            std::future::ready(if s.alias == "b" { Err("cofre trancado".to_string()) } else { Ok(()) })
        }));
        // o cofre não é chamado para `c`: para na primeira falha
        assert_eq!(chamadas, ["a", "b"]);
        assert_eq!(guardadas.iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(
            (ficou.as_slice(), motivos.as_slice()),
            (&["b".to_string(), "c".to_string()][..], &["cofre trancado".to_string()][..])
        );
        let cofre = fechar_arquivo(&path, &guardadas, ficou, motivos);
        assert_eq!((cofre.guardadas, cofre.no_arquivo.as_slice()), (1, &["b".to_string(), "c".to_string()][..]));
        // a senha de `a` saiu; as de `b` e `c` seguem no arquivo, e o aviso diz o motivo
        assert!(cofre.motivo.as_deref().is_some_and(|m| m.contains("cofre trancado")));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[alias_dsn]\na = mysql://u@h/\nb = mysql://u:2@h/\nc = mysql://u:3@h/\n"
        );
    }

    #[test]
    fn linha_editada_durante_o_cofre_fica_como_esta_e_o_cofre_nao_e_chamado_para_ela() {
        let pasta = tempfile::tempdir().unwrap();
        let path = arquivo_com_tres(&pasta);
        let pendentes = [sc("a", "mysql://u:1@h/"), sc("b", "mysql://u:2@h/")];
        let mut chamadas = Vec::new();
        let (guardadas, ficou, motivos) = bloqueia(levar_ao_cofre(&path, &pendentes, vec![], |s| {
            chamadas.push(s.alias.clone());
            if s.alias == "a" {
                // o usuário troca a senha de `b` enquanto o cofre responde a `a`
                std::fs::write(&path, "[alias_dsn]\na = mysql://u:1@h/\nb = mysql://u:nova@h/\nc = mysql://u:3@h/\n")
                    .unwrap();
            }
            std::future::ready(Ok(()))
        }));
        assert_eq!(chamadas, ["a"]);
        assert_eq!(ficou, ["b"]);
        assert_eq!(motivos, [MOTIVO_ARQUIVO]);
        let cofre = fechar_arquivo(&path, &guardadas, ficou, motivos);
        assert_eq!(cofre.guardadas, 1);
        // a senha nova de `b` não foi tocada, e a de `a` saiu
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[alias_dsn]\na = mysql://u@h/\nb = mysql://u:nova@h/\nc = mysql://u:3@h/\n"
        );
    }

    #[test]
    fn motivo_do_arquivo_aparece_so_quando_ha_quem_ficou() {
        let sem = resumo_importacao("DBeaver", &merged(&["a"], &[]), 0, &Cofre::default());
        assert!(!sem.contains("ficaram"), "{sem}");
        let cofre = Cofre { no_arquivo: vec!["a".into()], motivo: Some(MOTIVO_ARQUIVO.into()), ..Cofre::default() };
        let com = resumo_importacao("DBeaver", &merged(&["a"], &[]), 0, &cofre);
        assert!(com.ends_with(MOTIVO_ARQUIVO), "{com}");
    }
}
