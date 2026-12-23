//! Senhas no cofre do sistema (#22): Secret Service/libsecret no Linux, Keychain no macOS e
//! Credential Manager no Windows. O acesso ao cofre fica na interface (a API de credenciais do
//! GPUI, sem dependência nova); aqui só as regras: a chave de cada conexão, quem é o dono da senha
//! e o que sai do `~/.myclirc`.
//!
//! No `~/.myclirc` a conexão fica sem senha (`usuário@host`), o formato que o mycli entende e que
//! o faz pedir a senha. A v2 procura a senha no cofre antes de perguntar.
use crate::{ConnInfo, SavedConnection};

/// Chave da conexão no cofre (o "servidor"/"alvo" da credencial).
pub fn key(alias: &str) -> String {
    format!("my-gui://{alias}")
}

/// Chave da frase de uma chave SSH no cofre (#29). Outro prefixo: um alias `ssh/…` não colide com ela.
pub fn frase_key(destino: &str) -> String {
    format!("my-gui-ssh://{destino}")
}

/// A frase lida do cofre, se é deste destino SSH (o dono guardado é o próprio destino) e é texto.
pub fn frase_accept(destino: &str, stored_account: &str, stored: Vec<u8>) -> Option<String> {
    (stored_account == destino).then(|| String::from_utf8(stored).ok()).flatten().filter(|p| !p.is_empty())
}

/// Dono da senha guardada: `usuário@host:porta`. Uma senha guardada para outro usuário ou servidor
/// não vale (a conexão foi editada por fora, no `~/.myclirc`).
pub fn account(info: &ConnInfo) -> String {
    format!("{}@{}:{}", info.user, info.host, info.port)
}

/// A senha que vai para o cofre: só senha não vazia. Senha vazia (`root:@`) não é segredo e fica
/// no arquivo, para não virar "perguntar ao conectar".
pub fn secret(info: &ConnInfo) -> Option<&str> {
    info.password.as_deref().filter(|p| !p.is_empty())
}

/// Os dados que ficam no `~/.myclirc` quando a senha está no cofre.
pub fn without_secret(info: &ConnInfo) -> ConnInfo {
    match secret(info) {
        Some(_) => ConnInfo { password: None, ..info.clone() },
        None => info.clone(),
    }
}

/// A senha lida do cofre, se ela é desta conexão (mesmo dono) e é texto.
pub fn accept(info: &ConnInfo, stored_account: &str, stored: Vec<u8>) -> Option<String> {
    (stored_account == account(info)).then(|| String::from_utf8(stored).ok()).flatten().filter(|p| !p.is_empty())
}

/// Conexões com senha em texto puro no `~/.myclirc` (as que "Mover senhas para o cofre" leva).
pub fn plain(saved: &[SavedConnection]) -> Vec<&SavedConnection> {
    saved.iter().filter(|s| secret(&s.info).is_some()).collect()
}

/// O que se sabe da senha guardada no cofre quando o formulário "Editar" abre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    /// Conexão nova, ou a senha está no arquivo: o cofre não foi consultado.
    NotNeeded,
    /// A leitura ainda não voltou.
    Loading,
    /// Achou a senha (e ela já é a senha atual do formulário).
    Found,
    /// O cofre respondeu: não há senha desta conexão.
    Missing,
    /// O cofre não respondeu (trancado, prompt cancelado, Secret Service fora): pode haver uma
    /// senha lá que não deu para ler.
    Failed,
}

/// O que "Salvar" faz com o cofre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnSave {
    /// Grava a senha (nova, a lida do cofre ou a que estava no arquivo).
    Write,
    /// Tira a senha do cofre: o usuário escolheu "perguntar ao conectar" ou senha vazia.
    Forget,
    /// Não mexe no cofre e o arquivo fica `usuário@host`: há (talvez) uma senha lá que não deu
    /// para ler, e o usuário não pediu para trocá-la nem para apagá-la.
    Keep,
}

