/// Código MySQL/MariaDB para consulta interrompida por `KILL QUERY` (`ER_QUERY_INTERRUPTED`).
pub const ER_QUERY_INTERRUPTED: u16 = 1317;

/// Código MySQL/MariaDB para usuário ou senha recusados (`ER_ACCESS_DENIED_ERROR`).
pub const ER_ACCESS_DENIED: u16 = 1045;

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
    /// O túnel SSH não abriu ou caiu (#29), com o que o `ssh` disse.
    #[error("{0}")]
    Tunnel(String),
}

impl From<mysql::Error> for DbError {
    fn from(err: mysql::Error) -> Self {
        match &err {
            mysql::Error::MySqlError(e) if e.code == ER_QUERY_INTERRUPTED => Self::Cancelled,
            _ => Self::Mysql(err),
        }
    }
}

impl DbError {
    /// Erro de transporte/conexão (socket caiu, timeout, TLS ou servidor desconectou).
    pub fn is_connectivity_error(&self) -> bool {
        match self {
            Self::ConnectionLost(_) | Self::Tunnel(_) => true,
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
}
