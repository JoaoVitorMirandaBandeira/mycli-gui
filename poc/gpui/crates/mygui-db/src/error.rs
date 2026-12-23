/// Código MySQL/MariaDB para consulta interrompida por `KILL QUERY` (`ER_QUERY_INTERRUPTED`).
pub const ER_QUERY_INTERRUPTED: u16 = 1317;

/// Código MySQL/MariaDB para usuário ou senha recusados (`ER_ACCESS_DENIED_ERROR`).
pub const ER_ACCESS_DENIED: u16 = 1045;

/// Código MySQL para estouro de `max_execution_time` (`ER_QUERY_TIMEOUT`).
pub const ER_QUERY_TIMEOUT: u16 = 3024;

/// Código MariaDB para estouro de `max_statement_time` (`ER_STATEMENT_TIMEOUT`).
pub const ER_STATEMENT_TIMEOUT: u16 = 1969;

/// Sem permissão de leitura na tabela (`ER_TABLEACCESS_DENIED_ERROR`).
pub const ER_TABLEACCESS_DENIED: u16 = 1142;

/// Sem permissão de leitura na coluna (`ER_COLUMNACCESS_DENIED_ERROR`).
pub const ER_COLUMNACCESS_DENIED: u16 = 1143;

/// Sem permissão de acesso ao banco (`ER_DBACCESS_DENIED_ERROR`).
pub const ER_DBACCESS_DENIED: u16 = 1044;

/// Erros da camada de banco. A mensagem do servidor chega intacta, como na v1.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("URL de conexão inválida: {0}")]
    InvalidUrl(String),
    #[error("Consulta cancelada")]
    Cancelled,
    #[error(transparent)]
    Mysql(mysql::Error),
    #[error("plano inválido: {0}")]
    Json(#[from] serde_json::Error),
    #[error("o servidor não devolveu o plano")]
    EmptyPlan,
    /// `EXPLAIN` recusado antes de ir ao servidor, com o motivo para o usuário.
    #[error("{0}")]
    Explain(String),
    /// A conexão caiu durante uma instrução que pode escrever: não é repetida sozinha.
    #[error(
        "A conexão com o servidor caiu durante a execução ({0}). Se a instrução escreve, ela pode ter sido aplicada ou não: confira antes de executar de novo."
    )]
    ConnectionLost(String),
    /// Gravação pela grade recusada, com o motivo para o usuário.
    #[error("{0}")]
    Edit(String),
    /// Conferência de ligação do mapa (#38) que falhou, com a mensagem curta já pronta.
    #[error("{0}")]
    Conferencia(String),
    /// O túnel SSH não abriu ou caiu (#29), com o que o `ssh` disse.
    #[error("{0}")]
    Tunnel(String),
    /// O `ssh` não autenticou no destino sem frase e o app não tem a frase nesta sessão (#29): a janela
    /// pergunta. Campos: destino e o que o `ssh` disse. Quem não tem janela (backup, KILL QUERY sem a
    /// conexão aberta) recebe esta mensagem como está.
    #[error(
        "O ssh não autenticou em {0} ({1}). Se a chave tem frase, abra a conexão numa aba do my-gui e informe-a: ela pode ir para o cofre do sistema."
    )]
    TunnelFrasePedida(String, String),
    /// A frase testada não abriu a chave de `destino` (#29), com o que o `ssh` disse. Até o usuário
    /// informar outra frase (ou esquecer a guardada), o app não a testa de novo.
    #[error("A frase não abriu a chave de {0} ({1}). Confira a frase e informe de novo.")]
    TunnelFraseRecusada(String, String),
    #[error(
        "O usuário usa sha256_password. Ative TLS ou a busca de chave pública, ou peça ao DBA para migrar o usuário para caching_sha2_password."
    )]
    Sha256PasswordNeedsTlsOrPublicKey,
    #[error("Este servidor não tem TLS habilitado. Use DISABLED.")]
    TlsNotSupported,
}

