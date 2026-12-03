//! Conexão com o MySQL/MariaDB: consulta com limite de linhas, cancelamento, EXPLAIN e schema.
//! TLS em Rust puro (rustls), para não depender da versão do OpenSSL de cada sistema.
mod conn_info;
mod error;
mod schema;
mod session;
mod value;

pub use conn_info::ConnInfo;
pub use error::{DbError, DbResult};
pub use schema::{ColumnInfo, Schema, TableInfo};
pub use session::{ResultSet, Session, kill_query};
