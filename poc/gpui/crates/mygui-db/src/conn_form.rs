//! Os campos do formulário "Nova conexão / Editar conexão" e as regras de validação (as da v1:
//! nome, host e porta), sem depender da interface.
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::{ConnInfo, SavedConnection, SslMode, saved};

fn path_text(path: &Option<PathBuf>) -> String {
    path.as_deref().map(Path::to_string_lossy).unwrap_or_default().into_owned()
}

/// O que o usuário digitou. Tudo texto, como nos campos.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnDraft {
    pub name: String,
    pub host: String,
    pub port: String,
    pub user: String,
    pub password: String,
    /// Não guardar a senha: o app pergunta ao conectar (`ConnInfo.password = None`).
    pub ask_password: bool,
    /// Modo TLS (`--ssl-mode` do MySQL/mycli, #23).
    pub ssl_mode: SslMode,
    /// Caminhos opcionais (texto do campo; em branco = não usar): CA para validar o servidor,
    /// certificado e chave do cliente (mTLS).
    pub ssl_ca: String,
    pub ssl_cert: String,
    pub ssl_key: String,
    /// Túnel SSH (#29): host do `~/.ssh/config` ou `usuário@bastion`; em branco = direto.
    pub ssh_host: String,
    /// Permite buscar a chave pública RSA do servidor sem TLS (`sha256_password`).
    pub allow_public_key_retrieval: bool,
    /// Caminho opcional da chave pública RSA do servidor (`.pem`).
    pub server_key_path: String,
}

impl ConnDraft {
    /// Conexão nova: porta 3306, usuário vazio e PREFERRED (criptografa quando o servidor tem
    /// TLS, sem quebrar o que não tem; #174). Na URL sem `ssl`, o padrão segue DISABLED como no mycli.
    pub fn new() -> Self {
        ConnDraft { port: "3306".into(), ssl_mode: SslMode::Preferred, ..Self::default() }
    }

    /// Editar: os dados da conexão salva. A senha fica em branco, e em branco significa "manter".
    pub fn from_saved(saved: &SavedConnection) -> Self {
        ConnDraft {
            name: saved.alias.clone(),
            host: saved.info.host.clone(),
            port: saved.info.port.to_string(),
            user: saved.info.user.clone(),
            password: String::new(),
            ask_password: saved.info.password.is_none(),
            ssl_mode: saved.info.ssl_mode,
            ssl_ca: path_text(&saved.info.ssl_ca),
            ssl_cert: path_text(&saved.info.ssl_cert),
            ssl_key: path_text(&saved.info.ssl_key),
            ssh_host: saved.info.ssh_host.clone().unwrap_or_default(),
            allow_public_key_retrieval: saved.info.allow_public_key_retrieval,
            server_key_path: path_text(&saved.info.server_key_path),
        }
    }

