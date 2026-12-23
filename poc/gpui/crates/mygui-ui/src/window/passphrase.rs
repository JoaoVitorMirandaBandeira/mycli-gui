//! Frase da chave SSH do túnel (#29). Quando o `ssh` não abre a chave (ela tem frase e o app não a
//! tem, ou a que o app tem não serve), a janela pede a frase no mesmo estilo do pedido de senha e
//! pergunta se ela vai para o cofre do sistema. A frase é do destino SSH (`ssh_host`), não da senha do
//! banco. Sem cofre, ela fica só na memória desta sessão, e a janela avisa.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, px,
};

use super::MainWindow;
use super::vault::{forget_passphrase, read_passphrase, write_passphrase};
use crate::connection::{Connection, Status};
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// O pedido da frase de um destino: o motivo (se a frase anterior foi recusada), a entrada e a escolha
/// de guardar no cofre (desmarcada por padrão: a frase fica só na sessão até o usuário pedir).
struct PassphrasePrompt {
    destino: SharedString,
    reason: Option<SharedString>,
    input: Entity<InputState>,
    guardar: bool,
}

impl PassphrasePrompt {
    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }
}

impl Render for PassphrasePrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let guardar = Checkbox::new("pf-guardar")
            .label("Guardar no cofre do sistema (senão, vale só nesta sessão)")
            .checked(self.guardar)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.guardar = *checked;
                cx.notify();
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .children(self.reason.clone().map(|r| div().text_size(px(13.)).text_color(p.err).child(r)))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(p.mut_)
                    .child(format!("Frase da chave SSH de {}. Não é a senha do banco.", self.destino)),
            )
            .child(Input::new(&self.input).mask_toggle())
            .child(guardar)
    }
}

/// O motivo do pedido da frase: o que o `ssh` disse e, se a frase anterior não abriu a chave, isso.
fn motivo_da_frase(recusada: bool, destino: &str, detalhe: &str) -> String {
    if recusada {
        format!("A frase não abriu a chave ({detalhe}). Confira e informe de novo.")
    } else {
        format!("O ssh não autenticou em {destino} ({detalhe}). Se a chave tem frase, informe-a.")
    }
}

impl MainWindow {
    /// Pede a frase da chave da conexão ativa, se ela pede (ao abrir, ao trocar de aba ou de conexão).
    pub(super) fn prompt_passphrase_if_needed(&mut self, cx: &mut Context<Self>) {
        let conn = self.active_connection(cx);
        if conn.read(cx).status.needs_passphrase() {
            self.ask_passphrase(conn, false, cx);
        }
    }

    /// Abre o pedido da frase de `conn` (#29). `force` refaz um pedido que foi cancelado. Sem `force` e
    /// sem frase recusada, antes de perguntar lê o cofre do destino (#22): a frase guardada entra sem
    /// pedido. Frase recusada vai direto ao pedido, sem reler o cofre, para não repetir a mesma tentativa.
    pub(crate) fn ask_passphrase(&mut self, conn: Entity<Connection>, force: bool, cx: &mut Context<Self>) {
        let (destino, recusada, detalhe) = match &conn.read(cx).status {
            Status::NeedsPassphrase { destino, recusada, detalhe } => {
                (destino.to_string(), *recusada, detalhe.to_string())
            }
            _ => return,
        };
        if force {
            self.prompting_frase.remove(&destino);
        }
        if !self.prompting_frase.insert(destino.clone()) {
            return;
        }
        let reason = Some(SharedString::from(motivo_da_frase(recusada, &destino, &detalhe)));
        let vault = (!force && !recusada).then(|| read_passphrase(&destino, cx));
        // fora desta atualização: abrir diálogo é atualizar a janela, e ela já está em uso aqui
        let handle = self.handle;
        cx.spawn(async move |this, cx| {
            if let Some(read) = vault
                && let Ok(Some(frase)) = read.await
            {
                _ = this.update(cx, |w, cx| w.set_session_passphrase(&destino, frase, false, cx));
                return;
            }
            cx.update(|cx| {
                _ = handle.update(cx, |_, window, cx| {
                    _ = this.update(cx, |w, cx| w.open_passphrase_prompt(destino, reason, window, cx));
                });
            });
        })
        .detach();
    }

