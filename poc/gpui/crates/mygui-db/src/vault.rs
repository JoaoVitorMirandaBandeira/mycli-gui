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

#[cfg(test)]
mod tests {
    use super::*;

    fn info(url: &str) -> ConnInfo {
        ConnInfo::from_url(url).unwrap()
    }

    #[test]
    fn chave_e_dono() {
        assert_eq!(key("prod"), "my-gui://prod");
        assert_eq!(account(&info("mysql://app:x@db:3307/vendas")), "app@db:3307");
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
}
