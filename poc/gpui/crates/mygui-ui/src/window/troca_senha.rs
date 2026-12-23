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

/// Troca a senha no `~/.myclirc` só se a linha do alias é desta conexão (mesmo dono) e ainda tem a senha
/// antiga. A escrita é a atômica do `saved::save`; sem senha no arquivo, nada é gravado.
fn troca_no_arquivo(caminho: &Path, alias: &str, antiga: &ConnInfo, nova: &str) -> io::Result<NoArquivo> {
    let texto = match std::fs::read_to_string(caminho) {
        Ok(texto) => texto,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let Some(entrada) = saved::parse(&texto).into_iter().find(|s| s.alias == alias) else {
        return Ok(NoArquivo::NaoGuardada);
    };
    if vault::account(&entrada.info) != vault::account(antiga) {
        return Ok(NoArquivo::Outra);
    }
    let antiga_senha = antiga.password.as_deref().unwrap_or_default();
    match entrada.info.password.as_deref() {
        Some(senha) if senha == antiga_senha => {
            let info = ConnInfo { password: Some(nova.into()), ..entrada.info };
            saved::save(caminho, Some(alias), alias, &info)?;
            Ok(NoArquivo::Trocada)
        }
        Some(senha) if !senha.is_empty() => Ok(NoArquivo::Outra),
        _ => Ok(NoArquivo::NaoGuardada),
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

/// Uma troca em voo: de qual conexão e alias é, o diálogo que espera o resultado e as senhas antes e depois.
struct Pedido {
    key: String,
    conn: Entity<Connection>,
    prompt: Entity<TrocaSenhaPrompt>,
    antiga: ConnInfo,
    nova: String,
}

const AVISO_OUTRA: &str =
    "A senha já mudou no servidor, mas a guardada no ~/.myclirc não é a que estava em uso: não a alterei.";

const AVISO_SENHA_ATUAL_RECUSADA: &str =
    "A senha atual já não entrou: ela pode ter sido trocada antes. Informe a senha de novo.";

impl MainWindow {
    /// Abre o diálogo de troca para `conn`, se ela espera a troca. `force` refaz um pedido que foi fechado.
    pub(crate) fn ask_troca_senha(&mut self, conn: Entity<Connection>, force: bool, cx: &mut Context<Self>) {
        let c = conn.read(cx);
        if !c.status.needs_troca_senha() {
            return;
        }
        let key = c.alias.clone().unwrap_or_default();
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
        let antiga = (*conn.read(cx).info).clone();
        let troca = {
            let (antiga, nova) = (antiga.clone(), nova.clone());
            cx.background_spawn(async move { troca_senha::trocar_senha(&antiga, &nova) })
        };
        let pedido = Pedido { key: key.to_string(), conn: conn.clone(), prompt: prompt.clone(), antiga, nova };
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
        let fechado = pedido.prompt.read(cx).fechado;
        match resultado {
            Ok(()) => {
                self.fecha_dialogo_troca(&pedido.key, fechado, cx);
                self.senha_trocada(&pedido.key, &pedido.conn, &pedido.antiga, &pedido.nova, cx);
            }
            Err(e) if e.is_access_denied() => {
                self.fecha_dialogo_troca(&pedido.key, fechado, cx);
                self.avisar_troca(AVISO_SENHA_ATUAL_RECUSADA, cx);
                pedido.conn.update(cx, |c, cx| c.reload(cx));
            }
            Err(e @ DbError::TrocaSenhaIncerta) => {
                self.fecha_dialogo_troca(&pedido.key, fechado, cx);
                let aviso = format!("{e}\n\nA senha guardada não foi alterada: se a nova valer, atualize-a.");
                self.avisar_troca(&aviso, cx);
                pedido.conn.update(cx, |c, cx| c.reload(cx));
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
        self.prompting_troca.remove(key);
        if !fechado {
            _ = self.handle.update(cx, |_, window, cx| window.close_dialog(cx));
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

    /// Depois do OK do servidor: a senha nova vale na sessão e reconecta os destinos da conexão; depois, a
    /// senha guardada (cofre ou `~/.myclirc`) é trocada, se ela estava guardada. Sem alias (DSN), só a sessão.
    fn senha_trocada(
        &mut self,
        key: &str,
        conn: &Entity<Connection>,
        antiga: &ConnInfo,
        nova: &str,
        cx: &mut Context<Self>,
    ) {
        let nova_info = ConnInfo { password: Some(nova.into()), ..antiga.clone() };
        self.session_passwords.insert(key.to_string(), (identity(&nova_info), nova.to_string()));
        let mut conexoes: Vec<Entity<Connection>> =
            self.targets.iter().filter(|(k, _)| k.0 == key).map(|(_, t)| t.conn.clone()).collect();
        if !conexoes.iter().any(|c| c.entity_id() == conn.entity_id()) {
            conexoes.push(conn.clone());
        }
        for c in conexoes {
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
        let alias = key.to_string();
        let no_arquivo = match saved::myclirc_path() {
            Some(caminho) => troca_no_arquivo(&caminho, &alias, antiga, nova),
            None => Ok(NoArquivo::NaoGuardada),
        };
        match no_arquivo {
            Ok(NoArquivo::Trocada) => self.saved_changed(cx),
            Ok(NoArquivo::NaoGuardada) => self.trocar_no_cofre(alias, antiga.password.clone(), nova_info, cx),
            Ok(NoArquivo::Outra) => self.avisar_troca(AVISO_OUTRA, cx),
            Err(e) => self.avisar_troca(&aviso_arquivo(&e), cx),
        }
    }

    /// Troca a senha no cofre, só se ele tem a senha antiga desta conexão. Sem senha guardada, não grava.
    fn trocar_no_cofre(&mut self, alias: String, antiga: Option<String>, nova_info: ConnInfo, cx: &mut Context<Self>) {
        let antiga = antiga.unwrap_or_default();
        let lida = read_secret(&alias, nova_info.clone(), cx);
        cx.spawn(async move |this, cx| match lida.await {
            Ok(Some(guardada)) if guardada == antiga => {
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
    use super::*;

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
        for aviso in [aviso_cofre("cofre trancado"), aviso_leitura_cofre("sem Secret Service"), AVISO_OUTRA.into()] {
            assert!(aviso.contains("já mudou no servidor"), "{aviso}");
            assert!(!aviso.contains("antiga-288") && !aviso.contains("nova-288"), "{aviso}");
        }
    }
}
