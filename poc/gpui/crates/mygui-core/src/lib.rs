//! Regras do my-gui sem interface nem rede: divisão do SQL, recolhimento, plano de execução,
//! edição pela grade e exportação.
//! Cada regra é especificada pelas fixtures de `tests/spec/` na raiz do repositório.
pub mod cell;
pub mod export;
pub mod num;
pub mod plan;
pub mod session;
pub mod sort;
pub mod sql;
pub mod tabs;
pub mod target;