    fn open_passphrase_prompt(
        &mut self,
        destino: String,
        reason: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("frase da chave").masked(true));
        let prompt = cx.new(|_| PassphrasePrompt {
            destino: destino.clone().into(),
            reason,
            input: input.clone(),
            guardar: false,
        });
        let focus = input.read(cx).focus_handle(cx);
        let titulo = format!("Frase da chave SSH de {destino}");
        let win = cx.entity().downgrade();
        let (ok_win, ok_destino, ok_prompt) = (win.clone(), destino.clone(), prompt.clone());
        let (btn_win, btn_destino, btn_prompt) = (ok_win.clone(), ok_destino.clone(), ok_prompt.clone());
        let (esquecer_win, esquecer_destino) = (win, destino);
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (ok_win, ok_destino, ok_prompt) = (ok_win.clone(), ok_destino.clone(), ok_prompt.clone());
            let (btn_win, btn_destino, btn_prompt) = (btn_win.clone(), btn_destino.clone(), btn_prompt.clone());
            let (esquecer_win, esquecer_destino) = (esquecer_win.clone(), esquecer_destino.clone());
            dialog
                .title(titulo.clone())
                .w(px(440.))
                .on_ok(move |_, _, cx| {
                    let (frase, guardar) = (ok_prompt.read(cx).value(cx), ok_prompt.read(cx).guardar);
                    _ = ok_win.update(cx, |w, cx| w.set_session_passphrase(&ok_destino, frase, guardar, cx));
                    true
                })
                .child(prompt.clone())
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("pf-forget", &p).child("Esquecer a frase guardada").on_click(
                            move |_, window, cx| {
                                _ = esquecer_win.update(cx, |w, cx| w.esquecer_frase_guardada(&esquecer_destino, cx));
                                window.close_dialog(cx);
                            },
                        ))
                        .child(
                            button("pf-cancel", &p).child("Cancelar").on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(primary("pf-ok", &p).child("Conectar").on_click(move |_, window, cx| {
                            let (frase, guardar) = (btn_prompt.read(cx).value(cx), btn_prompt.read(cx).guardar);
                            _ = btn_win.update(cx, |w, cx| w.set_session_passphrase(&btn_destino, frase, guardar, cx));
                            window.close_dialog(cx);
                        })),
                )
        });
        window.focus(&focus, cx);
    }

    /// Guarda a frase do destino só na sessão e, se pedido, no cofre do sistema; depois reconecta as
    /// conexões que a esperam (#29). Sem cofre, avisa e a frase vale só nesta sessão.
    fn set_session_passphrase(&mut self, destino: &str, frase: String, guardar: bool, cx: &mut Context<Self>) {
        self.prompting_frase.remove(destino);
        if let Err(e) = mygui_db::tunnel::definir_frase(destino, &frase) {
            self.show_connection_error(&e.to_string(), cx);
            return;
        }
        let esperam: Vec<Entity<Connection>> = self
            .targets
            .values()
            .map(|t| t.conn.clone())
            .filter(|conn| conn.read(cx).status.needs_passphrase_for(destino))
            .collect();
        // com "guardar", a frase vai ao cofre só quando uma destas conexões abrir com ela (ver `frase_em_uso`)
        if guardar {
            let ids = esperam.iter().map(|c| c.entity_id()).collect();
            self.frases_a_guardar.insert(destino.into(), (frase, ids));
        } else {
            self.frases_a_guardar.remove(destino);
        }
        for conn in esperam {
            conn.update(cx, |c, cx| c.reload(cx));
        }
    }

    /// "Esquecer a frase guardada": tira a frase do destino da sessão e do cofre do sistema. Não
    /// reconecta: a próxima conexão que precisar pede a frase de novo. O aviso de falha do cofre sai
    /// na janela; a frase já saiu da memória desta sessão.
    fn esquecer_frase_guardada(&mut self, destino: &str, cx: &mut Context<Self>) {
        mygui_db::tunnel::esquecer_frase(destino);
        self.frases_a_guardar.remove(destino);
        let apagar = forget_passphrase(destino, cx);
        cx.spawn(async move |this, cx| {
            if let Err(e) = apagar.await {
                _ = this.update(cx, |w, cx| {
                    w.show_connection_error(
                        &format!("a frase saiu desta sessão, mas o cofre do sistema não a apagou ({e})."),
                        cx,
                    )
                });
            }
        })
        .detach();
    }

    /// A conexão `conn` mudou de estado (#29). Se ela estava esperando a frase guardada para ir ao
    /// cofre: quando abre, a frase vai para lá (ela já provou que serve); quando é recusada, a pendência
    /// sai. Outras conexões do mesmo destino não mexem nela.
    pub(super) fn frase_em_uso(&mut self, conn: &Entity<Connection>, cx: &mut Context<Self>) {
        let c = conn.read(cx);
        let Some(destino) = c.info.ssh_host.clone() else { return };
        let conectou = matches!(c.status, Status::Connected { .. });
        let recusou = matches!(c.status, Status::NeedsPassphrase { recusada: true, .. });
        let id = conn.entity_id();
        let Some((_, esperam)) = self.frases_a_guardar.get(&destino) else { return };
        if !esperam.contains(&id) {
            return;
        }
        if conectou {
            if let Some((frase, _)) = self.frases_a_guardar.remove(&destino) {
                self.gravar_frase(&destino, &frase, cx);
            }
        } else if recusou {
            self.frases_a_guardar.remove(&destino);
        }
    }

    /// Grava a frase do destino no cofre do sistema; sem cofre, avisa e a frase segue só na sessão.
    fn gravar_frase(&mut self, destino: &str, frase: &str, cx: &mut Context<Self>) {
        let gravacao = write_passphrase(destino, frase, cx);
        cx.spawn(async move |this, cx| {
            if let Err(e) = gravacao.await {
                _ = this.update(cx, |w, cx| {
                    w.show_connection_error(
                        &format!("Cofre de senhas do sistema indisponível ({e}). A frase vale só nesta sessão."),
                        cx,
                    )
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::motivo_da_frase;

    #[test]
    fn motivo_diz_o_que_o_ssh_disse_e_se_a_frase_nao_serviu() {
        let pede = motivo_da_frase(false, "bastion", "Permission denied (publickey).");
        assert!(pede.contains("bastion") && pede.contains("Permission denied (publickey)"), "{pede}");
        let recusa = motivo_da_frase(true, "bastion", "incorrect passphrase supplied");
        assert!(recusa.contains("não abriu a chave") && recusa.contains("incorrect passphrase"), "{recusa}");
    }
}
