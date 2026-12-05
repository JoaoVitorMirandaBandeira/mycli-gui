//! Leitura do `EXPLAIN FORMAT=JSON` (v1 do MySQL; MariaDB com tolerância), custo de cada nó e
//! layout do diagrama de baixo para cima. Especificado por `tests/spec/plan-core.json`
//! (árvore, custo, cores e diagnósticos); as reescritas e conselhos, por `tests/spec/plan-rewrite.json`.
mod cost;
mod format;
mod insight;
mod json;
mod layout;
mod model;
mod parse;
mod rewrite;

pub use cost::out_rows;
pub use format::{fmt_n, pct_s};
pub use insight::{
    Aliases, CondCols, Fix, Insight, Severity, clean_cond, cond_cols, insights, nf, real_name, sort_insights,
    suggest_index,
};
pub use json::num;
pub use layout::{VG, frames};
pub use model::{ACCESS, Access, Est, Kind, Node, Plan, access, access_color, heat};
pub use parse::parse;
pub use rewrite::{Note, Rewrite, Server, advice, rewrites, top_join};

/// JSON que não é um plano do MySQL/MariaDB.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PlanError(pub String);
