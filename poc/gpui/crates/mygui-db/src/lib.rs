//! Conexão com o MySQL/MariaDB: consulta com limite de linhas, cancelamento, EXPLAIN, schema e
//! edição pela grade.
//! TLS em Rust puro (rustls), para não depender da versão do OpenSSL de cada sistema.
mod conn_info;
pub mod edit;
mod error;
mod fk;
pub mod saved;
mod schema;
mod server;
mod session;
mod value;

pub use conn_info::{ConnInfo, SslMode};
pub use edit::{Change, ChangeKind, InsertField, TableEdit};
pub use error::{DbError, DbResult};
pub use fk::ForeignKey;
pub use saved::SavedConnection;
pub use schema::{ColumnInfo, Schema, TableInfo};
pub use server::{Flavor, ServerInfo};
pub use session::{Origin, ResultSet, Row, Session, kill_query};