    /// Os dados de conexão, sem olhar o nome (serve para "Testar"). Ao editar, `base` é a conexão
    /// salva: senha em branco mantém a atual e o banco fica como estava. Sem TLS (`Disabled`), os
    /// caminhos de CA/certificado/chave são descartados.
    pub fn conn_info(&self, base: Option<&ConnInfo>) -> Result<ConnInfo, String> {
        let host = self.host.trim();
        if host.is_empty() || host.contains(|c: char| c.is_whitespace() || c == '/' || c == '@') {
            return Err("Host inválido".into());
        }
        let port = match self.port.trim() {
            "" => 3306,
            p => p.parse::<u16>().ok().filter(|&p| p > 0).ok_or("Porta inválida")?,
        };
        // "perguntar ao conectar" vence; em branco ao editar mantém a senha atual; em branco numa
        // conexão nova é senha vazia de propósito (como `root` sem senha no MySQL local)
        let password = if self.ask_password {
            None
        } else if self.password.is_empty() {
            match base {
                Some(b) => b.password.clone().or_else(|| Some(String::new())),
                None => Some(String::new()),
            }
        } else {
            Some(self.password.clone())
        };
        let tls = self.ssl_mode != SslMode::Disabled;
        let path = |t: &str| Some(t.trim()).filter(|t| tls && !t.is_empty()).map(PathBuf::from);
        let (ssl_ca, ssl_cert, ssl_key) = (path(&self.ssl_ca), path(&self.ssl_cert), path(&self.ssl_key));
        if ssl_cert.is_some() != ssl_key.is_some() {
            return Err("Certificado e chave do cliente precisam ser informados juntos".into());
        }
        let ssh_host = Some(self.ssh_host.trim()).filter(|s| !s.is_empty()).map(str::to_string);
        if ssh_host.as_deref().is_some_and(|s| !crate::tunnel::valid_dest(s)) {
            return Err("Host SSH inválido".into());
        }
        let allow_rsa = !self.ssl_mode.requires_tls();
        let allow_public_key_retrieval = allow_rsa && self.allow_public_key_retrieval;
        let server_key_path =
            Some(self.server_key_path.trim()).filter(|t| allow_rsa && !t.is_empty()).map(PathBuf::from);
        let info = ConnInfo {
            host: host.to_string(),
            port,
            user: self.user.clone(),
            password,
            db: base.and_then(|b| b.db.clone()),
            ssl_mode: self.ssl_mode,
            ssl_ca,
            ssl_cert,
            ssl_key,
            ssh_host,
            allow_public_key_retrieval,
            server_key_path,
        };
        Ok(info)
    }

