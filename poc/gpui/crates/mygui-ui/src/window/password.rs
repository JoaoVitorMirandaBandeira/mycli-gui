//! Senha sob demanda (#71): conexão salva sem senha (`usuário@host`) ou recusada pelo servidor
//! (`1045`) abre este pedido. Antes de perguntar, a senha é procurada no cofre do sistema (#22); se o
//! cofre não responde, o pedido diz por quê. A senha digitada vale só nesta janela, em memória: não vai
//! para o `~/.myclirc`, para o log nem para o estado da sessão. Com "Guardar no cofre do sistema" (#22),
//! ela vai ao cofre só depois que a conexão abre com ela. No 1045 a senha em memória é descartada e o
//! pedido volta.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, px,
};
use mygui_db::{ConnInfo, vault};

use super::MainWindow;
use super::vault::{read_secret, write_secret};
use crate::connection::{Connection, Status};
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// Quem é a conexão (para a senha em memória só valer para o mesmo usuário e servidor).
pub(super) fn identity(info: &ConnInfo) -> String {
    format!("{}@{}:{}", info.user, info.host, info.port)
}

/// O motivo quando o cofre não respondeu: o pedido diz que o cofre não respondeu e por quê (#22). Não
/// leva senha: o texto é só o erro do cofre.
pub(super) fn motivo_do_cofre(e: &str) -> String {
    format!("O cofre do sistema não respondeu ({e}). Digite a senha.")
}

/// A senha pendente de `quem` (usuário@host:porta) é a de `info`: a conexão abriu com ela (#22).
fn pendencia_vale(quem: &str, senha: &str, info: &ConnInfo) -> bool {
    quem == identity(info) && info.password.as_deref() == Some(senha)
}

/// O que fazer com a senha pendente de guardar depois que a conexão mudou de estado (#22): ela abriu
/// com a senha (guarda no cofre), foi recusada (descarta: a senha não serve) ou ainda não se sabe.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Pendencia {
    Guardar,
    Descartar,
    Esperar,
}

pub(super) fn pendencia_apos(conectou: bool, recusou: bool, quem: &str, senha: &str, info: &ConnInfo) -> Pendencia {
    if conectou && pendencia_vale(quem, senha, info) {
        Pendencia::Guardar
    } else if recusou {
        Pendencia::Descartar
    } else {
        Pendencia::Esperar
    }
}

struct PasswordPrompt {
    who: SharedString,
    /// Por que está pedindo de novo (acesso negado ou cofre sem resposta), quando for o caso.
    reason: Option<SharedString>,
    input: Entity<InputState>,
    /// "Guardar no cofre do sistema" aparece (#22): só para conexão salva cujo arquivo não traz senha.
    oferta: bool,
    /// Marcada: a senha vai ao cofre quando a conexão abrir com ela. Desmarcada por padrão.
    guardar: bool,
}

impl PasswordPrompt {
    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }
}

impl Render for PasswordPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let guardar = self.oferta.then(|| {
            Checkbox::new("pw-guardar")
                .label("Guardar no cofre do sistema (só se a conexão abrir com ela)")
                .checked(self.guardar)
                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                    this.guardar = *checked;
                    cx.notify();
                }))
        });
        let aviso = if self.oferta {
            "Fica só na memória desta janela, a menos que você a guarde no cofre."
        } else {
            "Fica só na memória desta janela."
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .children(self.reason.clone().map(|r| div().text_size(px(13.)).text_color(p.err).child(r)))
            .child(div().text_size(px(13.)).text_color(p.mut_).child(format!("Senha de {}. {aviso}", self.who)))
            .child(Input::new(&self.input).mask_toggle())
            .children(guardar)
    }
}

impl MainWindow {
    /// A senha digitada para esta conexão, se ainda vale (mesmo usuário e servidor).
    pub(super) fn with_session_password(&self, alias: Option<&str>, info: ConnInfo) -> ConnInfo {
        match self.session_passwords.get(alias.unwrap_or_default()) {
            Some((who, password)) if *who == identity(&info) => ConnInfo { password: Some(password.clone()), ..info },
            _ => info,
        }
    }

