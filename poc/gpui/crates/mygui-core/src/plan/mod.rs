//! Leitura do `EXPLAIN FORMAT=JSON` (v1 do MySQL; MariaDB com tolerância), custo de cada nó e
//! layout do diagrama de baixo para cima. Especificado por `tests/spec/plan-core.json`
//! (árvore, custo e cores); os diagnósticos ficam para a v2.
mod cost;
mod format;
mod json;
mod layout;
mod model;
mod parse;

pub use cost::out_rows;
pub use format::{fmt_n, pct_s};
pub use json::num;
pub use layout::{VG, frames};
pub use model::{Est, Kind, Node, Plan, access_color, heat};
pub use parse::parse;

/// JSON que não é um plano do MySQL/MariaDB.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PlanError(pub String);