    /// Valida tudo para salvar: devolve o nome e os dados. `editing` é o nome da conexão que está
    /// sendo editada (pode manter o nome); `taken` são os nomes ocupados no `~/.myclirc`, legíveis
    /// ou não (`saved::read_taken_aliases`).
    pub fn validate(
        &self,
        base: Option<&ConnInfo>,
        taken: &HashSet<String>,
        editing: Option<&str>,
    ) -> Result<(String, ConnInfo), String> {
        let name = self.name.trim();
        if !saved::valid_alias(name) {
            return Err("Nome inválido: use só letras, números, _ . -".into());
        }
        if editing != Some(name) && taken.contains(name) {
            return Err(saved::ja_existe(name));
        }
        Ok((name.to_string(), self.conn_info(base)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> ConnDraft {
        ConnDraft {
            name: "local".into(),
            host: "127.0.0.1".into(),
            port: "3398".into(),
            user: "root".into(),
            password: "demo".into(),
            ask_password: false,
            ..ConnDraft::default()
        }
    }

    #[test]
    fn conexao_nova() {
        let (name, info) = draft().validate(None, &HashSet::new(), None).unwrap();
        assert_eq!(name, "local");
        assert_eq!(
            (info.host.as_str(), info.port, info.user.as_str(), info.password.as_deref()),
            ("127.0.0.1", 3398, "root", Some("demo"))
        );
        assert_eq!(info.ssl_mode, SslMode::Disabled);
        assert_eq!(info.db, None);
        assert_eq!(info.to_url(), "mysql://root:demo@127.0.0.1:3398/?ssl=false");
        // o formulário de conexão nova já abre tentando TLS (#174)
        assert_eq!(ConnDraft::new().ssl_mode, SslMode::Preferred);
        assert_eq!((ConnDraft::new().port.as_str(), ConnDraft::new().user.as_str()), ("3306", ""));
    }

    #[test]
    fn nome_invalido_ou_repetido() {
        for bad in ["", "  ", "a b", "a=b", "a/b", "ã"] {
            assert!(
                ConnDraft { name: bad.into(), ..draft() }.validate(None, &HashSet::new(), None).is_err(),
                "{bad:?}"
            );
        }
        let taken: HashSet<String> = ["local".to_string()].into();
        assert!(draft().validate(None, &taken, None).unwrap_err().contains("Já existe"));
        // editar a própria conexão pode manter o nome; renomear para outra existente, não
        assert!(draft().validate(None, &taken, Some("local")).is_ok());
        assert!(draft().validate(None, &taken, Some("outra")).is_err());
        // nome que o app não lê (linha ilegível no arquivo) conta como existente, igual
        let ilegivel: HashSet<String> = saved::taken_aliases("[alias_dsn]\nlocal = http://x\n");
        let err = draft().validate(None, &ilegivel, None).unwrap_err();
        assert_eq!(err, saved::ja_existe("local"));
        assert!(ConnDraft { name: "outra".into(), ..draft() }.validate(None, &ilegivel, None).is_ok());
    }

    #[test]
    fn host_e_porta() {
        for bad in ["", " ", "a b", "h/x", "u@h"] {
            assert!(ConnDraft { host: bad.into(), ..draft() }.conn_info(None).is_err(), "{bad:?}");
        }
        assert!(ConnDraft { host: "::1".into(), ..draft() }.conn_info(None).is_ok());
        for bad in ["0", "65536", "-1", "abc", "33 06"] {
            assert!(ConnDraft { port: bad.into(), ..draft() }.conn_info(None).is_err(), "{bad:?}");
        }
        assert_eq!(ConnDraft { port: "".into(), ..draft() }.conn_info(None).unwrap().port, 3306);
        assert_eq!(ConnDraft { host: " h ".into(), ..draft() }.conn_info(None).unwrap().host, "h");
    }

    #[test]
    fn editar_mantem_senha_banco_e_tls_avancado() {
        let base =
            ConnInfo::from_url("mysql://root:segredo@h:3306/vendas?ssl_mode=verify-ca&ssl_ca=%2Fetc%2Fca.pem").unwrap();
        let from = ConnDraft::from_saved(&SavedConnection { alias: "p".into(), info: base.clone() });
        assert_eq!(from.ssl_mode, SslMode::VerifyCa);
        assert_eq!(from.ssl_ca, "/etc/ca.pem");
        assert!(from.password.is_empty());
        // só o host muda: tudo mais continua
        let info = ConnDraft { host: "novo".into(), ..from.clone() }.conn_info(Some(&base)).unwrap();
        assert_eq!(info.password.as_deref(), Some("segredo"));
        assert_eq!(info.db.as_deref(), Some("vendas"));
        assert_eq!(info.ssl_mode, SslMode::VerifyCa);
        assert_eq!(info.ssl_ca, base.ssl_ca);
        // senha digitada troca a atual
        let info = ConnDraft { password: "nova".into(), ..from.clone() }.conn_info(Some(&base)).unwrap();
        assert_eq!(info.password.as_deref(), Some("nova"));
        // "perguntar ao conectar" apaga a senha guardada; em branco numa conexão nova é senha vazia
        let asking = ConnDraft { ask_password: true, ..from.clone() }.conn_info(Some(&base)).unwrap();
        assert_eq!(asking.password, None);
        assert_eq!(asking.to_url(), "mysql://root@h:3306/vendas?ssl=true&ssl_mode=verify-ca&ssl_ca=%2Fetc%2Fca.pem");
        let empty = ConnDraft { password: String::new(), ..draft() }.conn_info(None).unwrap();
        assert_eq!(empty.password.as_deref(), Some(""));
        assert_eq!(empty.to_url(), "mysql://root:@127.0.0.1:3398/?ssl=false");
        assert!(ConnDraft::from_saved(&SavedConnection { alias: "a".into(), info: asking }).ask_password);
        // desligar o TLS limpa os caminhos
        let info = ConnDraft { ssl_mode: SslMode::Disabled, ..from.clone() }.conn_info(Some(&base)).unwrap();
        assert_eq!((info.ssl_mode, info.ssl_ca.clone()), (SslMode::Disabled, None));
        assert_eq!(info.to_url(), "mysql://root:segredo@h:3306/vendas?ssl=false");
    }

    #[test]
    fn tunel_ssh() {
        let info = ConnDraft { ssh_host: " bastion-prod ".into(), ..draft() }.conn_info(None).unwrap();
        assert_eq!(info.ssh_host.as_deref(), Some("bastion-prod"));
        assert_eq!(info.to_url(), "mysql://root:demo@127.0.0.1:3398/?ssl=false&ssh_host=bastion-prod");
        assert_eq!(info.label(), "root@127.0.0.1:3398 via bastion-prod");
        let back = ConnDraft::from_saved(&SavedConnection { alias: "p".into(), info });
        assert_eq!(back.ssh_host, "bastion-prod");
        assert_eq!(ConnDraft { ssh_host: "  ".into(), ..draft() }.conn_info(None).unwrap().ssh_host, None);
        for bad in ["-oProxyCommand=x", "a b"] {
            assert!(ConnDraft { ssh_host: bad.into(), ..draft() }.conn_info(None).is_err(), "{bad}");
        }
    }

    #[test]
    fn modos_tls_e_mtls() {
        let url = |d: ConnDraft| d.conn_info(None).unwrap().to_url();
        let base = "mysql://root:demo@127.0.0.1:3398/";
        // `?ssl=true` continua sendo o modo REQUIRED simples (o que o mycli entende)
        assert_eq!(url(ConnDraft { ssl_mode: SslMode::Required, ..draft() }), format!("{base}?ssl=true"));
        for mode in SslMode::ALL {
            let info = ConnDraft { ssl_mode: mode, ssl_ca: " /ca.pem ".into(), ..draft() }.conn_info(None).unwrap();
            let back = ConnInfo::from_url(&info.to_url()).unwrap();
            assert_eq!(back.ssl_mode, mode, "{mode:?}");
            let ca = (mode != SslMode::Disabled).then(|| PathBuf::from("/ca.pem"));
            assert_eq!(back.ssl_ca, ca, "{mode:?}");
        }
        let mtls = ConnDraft {
            ssl_mode: SslMode::VerifyIdentity,
            ssl_cert: "/c.pem".into(),
            ssl_key: "/k.pem".into(),
            ..draft()
        };
        assert_eq!(
            url(mtls.clone()),
            format!("{base}?ssl=true&ssl_mode=verify-identity&ssl_cert=%2Fc.pem&ssl_key=%2Fk.pem")
        );
        let err = ConnDraft { ssl_key: " ".into(), ..mtls }.conn_info(None).unwrap_err();
        assert!(err.contains("juntos"), "{err}");
    }

    #[test]
    fn chave_publica_rsa_preservada_sem_tls_obrigatorio_e_zerada_com_tls_obrigatorio() {
        for mode in [SslMode::Disabled, SslMode::Preferred] {
            let d = ConnDraft {
                ssl_mode: mode,
                allow_public_key_retrieval: true,
                server_key_path: " /etc/mysql/pub.pem ".into(),
                ..draft()
            };
            let info = d.conn_info(None).unwrap();
            assert!(info.allow_public_key_retrieval, "{mode:?}");
            assert_eq!(info.server_key_path, Some(PathBuf::from("/etc/mysql/pub.pem")), "{mode:?}");
            let back = ConnDraft::from_saved(&SavedConnection { alias: "p".into(), info });
            assert!(back.allow_public_key_retrieval);
            assert_eq!(back.server_key_path, "/etc/mysql/pub.pem");
        }
        for mode in [SslMode::Required, SslMode::VerifyCa, SslMode::VerifyIdentity] {
            let d = ConnDraft {
                ssl_mode: mode,
                allow_public_key_retrieval: true,
                server_key_path: "/etc/mysql/pub.pem".into(),
                ..draft()
            };
            let info = d.conn_info(None).unwrap();
            assert!(!info.allow_public_key_retrieval, "{mode:?}");
            assert_eq!(info.server_key_path, None, "{mode:?}");
        }
    }
}
