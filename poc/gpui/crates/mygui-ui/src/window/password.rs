//! Senha sob demanda (#71): conexão salva sem senha (`usuário@host`) ou recusada pelo servidor
//! (`1045`) abre este pedido. Antes de perguntar, a senha é procurada no cofre do sistema (#22).
//! A senha digitada vale só nesta janela, em memória: não vai para o `~/.myclirc`, para o log nem
//! para o estado da sessão. No 1045 a senha em memória é descartada e o pedido volta.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, px,
};
use mygui_db::ConnInfo;

use super::MainWindow;
use super::vault::read_secret;
use crate::connection::{Connection, Status};
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// Quem é a conexão (para a senha em memória só valer para o mesmo usuário e servidor).
pub(super) fn identity(info: &ConnInfo) -> String {
    format!("{}@{}:{}", info.user, info.host, info.port)
}

struct PasswordPrompt {
    who: SharedString,
    /// Por que está pedindo de novo (acesso negado), quando for o caso.
    reason: Option<SharedString>,
    input: Entity<InputState>,
}

impl PasswordPrompt {
    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }
}

impl Render for PasswordPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .children(self.reason.clone().map(|r| div().text_size(px(13.)).text_color(p.err).child(r)))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(p.mut_)
                    .child(format!("Senha de {}. Fica só na memória desta janela.", self.who)),
            )
            .child(Input::new(&self.input).mask_toggle())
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
        // conexão salva sem senha no arquivo: a senha pode estar no cofre (#22). Só na primeira
        // vez: senha recusada (1045) ou pedido refeito pelo usuário vão direto ao pedido
        let vault = (!force && matches!(c.status, Status::NeedsPassword))
            .then(|| c.alias.as_deref().map(|a| read_secret(a, (*c.info).clone(), cx)))
            .flatten();
        // fora desta atualização: abrir diálogo é atualizar a janela, e ela já está em uso aqui
        let handle = self.handle;
        cx.spawn(async move |this, cx| {
            if let Some(read) = vault
                && let Ok(Some(password)) = read.await
            {
                _ = this.update(cx, |w, cx| w.set_session_password(&key, password, cx));
                return;
            }
            cx.update(|cx| {
                _ = handle.update(cx, |_, window, cx| {
                    _ = this.update(cx, |w, cx| w.open_password_prompt(key, who, reason, window, cx));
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("senha").masked(true));
        let prompt = cx.new(|_| PasswordPrompt { who: who.clone(), reason, input: input.clone() });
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
                    let password = ok_prompt.read(cx).value(cx);
                    _ = ok_win.update(cx, |w, cx| w.set_session_password(&ok_key, password, cx));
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
                            _ = empty_win.update(cx, |w, cx| w.set_session_password(&empty_key, String::new(), cx));
                            window.close_dialog(cx);
                        }))
                        .child(
                            button("pw-cancel", &p).child("Cancelar").on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(primary("pw-ok", &p).child("Conectar").on_click(move |_, window, cx| {
                            let password = btn_prompt.read(cx).value(cx);
                            _ = btn_win.update(cx, |w, cx| w.set_session_password(&btn_key, password, cx));
                            window.close_dialog(cx);
                        })),
                )
        });
        window.focus(&focus, cx);
    }

    /// Guarda a senha (só em memória) e reconecta todos os destinos dessa conexão com ela.
    fn set_session_password(&mut self, key: &str, password: String, cx: &mut Context<Self>) {
        self.prompting.remove(key);
        let keys: Vec<(String, String)> = self.targets.keys().filter(|k| k.0 == key).cloned().collect();
        for k in keys {
            let conn = self.targets[&k].conn.clone();
            let info = ConnInfo { password: Some(password.clone()), ..(*conn.read(cx).info).clone() };
            self.session_passwords.insert(key.to_string(), (identity(&info), password.clone()));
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
}