impl From<mysql::Error> for DbError {
    fn from(err: mysql::Error) -> Self {
        match &err {
            mysql::Error::MySqlError(e) if e.code == ER_QUERY_INTERRUPTED => Self::Cancelled,
            mysql::Error::DriverError(mysql::DriverError::TlsNotSupported) => Self::TlsNotSupported,
            mysql::Error::DriverError(mysql::DriverError::PublicKeyRetrievalNotAllowed) => {
                Self::Sha256PasswordNeedsTlsOrPublicKey
            }
            mysql::Error::DriverError(mysql::DriverError::UnknownAuthPlugin(name)) if name == "sha256_password" => {
                Self::Sha256PasswordNeedsTlsOrPublicKey
            }
            _ => Self::Mysql(err),
        }
    }
}

impl DbError {
    /// Erro de transporte/conexão (socket caiu, timeout, TLS ou servidor desconectou).
    pub fn is_connectivity_error(&self) -> bool {
        match self {
            Self::ConnectionLost(_) | Self::Tunnel(_) | Self::TunnelFrasePedida(..) | Self::TunnelFraseRecusada(..) => {
                true
            }
            Self::Mysql(err) => {
                err.is_connectivity_error()
                    || matches!(err, mysql::Error::MySqlError(e) if matches!(e.code, 2006 | 2013 | 2055 | 4031))
            }
            _ => false,
        }
    }
}

impl DbError {
    /// `1045 Access denied`: usuário ou senha recusados pelo servidor.
    pub fn is_access_denied(&self) -> bool {
        matches!(self, Self::Mysql(mysql::Error::MySqlError(e)) if e.code == ER_ACCESS_DENIED)
    }
}

pub type DbResult<T> = Result<T, DbError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erro_1317_vira_consulta_cancelada() {
        let mysql_err = mysql::Error::MySqlError(mysql::MySqlError {
            state: "70100".into(),
            code: ER_QUERY_INTERRUPTED,
            message: "Query execution was interrupted".into(),
        });
        let err = DbError::from(mysql_err);
        assert!(matches!(err, DbError::Cancelled));
        assert_eq!(err.to_string(), "Consulta cancelada");
        assert!(!err.is_connectivity_error());
    }

    #[test]
    fn distingue_erro_de_conexao_de_erro_sql() {
        let io_err =
            DbError::from(mysql::Error::IoError(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out")));
        assert!(io_err.is_connectivity_error());

        let gone = DbError::from(mysql::Error::MySqlError(mysql::MySqlError {
            state: "HY000".into(),
            code: 2006,
            message: "MySQL server has gone away".into(),
        }));
        assert!(gone.is_connectivity_error());

        let syntax = DbError::from(mysql::Error::MySqlError(mysql::MySqlError {
            state: "42000".into(),
            code: 1064,
            message: "You have an error in your SQL syntax".into(),
        }));
        assert!(!syntax.is_connectivity_error());
    }

    #[test]
    fn mensagens_claras_para_sha256_password_e_tls_nao_suportado() {
        let sha_blocked = DbError::from(mysql::Error::DriverError(mysql::DriverError::PublicKeyRetrievalNotAllowed));
        assert!(matches!(sha_blocked, DbError::Sha256PasswordNeedsTlsOrPublicKey));
        assert_eq!(
            sha_blocked.to_string(),
            "O usuário usa sha256_password. Ative TLS ou a busca de chave pública, ou peça ao DBA para migrar o usuário para caching_sha2_password."
        );
        assert!(!sha_blocked.is_connectivity_error());

        let sha_unknown =
            DbError::from(mysql::Error::DriverError(mysql::DriverError::UnknownAuthPlugin("sha256_password".into())));
        assert!(matches!(sha_unknown, DbError::Sha256PasswordNeedsTlsOrPublicKey));
        assert_eq!(sha_unknown.to_string(), sha_blocked.to_string());
        assert!(!sha_unknown.is_connectivity_error());

        let tls_err = DbError::from(mysql::Error::DriverError(mysql::DriverError::TlsNotSupported));
        assert!(matches!(tls_err, DbError::TlsNotSupported));
        assert_eq!(tls_err.to_string(), "Este servidor não tem TLS habilitado. Use DISABLED.");
        assert!(!tls_err.is_connectivity_error());
    }
}
