//! Troca da senha expirada (#288). Quando o servidor recusa a entrada (`1862`) ou a sessão fica
//! restrita (`1820`), a janela abre este diálogo: usuário só leitura, senha nova e confirmação. A troca
//! vai ao servidor em segundo plano (`mygui_db::troca_senha`). Só depois do OK do servidor a senha nova
//! entra na memória da sessão, reconecta os destinos da conexão e substitui a antiga onde ela estava
//! guardada (cofre ou `~/.myclirc`). Se a gravação falhar, o aviso diz que a senha já mudou no servidor.
use std::io;
use std::path::Path;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, px,
};
use mygui_db::{ConnInfo, DbError, DbResult, SslMode, saved, troca_senha, vault};

use super::MainWindow;
use super::password::identity;
use super::vault::{read_secret, write_secret};
use crate::connection::Connection;
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// O diálogo: o usuário (só leitura), as duas senhas, o aviso de criptografia e o erro da última tentativa.
/// `fechado` vira `true` quando o usuário fecha o diálogo: a troca em voo ainda termina e avisa pelo alerta.
struct TrocaSenhaPrompt {
    usuario: SharedString,
    nova: Entity<InputState>,
    confirma: Entity<InputState>,
    /// O motivo do pedido (a senha expirou), em tom neutro.
    aviso: SharedString,
    /// A última tentativa recusada, com o motivo para o usuário.
    erro: Option<SharedString>,
    /// O aviso de criptografia da conexão (`aviso_criptografia`), se ela não garante TLS nem túnel.
    criptografia: Option<&'static str>,
    enviando: bool,
    fechado: bool,
}

impl Render for TrocaSenhaPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_size(px(13.)).text_color(p.mut_).child(self.aviso.clone()))
            .children(self.erro.clone().map(|e| div().text_size(px(13.)).text_color(p.err).child(e)))
            .child(div().text_size(px(13.)).text_color(p.mut_).child(format!("Usuário: {}", self.usuario)))
            .child(Input::new(&self.nova).mask_toggle())
            .child(Input::new(&self.confirma).mask_toggle())
            .children(self.criptografia.map(|aviso| div().text_size(px(13.)).text_color(p.err).child(aviso)))
    }
}

impl TrocaSenhaPrompt {
    fn valor(&self, cx: &App) -> (String, String) {
        (self.nova.read(cx).value().to_string(), self.confirma.read(cx).value().to_string())
    }
}

/// O que dá para checar antes de enviar: senha nova preenchida e igual à confirmação.
fn validar(nova: &str, confirma: &str) -> Result<(), &'static str> {
    if nova.is_empty() {
        return Err("Digite a senha nova.");
    }
    if nova != confirma {
        return Err("As senhas não conferem.");
    }
    Ok(())
}

/// O aviso de criptografia do diálogo. Sem TLS nem túnel, a senha nova vai em texto puro. Com `PREFERRED`
/// o TLS é só tentado: o aviso diz isso, sem afirmar que a senha vai sem criptografia.
fn aviso_criptografia(info: &ConnInfo) -> Option<&'static str> {
    if info.ssh_host.is_some() {
        return None;
    }
    match info.ssl_mode {
        SslMode::Disabled => Some("⚠ Esta conexão não usa TLS nem túnel: a senha nova vai sem criptografia."),
        SslMode::Preferred => {
            Some("⚠ Sem TLS garantido: se o servidor não tiver TLS, a senha nova vai sem criptografia.")
        }
        SslMode::Required | SslMode::VerifyCa | SslMode::VerifyIdentity => None,
    }
}

/// O que a troca fez com a senha guardada no `~/.myclirc`.
#[derive(Debug, PartialEq, Eq)]
enum NoArquivo {
    /// Havia a senha antiga desta conexão no arquivo: agora é a nova.
    Trocada,
    /// Esta conexão não tem senha no arquivo (ela está no cofre, ou não está guardada): o arquivo não muda.
    NaoGuardada,
    /// O arquivo tem outra senha, ou a linha é de outro usuário e servidor: não é a que o servidor recusou.
    Outra,
}

/// Mesmo destino: mesmo usuário, servidor, porta, túnel SSH e TLS. Não contam o banco (muda com `USE`) nem a
/// senha (é a que está sendo trocada). Na dúvida, não é o mesmo.
fn mesmo_destino(a: &ConnInfo, b: &ConnInfo) -> bool {
    ConnInfo { db: None, password: None, ..a.clone() } == ConnInfo { db: None, password: None, ..b.clone() }
}

/// O destino da troca em voo: a conta e o túnel, que é o que a senha identifica. Dois bancos do mesmo alias
/// são o mesmo destino, e não se trocam duas vezes.
fn chave_da_troca(info: &ConnInfo) -> String {
    format!("{}|{}", vault::account(info), info.ssh_host.as_deref().unwrap_or_default())
}

/// O destino ainda é o da troca: mesmo destino e a senha ainda é a antiga (a que o servidor recusou).
fn eh_a_da_troca(info: &ConnInfo, antiga: &ConnInfo) -> bool {
    mesmo_destino(info, antiga) && info.password == antiga.password
}

