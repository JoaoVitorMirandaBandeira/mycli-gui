//! Delimitação de instruções, consulta sob o cursor e recolhimento.
//!
//! Especificado por `tests/spec/sql-statements.json`, `sql-command.json`, `statement-at.json`
//! e `fold.json`. Posições são offsets em bytes (UTF-8), como no `Rope` do editor.
//! "Espaço" segue o `\s` do JavaScript da v1; palavras-chave comparam sem caixa, em ASCII.
mod autocomplete;
mod column_comment;
mod command;
mod comment;
mod danger;
mod document;
mod editable;
mod estado;
mod explain;
mod format;
mod grid_query;
mod join_links;
mod lexer;
pub mod params;
pub mod production;
mod readonly;
mod simple_select;
mod snippets;
mod statements;

pub use autocomplete::{
    Catalog, ColumnEntry, Completion, Item, ItemKind, TableAliasContext, TableEntry, complete, table_alias_context,
};
pub use column_comment::{ColumnSpec, MAX_COLUMN_COMMENT, column_specs, comment_alter};
pub use command::sql_command;
pub use comment::{CommentEdit, toggle_line_comment};
pub use danger::{danger, danger_reason, is_dangerous_command};
pub use document::{Document, js_len};
pub use editable::{ColumnOrigin, select_source, select_target, select_target_parts};
pub use estado::muda_estado;
pub use explain::{explain_target, explain_target_with_mode};
pub use format::{Token, TokenKind, format_sql, is_keyword, lex};
pub use grid_query::apply_grid_clauses;
pub use join_links::{JoinLink, SelectItem, join_links, select_items};
pub use lexer::{is_js_space, trim_js};
pub use params::{ParamError, Value as ParamValue, bind as bind_params, fields as param_fields};
pub use readonly::{allowed_on_read_only, is_read_only, is_read_only_command, is_single_read_only};
pub use simple_select::{SimpleSelect, simple_select};
pub use snippets::{ExpandedSnippet, accepted_at, expanded_for, snippet_for};
pub use statements::{Statement, statements};

/// Acima deste tamanho o editor desliga autocomplete e recolhimento, como na v1.
pub const MAX_AUTO_SQL: usize = 300_000;

/// Script que não dá para dividir em instruções (por exemplo, `DELIMITER` sem argumento).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SqlParseError(pub String);
