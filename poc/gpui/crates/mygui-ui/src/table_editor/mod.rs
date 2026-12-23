//! Editor de tabela (#35): criar uma tabela ou alterar uma existente pelas abas Colunas, Índices e
//! Chaves estrangeiras. O SQL se atualiza enquanto a pessoa edita, e nada roda sem ela ver o SQL
//! final e confirmar. As regras (validação, `ALTER`, algoritmo) são de `mygui_core::table_edit`.
//!
//! - `modelo`: o estado da edição (rascunho, desfazer, resumo), sem interface.
//! - `aplicar`: confere a tabela, executa e relê, atrás de um trait para testar sem servidor.
mod aplicar;
mod modelo;
#[cfg(test)]
pub(crate) mod testes;
mod view;

pub use view::{Bloqueio, EditorEvent, TabelaEditor};