    /// Pede a senha da conexão ativa, se ela precisa (ao abrir, ao trocar de aba ou de conexão).
    pub(super) fn prompt_if_needed(&mut self, cx: &mut Context<Self>) {
        let conn = self.active_connection(cx);
        if conn.read(cx).status.needs_password() {
            self.ask_password(conn, false, cx);
        } else if conn.read(cx).status.needs_troca_senha() {
            self.ask_troca_senha(conn, false, cx);
        } else {
            self.prompt_passphrase_if_needed(cx);
        }
    }

    /// A conexão mudou de estado: `1045` descarta a senha em memória e pede de novo. A frase da chave
    /// SSH (#29) segue o mesmo caminho, sem tocar na senha do banco.
    pub(super) fn on_connection_changed(&mut self, conn: &Entity<Connection>, cx: &mut Context<Self>) {
        self.frase_em_uso(conn, cx);
        self.senha_em_uso(conn, cx);
        let c = conn.read(cx);
        if c.status.needs_passphrase() {
            // só a conexão da aba ativa pergunta, como a senha
            if self.active_connection(cx).entity_id() == conn.entity_id() {
                self.ask_passphrase(conn.clone(), false, cx);
            }
            return;
        }
        if c.status.needs_troca_senha() {
            // a senha expirada (#288) também só pergunta na aba ativa
            if self.active_connection(cx).entity_id() == conn.entity_id() {
                self.ask_troca_senha(conn.clone(), false, cx);
            }
            return;
        }
        if !c.status.needs_password() {
            return;
        }
        if matches!(c.status, Status::Denied(_)) {
            self.session_passwords.remove(c.alias.as_deref().unwrap_or_default());
        }
        // só a conexão da aba ativa pergunta: abas restauradas de outras conexões esperam a vez
        if self.active_connection(cx).entity_id() == conn.entity_id() {
            self.ask_password(conn.clone(), false, cx);
        }
    }

    /// A senha digitada com "Guardar" (#22) vai ao cofre quando a conexão abre com ela; recusada, sai a
    /// pendência. Outras conexões, ou a mesma antes de abrir, não mexem nela.
    pub(super) fn senha_em_uso(&mut self, conn: &Entity<Connection>, cx: &mut Context<Self>) {
        self.senha_em_uso_com(conn, cx, |w, alias, info, cx| w.gravar_senha(alias, info, cx));
    }

    /// `senha_em_uso` com o gravador como parâmetro: a janela passa `gravar_senha`; os testes passam um que
    /// só anota a gravação, sem tocar no cofre do sistema.
    pub(super) fn senha_em_uso_com(
        &mut self,
        conn: &Entity<Connection>,
        cx: &mut Context<Self>,
        gravar: impl FnOnce(&mut Self, &str, &ConnInfo, &mut Context<Self>),
    ) {
        let c = conn.read(cx);
        let Some(alias) = c.alias.clone() else { return };
        let Some((quem, senha)) = self.senhas_a_guardar.get(&alias).cloned() else { return };
        let conectou = matches!(c.status, Status::Connected { .. });
        let recusou = matches!(c.status, Status::Denied(_));
        let acao = pendencia_apos(conectou, recusou, &quem, &senha, &c.info);
        let info = (*c.info).clone();
        match acao {
            Pendencia::Guardar => {
                self.senhas_a_guardar.remove(&alias);
                // só grava se a conexão salva ainda é a dona dessa senha: outro usuário ou servidor apagaria
                // a senha do cofre que pertence à conexão salva
                let pode = vault::pode_guardar(self.saved().iter().find(|s| s.alias == alias), &info);
                if pode {
                    gravar(self, &alias, &info, cx);
                }
            }
            Pendencia::Descartar => {
                self.senhas_a_guardar.remove(&alias);
            }
            Pendencia::Esperar => {}
        }
    }

