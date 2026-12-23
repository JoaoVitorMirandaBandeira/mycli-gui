//! Regras do my-gui sem interface nem rede: divisão do SQL, recolhimento, comando perigoso,
//! formatador, autocomplete, plano de execução (diagnósticos e reescritas), edição pela grade
//! e exportação.
//! Cada regra é especificada pelas fixtures de `tests/spec/` na raiz do repositório.
pub mod cell;
pub mod column_filter;
pub mod consultas;
pub mod ddl_diff;
pub mod deadlock;
pub mod er;
pub mod export;
pub mod fuzzy;
pub mod grid_find;
pub mod grid_summary;
pub mod history;
pub mod mcp_log;
pub mod num;
pub mod plan;
pub mod redact;
pub mod result_diff;
pub mod schema_compare;
pub mod schema_diff;
pub mod session;
pub mod sort;
pub mod sql;
pub mod table_edit;
pub mod tabs;
pub mod target;
pub mod value_filter;

pub mod query_map;
