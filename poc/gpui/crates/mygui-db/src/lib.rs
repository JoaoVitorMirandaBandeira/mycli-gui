//! Conexão com o MySQL/MariaDB: consulta com limite de linhas, cancelamento, EXPLAIN, schema e
//! edição pela grade.
//! TLS em Rust puro (rustls), para não depender da versão do OpenSSL de cada sistema.
pub mod ai_grant;
pub mod alteracao;
pub mod applog;
pub mod beekeeper;
mod conferencia;
mod conn_form;
mod conn_info;
pub mod datagrip;
pub mod dbeaver;
pub mod definition_history;
pub mod edit;
mod error;
mod fk;
mod index;
mod introspect;
pub mod mac;
pub mod migrated;
pub mod objects;
pub mod paging;
mod palette;
mod plan;
mod protection;
pub mod saved;
pub mod saved_queries;
mod schema;
pub mod schema_read;
pub mod server_panel;
mod session;
pub mod state_file;
pub mod transfer;
pub mod troca_senha;
pub mod tunnel;
mod value;
pub mod vault;

pub use conferencia::ConferenciaQuery;
pub use conn_form::ConnDraft;
pub use conn_info::{ConnInfo, SslMode, TlsState};
pub use edit::{Change, ChangeKind, InsertField, TableEdit};
pub use error::{DbError, DbResult};
pub use fk::{ForeignKey, LinkKind};
pub use index::{NewIndex, create_index, drop_index, drop_index_sql};
pub use introspect::{IncomingFk, IndexInfo, MCP_STATEMENT_SECS};
pub use plan::{Measure, PlanReport, ServerInfo, Tabular, Warning};
pub use saved::SavedConnection;
pub use schema::{ColumnInfo, Schema, TableInfo};
pub use schema_read::{Leitura, LeituraTabela};
pub use session::{ConnectionTest, Origin, ResultSet, Row, Session, kill_query, test_connection};

pub use palette::{CatalogKind, CatalogObject};