/// Decide o que "Salvar" faz com o cofre. `info` é o resultado do formulário; `typed`, se o usuário
/// digitou uma senha; `ask_chosen`, se ele mesmo marcou "perguntar ao conectar". Sem ter lido o
/// cofre (falhou ou ainda não voltou), só uma escolha explícita apaga a senha guardada.
pub fn on_save(info: &ConnInfo, lookup: Lookup, typed: bool, ask_chosen: bool) -> OnSave {
    if secret(info).is_some() {
        OnSave::Write
    } else if matches!(lookup, Lookup::Failed | Lookup::Loading) && !typed && !ask_chosen {
        OnSave::Keep
    } else {
        OnSave::Forget
    }
}

/// Gravação do formulário: ocupa o nome antes de qualquer alteração no cofre.
/// A senha que já estava no arquivo fica nele até o cofre aceitar a substituta.
pub struct Gravacao {
    pub nome: String,
    pub info: ConnInfo,
    pub acao: OnSave,
    caminho: std::path::PathBuf,
    arquivo: ConnInfo,
}

impl Gravacao {
    pub fn iniciar(
        caminho: &std::path::Path,
        antigo: Option<&str>,
        nome: String,
        info: ConnInfo,
        acao: OnSave,
    ) -> std::io::Result<Self> {
        let mut arquivo = without_secret(&info);
        if acao == OnSave::Write {
            // Não confundir a senha lida do cofre pelo formulário com uma senha no arquivo.
            let texto = match std::fs::read_to_string(caminho) {
                Ok(texto) => texto,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e),
            };
            arquivo.password = crate::saved::parse(&texto)
                .into_iter()
                .find(|s| Some(s.alias.as_str()) == antigo)
                .and_then(|s| s.info.password);
        }
        crate::saved::save(caminho, antigo, &nome, &arquivo)?;
        Ok(Self { nome, info, acao, caminho: caminho.into(), arquivo })
    }

    /// Sem cofre, guarda a senha no arquivo. Falhar mantém a reserva para tentar de novo.
    pub fn concluir(&self, no_cofre: bool) -> std::io::Result<()> {
        let final_ = if no_cofre { without_secret(&self.info) } else { self.info.clone() };
        if final_ != self.arquivo {
            crate::saved::save(&self.caminho, Some(&self.nome), &self.nome, &final_)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(url: &str) -> ConnInfo {
        ConnInfo::from_url(url).unwrap()
    }

    #[test]
    fn sem_senha_no_arquivo_nao_precisa_regravar_apos_cofre() {
        for acao in [OnSave::Write, OnSave::Keep, OnSave::Forget] {
            let pasta = tempfile::tempdir().unwrap();
            let caminho = pasta.path().join("myclirc");
            let dados = if acao == OnSave::Write { info("mysql://u:nova@h/") } else { info("mysql://u@h/") };
            let g = Gravacao::iniciar(&caminho, None, "nova".into(), dados, acao).unwrap();
            std::fs::create_dir(pasta.path().join("myclirc.tmp")).unwrap();
            g.concluir(acao == OnSave::Write).unwrap();
            assert_eq!(crate::saved::load(&caminho)[0].info.password, None);
        }
    }

    #[test]
    fn nome_ocupado_depois_da_checagem_nao_toca_no_cofre() {
        let pasta = tempfile::tempdir().unwrap();
        let caminho = pasta.path().join("myclirc");
        assert!(crate::saved::read_taken_aliases(&caminho).unwrap().is_empty());
        std::fs::write(&caminho, "[alias_dsn]\nnovo = http://sintetico\n").unwrap();
        let mut cofre = "original".to_string();
        let resultado = Gravacao::iniciar(&caminho, None, "novo".into(), info("mysql://u:nova@h/"), OnSave::Write)
            .and_then(|g| {
                cofre = g.info.password.clone().unwrap();
                g.concluir(true)
            });
        assert_eq!(resultado.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(cofre, "original");
        assert_eq!(std::fs::read_to_string(&caminho).unwrap(), "[alias_dsn]\nnovo = http://sintetico\n");
    }

    #[test]
    fn falha_inicial_do_arquivo_nao_toca_no_cofre() {
        for (antigo, nome) in [(None, "nova"), (Some("antiga"), "antiga"), (Some("antiga"), "nova")] {
            let pasta = tempfile::tempdir().unwrap();
            let caminho = pasta.path().join("myclirc");
            let original = "[alias_dsn]\nantiga = mysql://u:anterior@h/\n";
            std::fs::write(&caminho, original).unwrap();
            std::fs::create_dir(pasta.path().join("myclirc.tmp")).unwrap();
            let mut cofre = "original".to_string();
            let resultado = Gravacao::iniciar(&caminho, antigo, nome.into(), info("mysql://u:nova@h/"), OnSave::Write)
                .and_then(|g| {
                    cofre = g.info.password.clone().unwrap();
                    g.concluir(true)
                });
            assert!(resultado.is_err());
            assert_eq!(cofre, "original");
            assert_eq!(std::fs::read_to_string(&caminho).unwrap(), original);
        }
    }

    #[test]
    fn falha_do_cofre_guarda_senha_no_arquivo() {
        for (antigo, nome) in [(None, "nova"), (Some("antiga"), "antiga"), (Some("antiga"), "nova")] {
            let pasta = tempfile::tempdir().unwrap();
            let caminho = pasta.path().join("myclirc");
            std::fs::write(&caminho, "[alias_dsn]\nantiga = mysql://u:anterior@h/\n").unwrap();
            let nova = info("mysql://u:nova@h/");
            let g = Gravacao::iniciar(&caminho, antigo, nome.into(), nova.clone(), OnSave::Write).unwrap();
            g.concluir(false).unwrap();
            assert!(crate::saved::load(&caminho).contains(&SavedConnection { alias: nome.into(), info: nova }));
        }
    }

    #[test]
    fn falha_do_fallback_preserva_senha_e_permite_repetir() {
        for (antigo, nome) in [(None, "nova"), (Some("antiga"), "antiga"), (Some("antiga"), "nova")] {
            let pasta = tempfile::tempdir().unwrap();
            let caminho = pasta.path().join("myclirc");
            std::fs::write(&caminho, "[alias_dsn]\nantiga = mysql://u:anterior@h/\n").unwrap();
            let nova = info("mysql://u:nova@h/");
            let g = Gravacao::iniciar(&caminho, antigo, nome.into(), nova.clone(), OnSave::Write).unwrap();
            let bloqueio = pasta.path().join("myclirc.tmp");
            std::fs::create_dir(&bloqueio).unwrap();
            assert!(g.concluir(false).is_err());
            assert_eq!(g.info, nova);
            let reserva = crate::saved::load(&caminho).into_iter().find(|s| s.alias == nome).unwrap();
            assert_eq!(reserva.info.password.as_deref(), antigo.map(|_| "anterior"));
            std::fs::remove_dir(&bloqueio).unwrap();
            let repetida =
                Gravacao::iniciar(&caminho, Some(&g.nome), nome.into(), nova.clone(), OnSave::Write).unwrap();
            repetida.concluir(false).unwrap();
            assert!(crate::saved::load(&caminho).contains(&SavedConnection { alias: nome.into(), info: nova }));
        }
    }

    #[test]
    fn cofre_aceitou_tira_senha_antiga_do_arquivo() {
        let pasta = tempfile::tempdir().unwrap();
        let caminho = pasta.path().join("myclirc");
        std::fs::write(&caminho, "[alias_dsn]\nantiga = mysql://u:anterior@h/\n").unwrap();
        let g = Gravacao::iniciar(&caminho, Some("antiga"), "nova".into(), info("mysql://u:nova@h/"), OnSave::Write)
            .unwrap();
        let bloqueio = pasta.path().join("myclirc.tmp");
        std::fs::create_dir(&bloqueio).unwrap();
        assert!(g.concluir(true).is_err());
        assert_eq!(crate::saved::load(&caminho)[0].info.password.as_deref(), Some("anterior"));
        std::fs::remove_dir(&bloqueio).unwrap();
        g.concluir(true).unwrap();
        assert_eq!(crate::saved::load(&caminho)[0].info.password, None);
    }

    #[test]
    fn chave_e_dono() {
        assert_eq!(key("prod"), "my-gui://prod");
        assert_eq!(account(&info("mysql://app:x@db:3307/vendas")), "app@db:3307");
    }

    #[test]
    fn frase_da_chave_ssh_tem_chave_propria_e_dono_proprio() {
        assert_eq!(frase_key("bastion-prod"), "my-gui-ssh://bastion-prod");
        assert_ne!(frase_key("ssh/x"), key("ssh/x"));
        assert_eq!(frase_accept("bastion", "bastion", b"frase-sintetica".to_vec()).as_deref(), Some("frase-sintetica"));
        assert_eq!(frase_accept("bastion", "outro", b"frase-sintetica".to_vec()), None);
        assert_eq!(frase_accept("bastion", "bastion", vec![]), None);
        assert_eq!(frase_accept("bastion", "bastion", vec![0xff]), None);
    }

    #[test]
    fn so_senha_nao_vazia_vai_para_o_cofre() {
        let com = info("mysql://root:s%40nha@h:3306/db?ssl=true");
        assert_eq!(secret(&com), Some("s@nha"));
        let fica = without_secret(&com);
        assert_eq!(fica.password, None);
        assert_eq!(fica.to_url(), "mysql://root@h:3306/db?ssl=true");
        assert!(!fica.to_url().contains("s%40nha"));
        // senha vazia e "perguntar ao conectar" ficam como estão
        let vazia = info("mysql://root:@h/");
        assert_eq!((secret(&vazia), without_secret(&vazia).password.as_deref()), (None, Some("")));
        let perguntar = info("mysql://root@h/");
        assert_eq!(without_secret(&perguntar), perguntar);
    }

    #[test]
    fn senha_do_cofre_so_vale_para_o_mesmo_dono() {
        let i = info("mysql://root@h:3306/");
        assert_eq!(accept(&i, "root@h:3306", b"segredo".to_vec()).as_deref(), Some("segredo"));
        for other in ["app@h:3306", "root@x:3306", "root@h:3307"] {
            assert_eq!(accept(&i, other, b"segredo".to_vec()), None, "{other}");
        }
        assert_eq!(accept(&i, "root@h:3306", vec![0xff, 0xfe]), None);
        assert_eq!(accept(&i, "root@h:3306", vec![]), None);
    }

    #[test]
    fn plain_lista_so_as_com_senha_no_arquivo() {
        let saved = crate::saved::parse(
            "[alias_dsn]\na = mysql://u:p@h/\nb = mysql://u@h/\nc = mysql://u:@h/\nd = mysql://u:q%23@h/\n",
        );
        assert_eq!(plain(&saved).iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["a", "d"]);
    }

    #[test]
    fn leitura_do_cofre_falhou_e_salvar_nao_apaga() {
        // editar uma conexão `usuário@host` com o cofre trancado: o formulário abre com
        // "perguntar ao conectar" marcado (não deu para saber da senha) e o usuário só salva
        let perguntar = info("mysql://root@h/");
        assert_eq!(on_save(&perguntar, Lookup::Failed, false, false), OnSave::Keep);
        assert_eq!(on_save(&perguntar, Lookup::Loading, false, false), OnSave::Keep);
        // desmarcou "perguntar" e deixou a senha em branco (= manter): também não apaga
        let vazia = info("mysql://root:@h/");
        assert_eq!(on_save(&vazia, Lookup::Failed, false, false), OnSave::Keep);
        // escolha explícita: marcou "perguntar ao conectar" ou digitou outra senha
        assert_eq!(on_save(&perguntar, Lookup::Failed, false, true), OnSave::Forget);
        assert_eq!(on_save(&info("mysql://root:nova@h/"), Lookup::Failed, true, false), OnSave::Write);
        // cofre lido: sem senha a guardar, tira a que houver; com senha, grava
        assert_eq!(on_save(&perguntar, Lookup::Missing, false, false), OnSave::Forget);
        assert_eq!(on_save(&perguntar, Lookup::Found, false, true), OnSave::Forget);
        assert_eq!(on_save(&vazia, Lookup::NotNeeded, false, false), OnSave::Forget);
        assert_eq!(on_save(&info("mysql://root:x@h/"), Lookup::Found, false, false), OnSave::Write);
    }
}