    /// Grava no cofre a senha que a conexão acabou de abrir (#22). Sem cofre, avisa: a senha continua
    /// valendo só nesta sessão.
    fn gravar_senha(&mut self, alias: &str, info: &ConnInfo, cx: &mut Context<Self>) {
        self.marca_senha_tocada(alias, Some(info.clone()));
        let gravacao = write_secret(alias, info, cx);
        cx.spawn(async move |this, cx| {
            if let Err(e) = gravacao.await {
                _ = this.update(cx, |w, cx| {
                    w.show_connection_error(
                        &format!("Cofre de senhas do sistema indisponível ({e}). A senha vale só nesta sessão."),
                        cx,
                    )
                });
            }
        })
        .detach();
    }

    /// Abre o pedido de senha. `force` refaz o pedido que uma vez foi cancelado.
    pub(crate) fn ask_password(&mut self, conn: Entity<Connection>, force: bool, cx: &mut Context<Self>) {
        let c = conn.read(cx);
        let key = c.alias.clone().unwrap_or_default();
        if force {
            self.prompting.remove(&key);
        }
        if !self.prompting.insert(key.clone()) {
            return;
        }
        let who: SharedString = identity(&c.info).into();
        let reason = match &c.status {
            Status::Denied(e) => Some(SharedString::from(format!("Acesso negado: {e}"))),
            _ => None,
        };
        // (#22) a oferta de guardar vale só para conexão salva cujo arquivo não traz senha: com senha no
        // arquivo, a gravação não mudaria o que se conecta
        let salva = c.alias.as_ref().and_then(|a| self.saved().iter().find(|s| &s.alias == a));
        let oferta = vault::pode_guardar(salva, &c.info);
        // conexão salva sem senha no arquivo: a senha pode estar no cofre (#22). Só na primeira
        // vez: senha recusada (1045) ou pedido refeito pelo usuário vão direto ao pedido
        let cofre_lido = (!force && matches!(c.status, Status::NeedsPassword))
            .then(|| c.alias.as_deref().map(|a| read_secret(a, (*c.info).clone(), cx)))
            .flatten();
        // fora desta atualização: abrir diálogo é atualizar a janela, e ela já está em uso aqui
        let handle = self.handle;
        cx.spawn(async move |this, cx| {
            let mut reason = reason;
            if let Some(read) = cofre_lido {
                match read.await {
                    Ok(Some(password)) => {
                        _ = this.update(cx, |w, cx| w.set_session_password(&key, password, false, cx));
                        return;
                    }
                    Ok(None) => {}
                    // o cofre não respondeu: o pedido diz por quê, para não parecer que não há senha guardada
                    Err(e) => reason = Some(motivo_do_cofre(&e).into()),
                }
            }
            cx.update(|cx| {
                _ = handle.update(cx, |_, window, cx| {
                    _ = this.update(cx, |w, cx| w.open_password_prompt(key, who, reason, oferta, window, cx));
                });
            });
        })
        .detach();
    }