/// A conexão salva com este alias no `~/.myclirc`, lida agora. Sem arquivo, ou sem o alias: `None`.
fn salva(caminho: &Path, alias: &str) -> io::Result<Option<ConnInfo>> {
    let texto = match std::fs::read_to_string(caminho) {
        Ok(texto) => texto,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    Ok(saved::parse(&texto).into_iter().find(|s| s.alias == alias).map(|s| s.info))
}

/// Troca a senha no `~/.myclirc` só se a linha do alias é deste destino e ainda tem a senha antiga. A escrita é
/// a atômica do `saved::save`; sem senha no arquivo, nada é gravado.
fn troca_no_arquivo(caminho: &Path, alias: &str, antiga: &ConnInfo, nova: &str) -> io::Result<NoArquivo> {
    let Some(entrada) = salva(caminho, alias)? else {
        return Ok(NoArquivo::NaoGuardada);
    };
    if !mesmo_destino(&entrada, antiga) {
        return Ok(NoArquivo::Outra);
    }
    let antiga_senha = antiga.password.as_deref().unwrap_or_default();
    match entrada.password.as_deref() {
        Some(senha) if senha == antiga_senha => {
            let info = ConnInfo { password: Some(nova.into()), ..entrada };
            saved::save(caminho, Some(alias), alias, &info)?;
            Ok(NoArquivo::Trocada)
        }
        Some(senha) if !senha.is_empty() => Ok(NoArquivo::Outra),
        _ => Ok(NoArquivo::NaoGuardada),
    }
}

/// Na hora de gravar no cofre: o alias ainda está no `~/.myclirc`, é o mesmo destino e não tem senha nele (a
/// senha fica no cofre). Relido agora, porque a conexão pode ter sido editada enquanto o cofre respondia.
fn cofre_ainda_e_da_troca(caminho: Option<&Path>, alias: &str, antiga: &ConnInfo) -> bool {
    let Some(caminho) = caminho else {
        return false;
    };
    match salva(caminho, alias) {
        Ok(Some(entrada)) => {
            mesmo_destino(&entrada, antiga) && entrada.password.as_deref().unwrap_or_default().is_empty()
        }
        _ => false,
    }
}

/// O aviso quando o servidor já trocou a senha e a gravação local não deu certo: a guardada ainda é a antiga.
fn aviso_arquivo(erro: &io::Error) -> String {
    format!(
        "A senha já mudou no servidor, mas não deu para regravar o ~/.myclirc ({erro}). A senha guardada ainda é a antiga."
    )
}

fn aviso_cofre(erro: &str) -> String {
    format!(
        "A senha já mudou no servidor, mas o cofre do sistema não a atualizou ({erro}). A senha guardada ainda é a antiga."
    )
}

fn aviso_leitura_cofre(erro: &str) -> String {
    format!(
        "A senha já mudou no servidor, mas não deu para ler o cofre do sistema ({erro}). Se houver senha guardada nele, ela ainda é a antiga."
    )
}

/// Uma troca em voo: o alias e o destino (`chave_da_troca`), o diálogo que espera o resultado e as senhas antes
/// e depois. Os destinos abertos do alias são os que recebem a senha nova, e só os que ainda são o da troca.
struct Pedido {
    key: String,
    chave: String,
    conn: Entity<Connection>,
    prompt: Entity<TrocaSenhaPrompt>,
    antiga: ConnInfo,
    nova: String,
}

const AVISO_OUTRA: &str =
    "A senha já mudou no servidor, mas a guardada no ~/.myclirc não é a que estava em uso: não a alterei.";

const AVISO_SENHA_ATUAL_RECUSADA: &str =
    "A senha atual já não entrou: ela pode ter sido trocada antes. Informe a senha de novo.";

const AVISO_EDITADA: &str = "A senha já mudou no servidor, mas a conexão foi editada enquanto a troca esperava o \
     resultado: a senha guardada não foi alterada. Confira a conexão e a senha que ela usa.";

const AVISO_EM_ANDAMENTO: &str = "A troca de senha desta conexão ainda está em andamento. Espere o resultado antes de \
     tentar de novo.";

impl MainWindow {
    /// Abre o diálogo de troca para `conn`, se ela espera a troca. `force` refaz um pedido que foi fechado.
    pub(crate) fn ask_troca_senha(&mut self, conn: Entity<Connection>, force: bool, cx: &mut Context<Self>) {
        let c = conn.read(cx);
        if !c.status.needs_troca_senha() {
            return;
        }
        let key = c.alias.clone().unwrap_or_default();
        // a troca deste destino ainda não respondeu: outra não sai. Reabrir (`force`) só avisa; o automático cala,
        // porque roda a cada notificação da conexão
        if self.troca_em_voo.contains(&chave_da_troca(&c.info)) {
            if force {
                let handle = self.handle;
                let texto = AVISO_EM_ANDAMENTO.to_string();
                cx.defer(move |cx| {
                    _ = handle.update(cx, |_, window, cx| {
                        window.open_alert_dialog(cx, move |alert, _, _| {
                            alert.title("Trocar senha").description(texto.clone())
                        });
                    });
                });
            }
            return;
        }
        if force {
            self.prompting_troca.remove(&key);
        }
        if !self.prompting_troca.insert(key.clone()) {
            return;
        }
        let info = (*c.info).clone();
        // fora desta atualização: abrir diálogo é atualizar a janela, e ela já está em uso aqui
        let handle = self.handle;
        cx.spawn(async move |this, cx| {
            cx.update(|cx| {
                _ = handle.update(cx, |_, window, cx| {
                    _ = this.update(cx, |w, cx| w.open_troca_prompt(key, conn, info, window, cx));
                });
            });
        })
        .detach();
    }

    fn open_troca_prompt(
        &mut self,
        key: String,
        conn: Entity<Connection>,
        info: ConnInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let nova = cx.new(|cx| InputState::new(window, cx).placeholder("senha nova").masked(true));
        let confirma = cx.new(|cx| InputState::new(window, cx).placeholder("confirme a senha nova").masked(true));
        let prompt = cx.new(|_| TrocaSenhaPrompt {
            usuario: info.user.clone().into(),
            nova: nova.clone(),
            confirma: confirma.clone(),
            aviso: format!("A senha de {} expirou. Troque-a para entrar.", info.user).into(),
            erro: None,
            criptografia: aviso_criptografia(&info),
            enviando: false,
            fechado: false,
        });
        let focus = nova.read(cx).focus_handle(cx);
        let titulo = format!("Trocar senha expirada de {}", info.user);
        let win = cx.entity().downgrade();
        // cada botão e evento recebe a sua cópia: o construtor do diálogo roda a cada quadro
        let (ok_win, ok_key, ok_conn, ok_prompt) = (win.clone(), key.clone(), conn.clone(), prompt.clone());
        let (btn_win, btn_key, btn_conn, btn_prompt) = (win.clone(), key.clone(), conn.clone(), prompt.clone());
        let (cancel_win, cancel_key, cancel_prompt) = (win.clone(), key.clone(), prompt.clone());
        let (close_win, close_key, close_prompt) = (win, key, prompt.clone());
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (ok_win, ok_key, ok_conn, ok_prompt) =
                (ok_win.clone(), ok_key.clone(), ok_conn.clone(), ok_prompt.clone());
            let (btn_win, btn_key, btn_conn, btn_prompt) =
                (btn_win.clone(), btn_key.clone(), btn_conn.clone(), btn_prompt.clone());
            let (cancel_win, cancel_key, cancel_prompt) =
                (cancel_win.clone(), cancel_key.clone(), cancel_prompt.clone());
            let (close_win, close_key, close_prompt) = (close_win.clone(), close_key.clone(), close_prompt.clone());
            let enviando = btn_prompt.read(cx).enviando;
            dialog
                .title(titulo.clone())
                .w(px(460.))
                // Enter envia como o botão; o diálogo não fecha sozinho (só a troca confirmada fecha)
                .on_ok(move |_, _, cx| {
                    _ = ok_win.update(cx, |w, cx| w.enviar_troca_senha(&ok_key, &ok_conn, &ok_prompt, cx));
                    false
                })
                .on_close(move |_, _, cx| {
                    _ = close_win.update(cx, |w, _| w.prompting_troca.remove(&close_key));
                    close_prompt.update(cx, |p, _| p.fechado = true);
                })
                .child(prompt.clone())
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("tr-cancel", &p).child("Cancelar").on_click(move |_, window, cx| {
                            // o fechamento marca o diálogo sem depender do `on_close` da biblioteca: uma troca em voo
                            // que ainda não respondeu avisa pelo alerta, não num diálogo que já saiu da tela
                            _ = cancel_win.update(cx, |w, _| w.prompting_troca.remove(&cancel_key));
                            cancel_prompt.update(cx, |p, _| p.fechado = true);
                            window.close_dialog(cx);
                        }))
                        .child(
                            primary("tr-ok", &p).child(if enviando { "Trocando…" } else { "Trocar senha" }).on_click(
                                move |_, _, cx| {
                                    _ = btn_win
                                        .update(cx, |w, cx| w.enviar_troca_senha(&btn_key, &btn_conn, &btn_prompt, cx));
                                },
                            ),
                        ),
                )
        });
        window.focus(&focus, cx);
    }

    /// Valida, envia a troca ao servidor em segundo plano e espera o resultado. Enquanto envia, não envia de novo.
    fn enviar_troca_senha(
        &mut self,
        key: &str,
        conn: &Entity<Connection>,
        prompt: &Entity<TrocaSenhaPrompt>,
        cx: &mut Context<Self>,
    ) {
        if prompt.read(cx).enviando {
            return;
        }
        let antiga = (*conn.read(cx).info).clone();
        let chave = chave_da_troca(&antiga);
        // o diálogo de uma troca anterior fechou com ela ainda em voo: esta não sai outra vez
        if self.troca_em_voo.contains(&chave) {
            prompt.update(cx, |p, cx| {
                p.erro = Some(AVISO_EM_ANDAMENTO.into());
                cx.notify();
            });
            return;
        }
        let (nova, confirma) = prompt.read(cx).valor(cx);
        if let Err(motivo) = validar(&nova, &confirma) {
            prompt.update(cx, |p, cx| {
                p.erro = Some(motivo.into());
                cx.notify();
            });
            return;
        }
        prompt.update(cx, |p, cx| {
            p.enviando = true;
            p.erro = None;
            cx.notify();
        });
        let troca = {
            let (antiga, nova) = (antiga.clone(), nova.clone());
            cx.background_spawn(async move { troca_senha::trocar_senha(&antiga, &nova) })
        };
        self.troca_em_voo.insert(chave.clone());
        let pedido = Pedido { key: key.to_string(), chave, conn: conn.clone(), prompt: prompt.clone(), antiga, nova };
        cx.spawn(async move |this, cx| {
            let resultado: DbResult<()> = troca.await;
            _ = this.update(cx, |w, cx| w.troca_terminou(pedido, resultado, cx));
        })
        .detach();
    }

    /// O servidor respondeu à troca. Só o `Ok` mexe na senha guardada. A recusa fica no diálogo, para tentar
    /// de novo. Quando não dá para saber o que valeu (queda depois do envio) ou a senha atual já não entra,
    /// o diálogo sai, a conexão relê e o próprio estado conduz: `1045` pede a senha, `1862` reabre a troca.
    fn troca_terminou(&mut self, pedido: Pedido, resultado: DbResult<()>, cx: &mut Context<Self>) {
        // a resposta tira a troca em voo em qualquer desfecho, antes de qualquer reconexão ou aviso
        self.troca_em_voo.remove(&pedido.chave);
        let fechado = pedido.prompt.read(cx).fechado;
        match resultado {
            Ok(()) => {
                self.fecha_dialogo_troca(&pedido.key, fechado, cx);
                self.senha_trocada(&pedido, cx);
            }
            Err(e) if e.is_access_denied() => {
                self.fecha_dialogo_troca(&pedido.key, fechado, cx);
                self.avisar_troca(AVISO_SENHA_ATUAL_RECUSADA, cx);
                self.reconecta_da_troca(&pedido, cx);
            }
            Err(e @ DbError::TrocaSenhaIncerta) => {
                self.fecha_dialogo_troca(&pedido.key, fechado, cx);
                let aviso = format!("{e}\n\nA senha guardada não foi alterada: se a nova valer, atualize-a.");
                self.avisar_troca(&aviso, cx);
                self.reconecta_da_troca(&pedido, cx);
            }
            Err(e) if fechado => self.avisar_troca(&e.to_string(), cx),
            Err(e) => pedido.prompt.update(cx, |p, cx| {
                p.erro = Some(e.to_string().into());
                p.enviando = false;
                cx.notify();
            }),
        }
    }

    /// O diálogo de troca sai: a chave deixa de estar aberta e, se ele ainda está na tela, fecha.
    fn fecha_dialogo_troca(&mut self, key: &str, fechado: bool, cx: &mut Context<Self>) {
        // fechado, o próprio fechamento já tirou a chave (e ela pode ser de outro diálogo agora)
        if !fechado {
            self.prompting_troca.remove(key);
            _ = self.handle.update(cx, |_, window, cx| window.close_dialog(cx));
        }
    }

    /// Os destinos que ainda são o da troca (`eh_a_da_troca`): os abertos do alias e a conexão do próprio diálogo,
    /// que pode ter saído dos abertos (a comparação tira os seus destinos ao fechar) sem ter sido editada.
    /// Um destino editado não entra.
    fn destinos_da_troca(&self, pedido: &Pedido, cx: &mut Context<Self>) -> Vec<Entity<Connection>> {
        let mut candidatos: Vec<Entity<Connection>> =
            self.targets.iter().filter(|(k, _)| k.0 == pedido.key).map(|(_, t)| t.conn.clone()).collect();
        if !candidatos.iter().any(|c| c.entity_id() == pedido.conn.entity_id()) {
            candidatos.push(pedido.conn.clone());
        }
        let mut destinos = vec![];
        for c in candidatos {
            if eh_a_da_troca(&c.read(cx).info, &pedido.antiga) {
                destinos.push(c);
            }
        }
        destinos
    }

    /// A troca não aplicou nada (recusa ou resultado incerto): a conexão do diálogo relê o estado, se ainda é o
    /// da troca. Os outros destinos do alias seguem como estão: a senha atual não é a deles para decidir.
    fn reconecta_da_troca(&self, pedido: &Pedido, cx: &mut Context<Self>) {
        if eh_a_da_troca(&pedido.conn.read(cx).info, &pedido.antiga) {
            pedido.conn.update(cx, |c, cx| c.reload(cx));
        }
    }

    /// Um aviso da troca vai num alerta desta janela (pelo handle): a troca responde de fundo, e a janela
    /// ativa pode ser outra (ou nenhuma).
    fn avisar_troca(&self, texto: &str, cx: &mut Context<Self>) {
        let texto = texto.to_string();
        _ = self.handle.update(cx, |_, window, cx| {
            window.open_alert_dialog(cx, move |alert, _, _| alert.title("Trocar senha").description(texto.clone()));
        });
    }

    /// Depois do OK do servidor: a senha nova vai aos destinos que ainda são o da troca. Se a conexão salva do alias
    /// ainda é esse destino (lida agora), a senha nova também vale na sessão e vai à senha guardada (cofre ou
    /// `~/.myclirc`), se ela estava guardada. Sem alias (DSN), só a sessão. Sem destino nenhum, nada muda.
    fn senha_trocada(&mut self, pedido: &Pedido, cx: &mut Context<Self>) {
        let (key, antiga, nova) = (pedido.key.as_str(), &pedido.antiga, pedido.nova.as_str());
        let alvos = self.destinos_da_troca(pedido, cx);
        if alvos.is_empty() {
            self.avisar_troca(AVISO_EDITADA, cx);
            return;
        }
        // a salva é lida agora, porque a cópia em memória pode estar velha. Sem alias não há arquivo a conferir.
        let caminho = saved::myclirc_path();
        let salva_ok: io::Result<bool> = match (&caminho, key.is_empty()) {
            (_, true) => Ok(true),
            (None, false) => Ok(false),
            (Some(c), false) => salva(c, key).map(|guardada| guardada.is_some_and(|i| mesmo_destino(&i, antiga))),
        };
        let nova_info = ConnInfo { password: Some(nova.into()), ..antiga.clone() };
        // a senha só entra na memória desta janela se o alias ainda é este destino
        if matches!(salva_ok, Ok(true)) {
            self.session_passwords.insert(key.to_string(), (identity(&nova_info), nova.to_string()));
        }
        for c in alvos {
            c.update(cx, |c, cx| {
                let info = ConnInfo { password: Some(nova.into()), ..(*c.info).clone() };
                // `set_info` não faz nada se os dados não mudaram: a conexão então reconecta direto
                if *c.info == info {
                    c.reload(cx);
                } else {
                    c.set_info(info, cx);
                }
            });
        }
        if key.is_empty() {
            return;
        }
        match salva_ok {
            Err(e) => self.avisar_troca(&aviso_arquivo(&e), cx),
            Ok(false) => self.avisar_troca(AVISO_EDITADA, cx),
            Ok(true) => {
                let alias = key.to_string();
                let no_arquivo = match &caminho {
                    Some(caminho) => troca_no_arquivo(caminho, &alias, antiga, nova),
                    None => Ok(NoArquivo::NaoGuardada),
                };
                match no_arquivo {
                    Ok(NoArquivo::Trocada) => self.saved_changed(cx),
                    Ok(NoArquivo::NaoGuardada) => self.trocar_no_cofre(alias, antiga.password.clone(), nova_info, cx),
                    Ok(NoArquivo::Outra) => self.avisar_troca(AVISO_OUTRA, cx),
                    Err(e) => self.avisar_troca(&aviso_arquivo(&e), cx),
                }
            }
        }
    }

    /// Troca a senha no cofre, só se ele tem a senha antiga desta conexão. Sem senha guardada, não grava.
    fn trocar_no_cofre(&mut self, alias: String, antiga: Option<String>, nova_info: ConnInfo, cx: &mut Context<Self>) {
        let antiga = antiga.unwrap_or_default();
        let lida = read_secret(&alias, nova_info.clone(), cx);
        cx.spawn(async move |this, cx| match lida.await {
            Ok(Some(guardada)) if guardada == antiga => {
                // a conexão salva pode ter sido editada enquanto o cofre respondia: confere de novo antes de gravar
                // (`nova_info` tem o mesmo destino que a antiga; a senha não entra na comparação)
                if !cofre_ainda_e_da_troca(saved::myclirc_path().as_deref(), &alias, &nova_info) {
                    _ = this.update(cx, |w, cx| w.avisar_troca(AVISO_EDITADA, cx));
                    return;
                }
                let gravada = cx.update(|cx| write_secret(&alias, &nova_info, cx)).await;
                if let Err(e) = gravada {
                    _ = this.update(cx, |w, cx| w.avisar_troca(&aviso_cofre(&e), cx));
                }
            }
            Ok(_) => {}
            Err(e) => _ = this.update(cx, |w, cx| w.avisar_troca(&aviso_leitura_cofre(&e), cx)),
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use mygui_db::SavedConnection;

    use super::super::Target;
    use super::super::tests::{alerta_aberto, fecha_alerta, janela_de_estado};
    use super::*;
    use crate::connection::Status;

    fn info(url: &str) -> ConnInfo {
        ConnInfo::from_url(url).unwrap()
    }

    #[test]
    fn validar_exige_senha_nova_e_confirmacao_igual() {
        assert_eq!(validar("", ""), Err("Digite a senha nova."));
        assert_eq!(validar("", "x"), Err("Digite a senha nova."));
        assert_eq!(validar("nova-1", "nova-2"), Err("As senhas não conferem."));
        assert_eq!(validar("nova-1", "nova-1"), Ok(()));
    }

    #[test]
    fn aviso_de_criptografia_por_modo() {
        // sem TLS: afirma que vai sem criptografia
        let sem = aviso_criptografia(&info("mysql://u:p@h/")).unwrap();
        assert!(sem.contains("vai sem criptografia") && !sem.contains("pode"), "{sem}");
        // PREFERRED só tenta TLS: o aviso não afirma o que não se sabe
        let tenta = aviso_criptografia(&info("mysql://u:p@h/?ssl_mode=preferred")).unwrap();
        assert!(tenta.contains("Sem TLS garantido") && !tenta.contains("não usa TLS"), "{tenta}");
        assert_eq!(aviso_criptografia(&info("mysql://u:p@h/?ssl=true")), None);
        assert_eq!(aviso_criptografia(&info("mysql://u:p@h/?ssl_mode=verify-identity&ssl_ca=/tmp/ca.pem")), None);
        // com túnel SSH a conexão vai cifrada pelo `ssh`, mesmo sem TLS no MySQL
        assert_eq!(aviso_criptografia(&info("mysql://u:p@h/?ssh_host=bastion")), None);
    }

    #[test]
    fn troca_no_arquivo_so_mexe_na_senha_antiga_do_mesmo_dono() {
        let pasta = tempfile::tempdir().unwrap();
        let caminho = pasta.path().join("myclirc");
        let antiga = info("mysql://app:antiga-288@db:3306/vendas?ssl=true");
        std::fs::write(&caminho, "[alias_dsn]\nprod = mysql://app:antiga-288@db:3306/vendas?ssl=true\n").unwrap();
        assert_eq!(troca_no_arquivo(&caminho, "prod", &antiga, "nova-288").unwrap(), NoArquivo::Trocada);
        let texto = std::fs::read_to_string(&caminho).unwrap();
        assert!(texto.contains("nova-288") && !texto.contains("antiga-288"), "{texto}");
        // o banco e os parâmetros da linha ficam como estão
        assert!(texto.contains("/vendas?ssl=true"), "{texto}");
    }

    #[test]
    fn troca_no_arquivo_nao_guarda_senha_que_nao_estava() {
        let pasta = tempfile::tempdir().unwrap();
        let caminho = pasta.path().join("myclirc");
        let antiga = info("mysql://app:antiga-288@db:3306/");
        // sem senha na linha (cofre, ou "perguntar ao conectar"): o arquivo não muda
        let sem = "[alias_dsn]\nprod = mysql://app@db:3306/\n";
        std::fs::write(&caminho, sem).unwrap();
        assert_eq!(troca_no_arquivo(&caminho, "prod", &antiga, "nova-288").unwrap(), NoArquivo::NaoGuardada);
        assert_eq!(std::fs::read_to_string(&caminho).unwrap(), sem);
        // alias que não existe no arquivo
        assert_eq!(troca_no_arquivo(&caminho, "outro", &antiga, "nova-288").unwrap(), NoArquivo::NaoGuardada);
        // arquivo ausente
        let ausente = pasta.path().join("nao-existe");
        assert_eq!(troca_no_arquivo(&ausente, "prod", &antiga, "nova-288").unwrap(), NoArquivo::NaoGuardada);
        assert!(!ausente.exists());
    }

    #[test]
    fn troca_no_arquivo_respeita_senha_diferente_e_outro_dono() {
        let pasta = tempfile::tempdir().unwrap();
        let caminho = pasta.path().join("myclirc");
        let antiga = info("mysql://app:antiga-288@db:3306/");
        // a linha tem outra senha: não é a que o servidor recusou
        let outra = "[alias_dsn]\nprod = mysql://app:outra-senha@db:3306/\n";
        std::fs::write(&caminho, outra).unwrap();
        assert_eq!(troca_no_arquivo(&caminho, "prod", &antiga, "nova-288").unwrap(), NoArquivo::Outra);
        assert_eq!(std::fs::read_to_string(&caminho).unwrap(), outra);
        // o alias agora aponta para outro servidor: a senha antiga não é dela
        let trocado = "[alias_dsn]\nprod = mysql://app:antiga-288@outro:3306/\n";
        std::fs::write(&caminho, trocado).unwrap();
        assert_eq!(troca_no_arquivo(&caminho, "prod", &antiga, "nova-288").unwrap(), NoArquivo::Outra);
        assert_eq!(std::fs::read_to_string(&caminho).unwrap(), trocado);
    }

    #[test]
    fn falha_na_gravacao_do_arquivo_deixa_a_senha_antiga_e_avisa() {
        let pasta = tempfile::tempdir().unwrap();
        let caminho = pasta.path().join("myclirc");
        let original = "[alias_dsn]\nprod = mysql://app:antiga-288@db:3306/\n";
        std::fs::write(&caminho, original).unwrap();
        // um diretório no lugar do temporário faz a escrita atômica falhar
        std::fs::create_dir(pasta.path().join("myclirc.tmp")).unwrap();
        let antiga = info("mysql://app:antiga-288@db:3306/");
        let erro = troca_no_arquivo(&caminho, "prod", &antiga, "nova-288").unwrap_err();
        assert_eq!(std::fs::read_to_string(&caminho).unwrap(), original);
        let aviso = aviso_arquivo(&erro);
        assert!(aviso.contains("já mudou no servidor") && aviso.contains("ainda é a antiga"), "{aviso}");
        assert!(!aviso.contains("antiga-288") && !aviso.contains("nova-288"), "{aviso}");
    }

    #[test]
    fn avisos_nao_citam_a_senha() {
        for aviso in [
            aviso_cofre("cofre trancado"),
            aviso_leitura_cofre("sem Secret Service"),
            AVISO_OUTRA.into(),
            AVISO_EDITADA.into(),
        ] {
            assert!(aviso.contains("já mudou no servidor"), "{aviso}");
            assert!(!aviso.contains("antiga-288") && !aviso.contains("nova-288"), "{aviso}");
        }
        assert!(!AVISO_EM_ANDAMENTO.contains("288"));
    }

    #[test]
    fn mesmo_destino_ignora_banco_e_senha_mas_nao_servidor_porta_tunel_ou_tls() {
        let a = info("mysql://app:antiga-288@db:3306/vendas");
        assert!(mesmo_destino(&a, &info("mysql://app:nova-288@db:3306/outro")));
        assert!(!mesmo_destino(&a, &info("mysql://app:antiga-288@outro:3306/")));
        assert!(!mesmo_destino(&a, &info("mysql://app:antiga-288@db:3307/")));
        assert!(!mesmo_destino(&a, &info("mysql://outro:antiga-288@db:3306/")));
        assert!(!mesmo_destino(&a, &info("mysql://app:antiga-288@db:3306/?ssh_host=bastion")));
        assert!(!mesmo_destino(&a, &info("mysql://app:antiga-288@db:3306/?ssl_mode=required")));
        // a chave da troca em voo é a conta e o túnel: o mesmo destino com outro banco é a mesma chave
        assert_eq!(chave_da_troca(&a), chave_da_troca(&info("mysql://app:x@db:3306/outro")));
        assert_ne!(chave_da_troca(&a), chave_da_troca(&info("mysql://app:x@db:3306/?ssh_host=bastion")));
    }

    #[test]
    fn troca_no_arquivo_nao_troca_se_o_tunel_mudou() {
        let pasta = tempfile::tempdir().unwrap();
        let caminho = pasta.path().join("myclirc");
        let antiga = info("mysql://app:antiga-288@db:3306/");
        // a linha agora passa por outro túnel: a senha antiga é de outro destino
        let tunel = "[alias_dsn]\nprod = mysql://app:antiga-288@db:3306/?ssh_host=bastion\n";
        std::fs::write(&caminho, tunel).unwrap();
        assert_eq!(troca_no_arquivo(&caminho, "prod", &antiga, "nova-288").unwrap(), NoArquivo::Outra);
        assert_eq!(std::fs::read_to_string(&caminho).unwrap(), tunel);
    }

    #[test]
    fn cofre_so_grava_se_o_alias_ainda_e_o_mesmo_e_sem_senha_no_arquivo() {
        let pasta = tempfile::tempdir().unwrap();
        let caminho = pasta.path().join("myclirc");
        let antiga = info("mysql://app:antiga-288@db:3306/");
        // o alias sem senha no arquivo, no mesmo destino: a senha está no cofre e ele pode gravar
        std::fs::write(&caminho, "[alias_dsn]\nprod = mysql://app@db:3306/\n").unwrap();
        assert!(cofre_ainda_e_da_troca(Some(&caminho), "prod", &antiga));
        // editado para outro servidor enquanto o cofre respondia
        std::fs::write(&caminho, "[alias_dsn]\nprod = mysql://app@outro:3306/\n").unwrap();
        assert!(!cofre_ainda_e_da_troca(Some(&caminho), "prod", &antiga));
        // com senha no arquivo, a senha é a do arquivo e não a do cofre
        std::fs::write(&caminho, "[alias_dsn]\nprod = mysql://app:outra-288@db:3306/\n").unwrap();
        assert!(!cofre_ainda_e_da_troca(Some(&caminho), "prod", &antiga));
        // alias apagado
        std::fs::write(&caminho, "[alias_dsn]\noutro = mysql://app@db:3306/\n").unwrap();
        assert!(!cofre_ainda_e_da_troca(Some(&caminho), "prod", &antiga));
        // sem arquivo
        assert!(!cofre_ainda_e_da_troca(None, "prod", &antiga));
        assert!(!cofre_ainda_e_da_troca(Some(&pasta.path().join("nao-existe")), "prod", &antiga));
    }

    /// Um diálogo de troca com a mesma senha nova nos dois campos (sintética), como o usuário o preencheria.
    fn prompt_com(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        nova: &str,
        fechado: bool,
    ) -> Entity<TrocaSenhaPrompt> {
        cx.update_window(handle, |_, window, cx| {
            let campo_nova = cx.new(|cx| InputState::new(window, cx).default_value(nova.to_string()));
            let campo_confirma = cx.new(|cx| InputState::new(window, cx).default_value(nova.to_string()));
            cx.new(|_| TrocaSenhaPrompt {
                usuario: "test".into(),
                nova: campo_nova,
                confirma: campo_confirma,
                aviso: "".into(),
                erro: None,
                criptografia: None,
                enviando: false,
                fechado,
            })
        })
        .unwrap()
    }

    fn conexao_ativa(cx: &mut TestAppContext, view: &Entity<MainWindow>) -> Entity<Connection> {
        cx.update(|cx| view.read(cx).active_connection(cx))
    }

    /// Alias editado durante a espera: a senha nova não vai à conexão editada, ela não reconecta e o aviso sai.
    #[gpui_kit::test]
    fn alias_editado_durante_a_espera_nao_recebe_a_senha_nova(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let conn = conexao_ativa(cx, &view);
        let antiga = cx.update(|cx| (*conn.read(cx).info).clone());
        let prompt = prompt_com(cx, handle, "nova-288", true);
        // a conexão é editada para outra porta enquanto a troca espera o servidor
        cx.update(|cx| conn.update(cx, |c, cx| c.set_info(ConnInfo { port: 2, ..antiga.clone() }, cx)));
        cx.run_until_parked();
        let geracao = cx.update(|cx| conn.read(cx).generation());
        let pedido = Pedido {
            key: "local".into(),
            chave: chave_da_troca(&antiga),
            conn: conn.clone(),
            prompt,
            antiga,
            nova: "nova-288".into(),
        };
        cx.update(|cx| view.update(cx, |w, cx| w.troca_terminou(pedido, Ok(()), cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            let c = conn.read(cx);
            assert_eq!(c.info.password.as_deref(), Some("segredo-de-teste"), "a senha nova foi para a conexão editada");
            assert_eq!(c.info.port, 2);
            assert_eq!(c.generation(), geracao, "a conexão editada foi reconectada pela troca");
            assert!(view.read(cx).session_passwords.get("local").is_none_or(|(_, p)| p != "nova-288"));
        });
        assert!(alerta_aberto(cx, handle), "o aviso de conexão editada devia sair");
        fecha_alerta(cx, handle);
    }

    /// Alias editado e resultado incerto: a conexão editada não reconecta pela troca, e o aviso de incerteza sai.
    #[gpui_kit::test]
    fn alias_editado_com_resultado_incerto_nao_reconecta(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let conn = conexao_ativa(cx, &view);
        let antiga = cx.update(|cx| (*conn.read(cx).info).clone());
        let prompt = prompt_com(cx, handle, "nova-288", true);
        cx.update(|cx| conn.update(cx, |c, cx| c.set_info(ConnInfo { port: 2, ..antiga.clone() }, cx)));
        cx.run_until_parked();
        let geracao = cx.update(|cx| conn.read(cx).generation());
        let pedido = Pedido {
            key: "local".into(),
            chave: chave_da_troca(&antiga),
            conn: conn.clone(),
            prompt,
            antiga,
            nova: "nova-288".into(),
        };
        cx.update(|cx| view.update(cx, |w, cx| w.troca_terminou(pedido, Err(DbError::TrocaSenhaIncerta), cx)));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| conn.read(cx).generation()), geracao, "a conexão editada reconectou");
        assert!(alerta_aberto(cx, handle), "o aviso de resultado incerto devia sair");
        fecha_alerta(cx, handle);
    }

    /// O `~/.myclirc` já aponta para outro destino (editado por fora) e um destino novo do alias abriu com ele. A
    /// senha nova vai só ao destino que ainda é o da troca: a sessão e o arquivo não mudam, e o aviso sai.
    #[gpui_kit::test]
    fn arquivo_em_outro_destino_aplica_so_ao_destino_da_troca(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::troca_senha::tests::arquivo_em_outro_destino_aplica_so_ao_destino_da_troca",
        ) else {
            return;
        };
        let (handle, view) = janela_de_estado(cx);
        let conn = conexao_ativa(cx, &view);
        let antiga = cx.update(|cx| (*conn.read(cx).info).clone());
        let outra_porta = "[alias_dsn]\nlocal = mysql://test:segredo-de-teste@127.0.0.1:2/demo\n";
        std::fs::write(casa.join(".myclirc"), outra_porta).unwrap();
        let porta_nova = ConnInfo { port: 2, ..antiga.clone() };
        let novo = cx.update(|cx| cx.new(|cx| Connection::new(porta_nova.clone(), Some("local".into()), cx)));
        cx.update(|cx| {
            view.update(cx, |w, cx| {
                w.saved = vec![SavedConnection { alias: "local".into(), info: porta_nova.clone() }];
                let sub = cx.observe(&novo, |_, _, _| {});
                w.targets.insert(("local".into(), "novo".into()), Target { conn: novo.clone(), _sub: sub });
            })
        });
        cx.run_until_parked();
        let geracao_novo = cx.update(|cx| novo.read(cx).generation());
        let prompt = prompt_com(cx, handle, "nova-288", true);
        let pedido = Pedido {
            key: "local".into(),
            chave: chave_da_troca(&antiga),
            conn: conn.clone(),
            prompt,
            antiga,
            nova: "nova-288".into(),
        };
        cx.update(|cx| view.update(cx, |w, cx| w.troca_terminou(pedido, Ok(()), cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                conn.read(cx).info.password.as_deref(),
                Some("nova-288"),
                "o destino da troca não recebeu a senha"
            );
            assert_eq!(
                novo.read(cx).info.password.as_deref(),
                Some("segredo-de-teste"),
                "o destino novo recebeu a senha"
            );
            assert_eq!(novo.read(cx).generation(), geracao_novo, "o destino novo reconectou");
            let sessao = view.read(cx).session_passwords.get("local").map(|(_, p)| p.clone());
            assert_ne!(sessao.as_deref(), Some("nova-288"), "a sessão recebeu a senha nova");
        });
        assert_eq!(std::fs::read_to_string(casa.join(".myclirc")).unwrap(), outra_porta, "o arquivo mudou");
        assert!(alerta_aberto(cx, handle), "o aviso devia sair");
        fecha_alerta(cx, handle);
    }

    /// Sucesso com alias: o destino recebe a senha nova, a sessão a guarda e o `~/.myclirc` (que tinha a senha
    /// antiga desta conexão) passa a ter a nova. Sem aviso.
    #[gpui_kit::test]
    fn sucesso_com_alias_troca_destino_sessao_e_arquivo(cx: &mut TestAppContext) {
        let Some(casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::troca_senha::tests::sucesso_com_alias_troca_destino_sessao_e_arquivo",
        ) else {
            return;
        };
        let (handle, view) = janela_de_estado(cx);
        let conn = conexao_ativa(cx, &view);
        let antiga = cx.update(|cx| (*conn.read(cx).info).clone());
        std::fs::write(casa.join(".myclirc"), "[alias_dsn]\nlocal = mysql://test:segredo-de-teste@127.0.0.1:1/demo\n")
            .unwrap();
        let prompt = prompt_com(cx, handle, "nova-288", true);
        let pedido = Pedido {
            key: "local".into(),
            chave: chave_da_troca(&antiga),
            conn: conn.clone(),
            prompt,
            antiga,
            nova: "nova-288".into(),
        };
        cx.update(|cx| view.update(cx, |w, cx| w.troca_terminou(pedido, Ok(()), cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(conn.read(cx).info.password.as_deref(), Some("nova-288"), "o destino não recebeu a senha nova");
            let sessao = view.read(cx).session_passwords.get("local").map(|(_, p)| p.clone());
            assert_eq!(sessao.as_deref(), Some("nova-288"), "a sessão não guardou a senha nova");
        });
        let texto = std::fs::read_to_string(casa.join(".myclirc")).unwrap();
        assert!(texto.contains("nova-288") && !texto.contains("segredo-de-teste"), "o arquivo não trocou a senha");
        assert!(!alerta_aberto(cx, handle), "a troca certa não devia avisar");
    }

    /// Dois destinos do mesmo alias, só um ainda o da troca: só ele recebe a senha nova e reconecta.
    #[gpui_kit::test]
    fn so_o_destino_que_ainda_e_o_da_troca_recebe_a_senha_nova(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let antiga = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:1/demo").unwrap();
        let outra_porta = ConnInfo { port: 2, ..antiga.clone() };
        let (a, b) = cx.update(|cx| {
            (
                cx.new(|cx| Connection::new(antiga.clone(), None, cx)),
                cx.new(|cx| Connection::new(outra_porta, None, cx)),
            )
        });
        cx.update(|cx| {
            view.update(cx, |w, cx| {
                for (banco, conn) in [("a", &a), ("b", &b)] {
                    let sub = cx.observe(conn, |_, _, _| {});
                    w.targets.insert((String::new(), banco.into()), Target { conn: conn.clone(), _sub: sub });
                }
            })
        });
        cx.run_until_parked();
        let geracao_b = cx.update(|cx| b.read(cx).generation());
        let prompt = prompt_com(cx, handle, "nova-288", true);
        let pedido = Pedido {
            key: String::new(),
            chave: chave_da_troca(&antiga),
            conn: a.clone(),
            prompt,
            antiga: antiga.clone(),
            nova: "nova-288".into(),
        };
        cx.update(|cx| view.update(cx, |w, cx| w.troca_terminou(pedido, Ok(()), cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(a.read(cx).info.password.as_deref(), Some("nova-288"), "o destino da troca não recebeu a senha");
            assert_eq!(
                b.read(cx).info.password.as_deref(),
                Some("segredo-de-teste"),
                "o destino editado recebeu a senha"
            );
            assert_eq!(b.read(cx).generation(), geracao_b, "o destino editado reconectou");
            let senha = view.read(cx).session_passwords.get("").map(|(_, p)| p.clone());
            assert_eq!(senha.as_deref(), Some("nova-288"));
            assert!(view.read(cx).troca_em_voo.is_empty(), "a pendência não saiu com a resposta");
        });
    }

    /// Cancelar com a troca em voo: reabrir avisa que ela está em andamento, a troca automática cala, e uma
    /// confirmação nova não envia outra. A resposta (aqui, a porta sem servidor) tira a pendência.
    #[gpui_kit::test]
    fn cancelar_reabrir_e_confirmar_durante_a_espera_manda_uma_so_troca(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let conn = conexao_ativa(cx, &view);
        // sem notificar: a notificação abriria o diálogo automático, e o cancelamento de abaixo viraria um teste
        // de outra coisa. O envio aqui é o do OK do diálogo.
        cx.update(|cx| {
            conn.update(cx, |c, _| c.status = Status::SenhaExpirada("A senha do usuário expirou.".into()));
        });
        let chave = chave_da_troca(&cx.update(|cx| (*conn.read(cx).info).clone()));
        let primeiro = prompt_com(cx, handle, "nova-288", false);
        cx.update(|cx| view.update(cx, |w, cx| w.enviar_troca_senha("local", &conn, &primeiro, cx)));
        assert!(cx.update(|cx| primeiro.read(cx).enviando), "a troca devia ter saído");
        assert!(cx.update(|cx| view.read(cx).troca_em_voo.contains(&chave)));
        // o usuário cancela: o diálogo sai, a troca segue em voo. Não se roda o executor até a resposta: ele
        // a entregaria e a pendência sairia antes da checagem
        cx.update(|cx| primeiro.update(cx, |p, _| p.fechado = true));
        // a troca automática (a cada notificação da conexão) não abre diálogo nem aviso
        cx.update(|cx| view.update(cx, |w, cx| w.ask_troca_senha(conn.clone(), false, cx)));
        assert!(!alerta_aberto(cx, handle), "a troca automática reabriu durante a espera");
        // reabrir pelo botão avisa, e não abre diálogo nem manda outra troca
        cx.update(|cx| view.update(cx, |w, cx| w.ask_troca_senha(conn.clone(), true, cx)));
        assert!(alerta_aberto(cx, handle), "reabrir devia avisar que a troca está em andamento");
        assert!(!cx.update(|cx| view.read(cx).prompting_troca.contains("local")), "reabrir abriu outro diálogo");
        cx.update_window(handle, |_, window, cx| window.close_dialog(cx)).unwrap();
        // confirmar com outro diálogo: o envio sai pela pendência, e o diálogo mostra o motivo
        let segundo = prompt_com(cx, handle, "nova-288", false);
        cx.update(|cx| view.update(cx, |w, cx| w.enviar_troca_senha("local", &conn, &segundo, cx)));
        assert!(!cx.update(|cx| segundo.read(cx).enviando), "a segunda troca saiu com a primeira em voo");
        assert!(cx.update(|cx| segundo.read(cx).erro.is_some()), "a recusa da segunda troca não aparece");
        // a resposta chega (porta sem servidor, então erro): a pendência sai, e o fechado vira aviso
        cx.run_until_parked();
        assert!(!cx.update(|cx| view.read(cx).troca_em_voo.contains(&chave)), "a pendência não saiu com a resposta");
        assert!(alerta_aberto(cx, handle), "o erro de uma troca fechada devia avisar");
        fecha_alerta(cx, handle);
    }

    /// A pendência sai com qualquer resposta: sucesso, queda incerta, recusa e erro (com o diálogo aberto, o erro
    /// volta para ele e a troca pode ser refeita).
    #[gpui_kit::test]
    fn a_pendencia_sai_com_qualquer_resposta(cx: &mut TestAppContext) {
        let (handle, view) = janela_de_estado(cx);
        let antiga = ConnInfo::from_url("mysql://test:segredo-de-teste@127.0.0.1:1/demo").unwrap();
        let chave = chave_da_troca(&antiga);
        let conn = cx.update(|cx| cx.new(|cx| Connection::new(antiga.clone(), None, cx)));
        let respostas: [DbResult<()>; 3] = [
            Ok(()),
            Err(DbError::TrocaSenhaIncerta),
            Err(DbError::TrocaSenha("A senha nova não atende à política.".into())),
        ];
        for (i, resposta) in respostas.into_iter().enumerate() {
            cx.update(|cx| view.update(cx, |w, _| w.troca_em_voo.insert(chave.clone())));
            // o diálogo fica aberto só no último caso: o erro volta para ele
            let aberto = i == 2;
            let prompt = prompt_com(cx, handle, "nova-288", !aberto);
            let pedido = Pedido {
                key: String::new(),
                chave: chave.clone(),
                conn: conn.clone(),
                prompt: prompt.clone(),
                antiga: antiga.clone(),
                nova: "nova-288".into(),
            };
            cx.update(|cx| view.update(cx, |w, cx| w.troca_terminou(pedido, resposta, cx)));
            cx.run_until_parked();
            assert!(!cx.update(|cx| view.read(cx).troca_em_voo.contains(&chave)), "resposta {i}: pendência ficou");
            if aberto {
                cx.update(|cx| {
                    let p = prompt.read(cx);
                    assert!(p.erro.is_some() && !p.enviando, "o erro não voltou para o diálogo aberto");
                });
            }
            if alerta_aberto(cx, handle) {
                fecha_alerta(cx, handle);
            }
        }
    }
}
