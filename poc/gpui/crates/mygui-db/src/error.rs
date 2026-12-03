/// Erros da camada de banco. A mensagem do servidor chega intacta, como na v1.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("URL de conexão inválida: {0}")]
    InvalidUrl(String),
    #[error(transparent)]
    Mysql(#[from] mysql::Error),
    #[error("plano inválido: {0}")]
    Json(#[from] serde_json::Error),
    #[error("o servidor não devolveu o plano")]
    EmptyPlan,
    /// `EXPLAIN` recusado antes de ir ao servidor, com o motivo para o usuário.
    #[error("{0}")]
    Explain(String),
    /// Gravação pela grade recusada, com o motivo para o usuário.
    #[error("{0}")]
    Edit(String),
}

pub type DbResult<T> = Result<T, DbError>;
