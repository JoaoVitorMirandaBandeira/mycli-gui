//! Os campos do formulário "Nova conexão / Editar conexão" e as regras de validação (as da v1:
//! nome, host e porta), sem depender da interface.
use crate::{ConnInfo, SavedConnection, SslMode, saved};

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
    pub ssl: bool,
}

impl ConnDraft {
    /// Conexão nova: porta 3306 e usuário vazio.
    pub fn new() -> Self {
        ConnDraft { port: "3306".into(), ..Self::default() }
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
            ssl: saved.info.ssl(),
        }
    }

    /// Os dados de conexão, sem olhar o nome (serve para "Testar"). Ao editar, `base` é a conexão
    /// salva: senha em branco mantém a atual, e banco e o que o TLS tem além de ligado/desligado
    /// (CA, certificados, modo) ficam como estavam enquanto o interruptor não mudar.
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
        let mut info = ConnInfo {
            host: host.to_string(),
            port,
            user: self.user.clone(),
            password,
            db: base.and_then(|b| b.db.clone()),
            ssl_mode: SslMode::Disabled,
            ssl_ca: None,
            ssl_cert: None,
            ssl_key: None,
        };
        match base {
            Some(b) if b.ssl() == self.ssl => {
                info.ssl_mode = b.ssl_mode;
                info.ssl_ca = b.ssl_ca.clone();
                info.ssl_cert = b.ssl_cert.clone();
                info.ssl_key = b.ssl_key.clone();
            }
            _ if self.ssl => info.ssl_mode = SslMode::Required,
            _ => {}
        }
        Ok(info)
    }

    /// Valida tudo para salvar: devolve o nome e os dados. `editing` é o nome da conexão que está
    /// sendo editada (pode manter o nome); `existing` são as conexões que já existem.
    pub fn validate(
        &self,
        base: Option<&ConnInfo>,
        existing: &[SavedConnection],
        editing: Option<&str>,
    ) -> Result<(String, ConnInfo), String> {
        let name = self.name.trim();
        if !saved::valid_alias(name) {
            return Err("Nome inválido: use só letras, números, _ . -".into());
        }
        if editing != Some(name) && existing.iter().any(|s| s.alias == name) {
            return Err(format!("Já existe uma conexão chamada “{name}”."));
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
            ssl: false,
        }
    }

    fn saved(alias: &str, url: &str) -> SavedConnection {
        SavedConnection { alias: alias.into(), info: ConnInfo::from_url(url).unwrap() }
    }

    #[test]
    fn conexao_nova() {
        let (name, info) = draft().validate(None, &[], None).unwrap();
        assert_eq!(name, "local");
        assert_eq!(
            (info.host.as_str(), info.port, info.user.as_str(), info.password.as_deref()),
            ("127.0.0.1", 3398, "root", Some("demo"))
        );
        assert_eq!(info.ssl_mode, SslMode::Disabled);
        assert_eq!(info.db, None);
        assert_eq!(info.to_url(), "mysql://root:demo@127.0.0.1:3398/?ssl=false");
    }

    #[test]
    fn nome_invalido_ou_repetido() {
        for bad in ["", "  ", "a b", "a=b", "a/b", "ã"] {
            assert!(ConnDraft { name: bad.into(), ..draft() }.validate(None, &[], None).is_err(), "{bad:?}");
        }
        let existing = [saved("local", "mysql://u@h/")];
        assert!(draft().validate(None, &existing, None).unwrap_err().contains("Já existe"));
        // editar a própria conexão pode manter o nome; renomear para outra existente, não
        assert!(draft().validate(None, &existing, Some("local")).is_ok());
        assert!(draft().validate(None, &existing, Some("outra")).is_err());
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
        assert!(from.ssl && from.password.is_empty());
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
        assert_eq!(asking.to_url(), "mysql://root@h:3306/vendas?ssl_mode=verify-ca&ssl_ca=%2Fetc%2Fca.pem");
        let empty = ConnDraft { password: String::new(), ..draft() }.conn_info(None).unwrap();
        assert_eq!(empty.password.as_deref(), Some(""));
        assert_eq!(empty.to_url(), "mysql://root:@127.0.0.1:3398/?ssl=false");
        assert!(ConnDraft::from_saved(&SavedConnection { alias: "a".into(), info: asking }).ask_password);
        // desligar o TLS limpa os caminhos
        let info = ConnDraft { ssl: false, ..from.clone() }.conn_info(Some(&base)).unwrap();
        assert_eq!((info.ssl_mode, info.ssl_ca), (SslMode::Disabled, None));
        // ligar o TLS numa conexão sem TLS é o modo simples (`?ssl=true`)
        let plain = ConnInfo::from_url("mysql://u@h/").unwrap();
        let info = ConnDraft {
            ssl: true,
            ..ConnDraft::from_saved(&SavedConnection { alias: "a".into(), info: plain.clone() })
        }
        .conn_info(Some(&plain))
        .unwrap();
        assert_eq!(info.ssl_mode, SslMode::Required);
    }
}
