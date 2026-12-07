//! Senhas no cofre do sistema (#22), pela API de credenciais do GPUI (Secret Service no Linux,
//! Keychain no macOS, Credential Manager no Windows): nada de dependência nova e nada carregado na
//! abertura; o cofre só é consultado quando uma conexão sem senha no `~/.myclirc` vai conectar ou
//! ser editada. As regras (chave, dono, o que sai do arquivo) estão em `mygui_db::vault`.
use gpui_kit::{App, Context, Task};
use mygui_db::{ConnInfo, SavedConnection, saved, vault};

use super::MainWindow;
use super::password::identity;

/// A senha desta conexão no cofre; `None` sem senha guardada, de outro dono ou sem cofre.
pub(super) fn read_secret(alias: &str, info: ConnInfo, cx: &App) -> Task<Option<String>> {
    let read = cx.read_credentials(&vault::key(alias));
    cx.background_executor().spawn(async move {
        match read.await {
            Ok(Some((who, secret))) => vault::accept(&info, &who, secret),
            Ok(None) | Err(_) => None,
        }
    })
}

/// Guarda a senha de `info` no cofre, trocando a que houver. `Err` quando não há cofre (servidor sem
/// sessão gráfica, Secret Service ausente): quem chama mantém a senha no arquivo e avisa.
///
/// Gravar por cima já troca a senha do mesmo dono em todos os backends (Keychain e Credential
/// Manager trocam pela chave; o Secret Service, pela chave + usuário). Só quando o dono mudou é
/// preciso apagar antes: no Secret Service a gravação criaria um segundo item na mesma chave, e a
/// leitura poderia devolver o antigo. Assim, uma gravação que falha (cofre trancado, prompt
/// cancelado) não leva junto a senha que já estava lá.
pub(super) fn write_secret(alias: &str, info: &ConnInfo, cx: &App) -> Task<Result<(), String>> {
    let (key, who) = (vault::key(alias), vault::account(info));
    let secret = vault::secret(info).unwrap_or_default().as_bytes().to_vec();
    cx.spawn(async move |cx| {
        let current = cx.update(|cx| cx.read_credentials(&key)).await;
        if matches!(&current, Ok(Some((owner, _))) if *owner != who) {
            _ = cx.update(|cx| cx.delete_credentials(&key)).await;
        }
        cx.update(|cx| cx.write_credentials(&key, &who, &secret)).await.map_err(|e| e.to_string())
    })
}

/// Tira a senha da conexão do cofre (apagar, renomear, "perguntar ao conectar"). Sem cofre ou sem
/// senha guardada, não faz nada.
pub(super) fn forget_secret(alias: &str, cx: &App) {
    cx.delete_credentials(&vault::key(alias)).detach();
}

/// O aviso de quando o cofre não está disponível.
pub(super) fn unavailable(e: &str) -> String {
    format!("Cofre de senhas do sistema indisponível ({e}). A senha ficou no ~/.myclirc, como antes.")
}

impl MainWindow {
    /// A senha que acabou de ser salva vale já para os destinos abertos dessa conexão (sem pedir de
    /// novo nem usar uma senha antiga digitada antes). Sem senha ("perguntar ao conectar"), a que
    /// estava em memória sai: o próximo conectar pergunta.
    pub(super) fn remember_password(&mut self, alias: &str, info: &ConnInfo) {
        match &info.password {
            Some(password) => {
                self.session_passwords.insert(alias.to_string(), (identity(info), password.clone()));
            }
            None => {
                self.session_passwords.remove(alias);
            }
        }
    }

    /// A conexão saiu (apagada ou renomeada): a senha em memória do nome antigo sai junto.
    pub(super) fn forget_password(&mut self, alias: &str) {
        self.session_passwords.remove(alias);
    }

    /// Conexões com a senha em texto puro no `~/.myclirc`.
    pub fn plain_passwords(&self) -> usize {
        vault::plain(&self.saved).len()
    }

    /// "Mover N senhas para o cofre": cada senha vai para o cofre, uma por vez; só as que entraram
    /// saem do `~/.myclirc`, numa única escrita atômica.
    /// Um segundo clique enquanto o cofre ainda responde (esperando desbloqueio) não faz nada.
    pub fn move_passwords_to_vault(&mut self, cx: &mut Context<Self>) {
        let plain: Vec<SavedConnection> = vault::plain(&self.saved).into_iter().cloned().collect();
        if plain.is_empty() || self.moving_to_vault {
            return;
        }
        self.moving_to_vault = true;
        cx.spawn(async move |this, cx| {
            let (mut moved, mut failed) = (vec![], None);
            for s in plain {
                match cx.update(|cx| write_secret(&s.alias, &s.info, cx)).await {
                    Ok(()) => moved.push(s),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            _ = this.update(cx, |w, cx| w.finish_move(moved, failed, cx));
        })
        .detach();
    }

    fn finish_move(&mut self, moved: Vec<SavedConnection>, failed: Option<String>, cx: &mut Context<Self>) {
        self.moving_to_vault = false;
        if moved.is_empty() {
            if let Some(e) = failed {
                self.show_connection_error(
                    &format!("Cofre de senhas do sistema indisponível ({e}): as senhas continuam no ~/.myclirc."),
                    cx,
                );
            }
            return;
        }
        let stripped: Vec<(&str, ConnInfo)> =
            moved.iter().map(|s| (s.alias.as_str(), vault::without_secret(&s.info))).collect();
        let entries: Vec<(&str, &ConnInfo)> = stripped.iter().map(|(a, i)| (*a, i)).collect();
        let written = saved::myclirc_path()
            .ok_or_else(|| "sem HOME".to_string())
            .and_then(|path| saved::save_many(&path, &entries).map_err(|e| format!("{}: {e}", path.display())));
        let mut text = match written {
            Ok(()) => {
                for s in &moved {
                    self.remember_password(&s.alias, &s.info);
                }
                self.saved_changed(None, cx);
                format!("{} senha(s) movida(s) para o cofre do sistema; o ~/.myclirc ficou sem elas.", moved.len())
            }
            Err(e) => format!("Não deu para regravar o ~/.myclirc ({e}); as senhas continuam nele."),
        };
        if let Some(e) = failed {
            text.push_str(&format!(" Cofre do sistema indisponível ({e}): as demais senhas continuam no ~/.myclirc."));
        }
        self.show_connection_error(&text, cx);
    }
}