    fn open_password_prompt(
        &mut self,
        key: String,
        who: SharedString,
        reason: Option<SharedString>,
        oferta: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("senha").masked(true));
        let prompt =
            cx.new(|_| PasswordPrompt { who: who.clone(), reason, input: input.clone(), oferta, guardar: false });
        let focus = input.read(cx).focus_handle(cx);
        let win = cx.entity().downgrade();
        let (ok_win, ok_key, ok_prompt) = (win.clone(), key.clone(), prompt.clone());
        let (empty_win, empty_key) = (win.clone(), key.clone());
        let (close_win, close_key) = (win, key);
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (ok_win, ok_key, ok_prompt) = (ok_win.clone(), ok_key.clone(), ok_prompt.clone());
            let (btn_win, btn_key, btn_prompt) = (ok_win.clone(), ok_key.clone(), ok_prompt.clone());
            let (empty_win, empty_key) = (empty_win.clone(), empty_key.clone());
            let (close_win, close_key) = (close_win.clone(), close_key.clone());
            dialog
                .title(format!("Senha de {who}"))
                .w(px(420.))
                .on_ok(move |_, _, cx| {
                    let p = ok_prompt.read(cx);
                    let (password, guardar) = (p.value(cx), p.guardar);
                    _ = ok_win.update(cx, |w, cx| w.set_session_password(&ok_key, password, guardar, cx));
                    true
                })
                .on_close(move |_, _, cx| {
                    _ = close_win.update(cx, |w, _| w.prompting.remove(&close_key));
                })
                .child(prompt.clone())
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("pw-empty", &p).child("Sem senha").on_click(move |_, window, cx| {
                            _ = empty_win
                                .update(cx, |w, cx| w.set_session_password(&empty_key, String::new(), false, cx));
                            window.close_dialog(cx);
                        }))
                        .child(
                            button("pw-cancel", &p).child("Cancelar").on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(primary("pw-ok", &p).child("Conectar").on_click(move |_, window, cx| {
                            let p = btn_prompt.read(cx);
                            let (password, guardar) = (p.value(cx), p.guardar);
                            _ = btn_win.update(cx, |w, cx| w.set_session_password(&btn_key, password, guardar, cx));
                            window.close_dialog(cx);
                        })),
                )
        });
        window.focus(&focus, cx);
    }

    /// Guarda a senha (só em memória) e reconecta todos os destinos dessa conexão com ela. Com `guardar`
    /// (#22), a senha fica pendente: vai ao cofre quando a conexão abrir com ela (ver `senha_em_uso`).
    fn set_session_password(&mut self, key: &str, password: String, guardar: bool, cx: &mut Context<Self>) {
        self.prompting.remove(key);
        // sem senha digitada, sem caixa marcada ou sem alias, nada fica pendente
        let guardar = guardar && !password.is_empty() && !key.is_empty();
        if !guardar {
            self.senhas_a_guardar.remove(key);
        }
        let keys: Vec<(String, String)> = self.targets.keys().filter(|k| k.0 == key).cloned().collect();
        for k in keys {
            let conn = self.targets[&k].conn.clone();
            let info = ConnInfo { password: Some(password.clone()), ..(*conn.read(cx).info).clone() };
            self.session_passwords.insert(key.to_string(), (identity(&info), password.clone()));
            if guardar {
                self.senhas_a_guardar.insert(key.to_string(), (identity(&info), password.clone()));
            }
            conn.update(cx, |c, cx| c.set_info(info, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_changes_with_user_host_or_port() {
        let a = ConnInfo::from_url("mysql://root@h:3306/").unwrap();
        assert_eq!(identity(&a), "root@h:3306");
        for other in ["mysql://app@h:3306/", "mysql://root@x:3306/", "mysql://root@h:3307/"] {
            assert_ne!(identity(&ConnInfo::from_url(other).unwrap()), identity(&a));
        }
        // o banco e a senha não entram: a mesma senha vale para todos os bancos da conexão
        let b = ConnInfo::from_url("mysql://root:x@h:3306/outro").unwrap();
        assert_eq!(identity(&b), identity(&a));
    }

    #[test]
    fn motivo_do_cofre_diz_que_nao_respondeu_e_por_que() {
        let motivo = motivo_do_cofre("Secret Service fora do ar");
        assert!(motivo.contains("não respondeu") && motivo.contains("Secret Service fora do ar"), "{motivo}");
    }

    #[test]
    fn senha_guardada_so_vai_ao_cofre_depois_que_a_conexao_abre_com_ela() {
        let com_a_senha = ConnInfo::from_url("mysql://root:nova@h:3306/").unwrap();
        let quem = identity(&com_a_senha);
        // ainda conectando: espera
        assert_eq!(pendencia_apos(false, false, &quem, "nova", &com_a_senha), Pendencia::Esperar);
        // abriu com a senha digitada: guarda
        assert_eq!(pendencia_apos(true, false, &quem, "nova", &com_a_senha), Pendencia::Guardar);
        // recusada de novo (1045): descarta, e não grava
        assert_eq!(pendencia_apos(false, true, &quem, "nova", &com_a_senha), Pendencia::Descartar);
        // abriu com outra senha ou em outro servidor: não é a pendente, espera
        let outra = ConnInfo::from_url("mysql://root:outra@h:3306/").unwrap();
        assert_eq!(pendencia_apos(true, false, &quem, "nova", &outra), Pendencia::Esperar);
        let outro_host = ConnInfo::from_url("mysql://root:nova@x:3306/").unwrap();
        assert_eq!(pendencia_apos(true, false, &quem, "nova", &outro_host), Pendencia::Esperar);
    }
}
