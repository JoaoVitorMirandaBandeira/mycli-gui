//! Delimitação de instruções, consulta sob o cursor e recolhimento.
//!
//! Especificado por `tests/spec/sql-statements.json`, `sql-command.json`, `statement-at.json`
//! e `fold.json`. Posições são offsets em bytes (UTF-8), como no `Rope` do editor.
//! "Espaço" segue o `\s` do JavaScript da v1; palavras-chave comparam sem caixa, em ASCII.
mod command;
mod document;
mod editable;
mod explain;
mod lexer;
mod simple_select;
mod statements;

pub use command::sql_command;
pub use document::{Document, js_len};
pub use editable::{ColumnOrigin, select_source, select_target, select_target_parts};
pub use explain::{explain_target, explain_target_with_mode};
pub use lexer::{is_js_space, trim_js};
pub use simple_select::{SimpleSelect, simple_select};
pub use statements::{Statement, statements};

/// Acima deste tamanho o editor desliga autocomplete e recolhimento, como na v1.
pub const MAX_AUTO_SQL: usize = 300_000;

/// Script que não dá para dividir em instruções (por exemplo, `DELIMITER` sem argumento).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SqlParseError(pub String);
