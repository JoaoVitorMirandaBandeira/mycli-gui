//! Autocomplete da POC: palavras-chave, tabelas do banco atual e colunas das tabelas citadas
//! na instrução (com alias). O port fiel do `acCandidates` da v1 já está em
//! `mygui_core::sql::complete` (testado por `tests/spec/autocomplete.json`); ligá-lo aqui depende
//! de a conexão carregar também os bancos, as views e as chaves das colunas.
use std::collections::HashMap;
#[cfg(test)]
use std::sync::Arc;

use anyhow::Result;
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt};
use gpui_kit::{App, Entity, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, TextEdit,
};
use regex::Regex;

use mygui_db::Schema;

use crate::connection::Connection;
use mygui_core::sql::MAX_AUTO_SQL;

const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "LIKE",
    "BETWEEN",
    "EXISTS",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "INNER JOIN",
    "ON",
    "USING",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "AS",
    "DISTINCT",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "UNION",
    "UNION ALL",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "CREATE TABLE",
    "ALTER TABLE",
    "DROP TABLE",
    "EXPLAIN",
    "SHOW",
    "DESCRIBE",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "ASC",
    "DESC",
    "WITH",
    "COALESCE",
    "IFNULL",
    "CONCAT",
    "NOW()",
    "DATE",
    "CAST",
];

pub struct SqlCompletion {
    connection: Entity<Connection>,
}

impl SqlCompletion {
    pub fn new(connection: Entity<Connection>) -> Self {
        SqlCompletion { connection }
    }
}

pub(super) fn from_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:from|join|update|into)\s+`?(\w+)`?(?:\s+(?:as\s+)?`?(\w+)`?)?").expect("regex do FROM")
    })
}

/// Candidatos para o texto antes do cursor: `(início do trecho a trocar, itens)`.
/// Com `force` (Ctrl+Espaço / `CompletionTriggerKind::INVOKED`), aceita prefixo vazio.
pub fn candidates(schema: &Schema, before: &str, force: bool) -> (usize, Vec<CompletionItem>) {
    // tabela → índice, em minúsculas para achar sem ligar para caixa
    let by_table: HashMap<String, usize> =
        schema.tables.iter().enumerate().map(|(i, t)| (t.name.to_lowercase(), i)).collect();
    let word_start = before
        .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
        .map_or(0, |i| i + before[i..].chars().next().map_or(0, char::len_utf8));
    let prefix = &before[word_start..];
    let lower = prefix.to_lowercase();
    // Só a instrução atual importa para achar as tabelas citadas.
    let stmt = &before[before.rfind(';').map_or(0, |i| i + 1)..];
    let mut aliases: HashMap<String, usize> = HashMap::new();
    let mut cited = vec![];
    for c in from_re().captures_iter(stmt) {
        if let Some(&t) = by_table.get(&c[1].to_lowercase()) {
            cited.push(t);
            aliases.insert(c[1].to_lowercase(), t);
            if let Some(a) = c.get(2) {
                let a = a.as_str().to_lowercase();
                if !matches!(
                    a.as_str(),
                    "where"
                        | "on"
                        | "using"
                        | "set"
                        | "join"
                        | "left"
                        | "right"
                        | "inner"
                        | "group"
                        | "order"
                        | "limit"
                ) {
                    aliases.insert(a, t);
                }
            }
        }
    }
    let mut out = vec![];
    let item = |label: &str, kind, detail: Option<String>| CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail,
        ..Default::default()
    };
    // depois de "alias." só as colunas daquela tabela
    if before[..word_start].ends_with('.') {
        let q = &before[..word_start - 1];
        let qs = q
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '`'))
            .map_or(0, |i| i + q[i..].chars().next().map_or(0, char::len_utf8));
        if let Some(&t) = aliases.get(&q[qs..].trim_matches('`').to_lowercase()) {
            for c in &schema.tables[t].columns {
                if c.name.to_lowercase().starts_with(&lower) {
                    out.push(item(&c.name, CompletionItemKind::FIELD, Some(c.ty.clone())));
                }
            }
        }
        return (word_start, out);
    }
    if prefix.is_empty() && !force {
        return (word_start, out);
    }
    for &t in &cited {
        for c in &schema.tables[t].columns {
            if c.name.to_lowercase().starts_with(&lower) {
                out.push(item(
                    &c.name,
                    CompletionItemKind::FIELD,
                    Some(format!("{} · {}", schema.tables[t].name, c.ty)),
                ));
            }
        }
    }
    for t in &schema.tables {
        if t.name.to_lowercase().starts_with(&lower) {
            out.push(item(&t.name, CompletionItemKind::CLASS, Some("tabela".into())));
        }
    }
    for k in KEYWORDS {
        if k.to_lowercase().starts_with(&lower) && !k.eq_ignore_ascii_case(prefix) {
            out.push(item(k, CompletionItemKind::KEYWORD, None));
        }
    }
    out.dedup_by(|a, b| a.label == b.label);
    out.truncate(80);
    (word_start, out)
}

fn completions_for(schema: &Schema, text: &Rope, offset: usize, context: CompletionContext) -> Vec<CompletionItem> {
    // Acima de 300 mil caracteres o autocomplete desliga, como na v1.
    if text.len_utf16() > MAX_AUTO_SQL {
        return vec![];
    }
    // Basta o texto da instrução até o cursor; 64 KiB para trás cobre qualquer FROM razoável.
    let from = text.floor_char_boundary(offset.saturating_sub(64 * 1024));
    let before = text.slice(from..offset).to_string();
    let force = context.trigger_kind == CompletionTriggerKind::INVOKED;
    let (start, mut items) = candidates(schema, &before, force);
    let range = lsp_types::Range::new(text.offset_to_position(from + start), text.offset_to_position(offset));
    for it in &mut items {
        it.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range, new_text: it.label.clone() }));
    }
    items
}

impl CompletionProvider for SqlCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        context: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let schema = self.connection.read(cx).schema.clone();
        Task::ready(Ok(CompletionResponse::Array(completions_for(&schema, text, offset, context))))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text.chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_db::{ColumnInfo, TableInfo};

    fn schema() -> Arc<Schema> {
        let col = |n: &str| ColumnInfo { name: n.into(), ty: "int".into(), primary: false };
        Arc::new(Schema {
            tables: vec![
                TableInfo { name: "clientes".into(), columns: vec![col("id"), col("nome")] },
                TableInfo { name: "pedidos".into(), columns: vec![col("id"), col("cliente_id"), col("total")] },
            ],
        })
    }

    fn labels(before: &str) -> Vec<String> {
        candidates(&schema(), before, false).1.into_iter().map(|i| i.label).collect()
    }

    fn invoked_labels(before: &str) -> Vec<String> {
        let rope = Rope::from(before);
        let ctx = CompletionContext { trigger_kind: CompletionTriggerKind::INVOKED, trigger_character: None };
        completions_for(&schema(), &rope, rope.len(), ctx).into_iter().map(|i| i.label).collect()
    }

    fn auto_labels(before: &str) -> Vec<String> {
        let rope = Rope::from(before);
        let ctx = CompletionContext {
            trigger_kind: CompletionTriggerKind::TRIGGER_CHARACTER,
            trigger_character: before.chars().last().map(|c| c.to_string()),
        };
        completions_for(&schema(), &rope, rope.len(), ctx).into_iter().map(|i| i.label).collect()
    }

    #[test]
    fn alias_columns() {
        assert_eq!(labels("SELECT p. FROM pedidos p WHERE p.t"), vec!["total"]);
        assert_eq!(labels("SELECT * FROM pedidos AS p JOIN clientes c ON c."), vec!["id", "nome"]);
    }

    #[test]
    fn tables_keywords_and_cited_columns() {
        assert_eq!(labels("SELECT * FROM cl"), vec!["clientes"]);
        assert!(labels("sel").contains(&"SELECT".to_string()));
        assert_eq!(labels("SELECT * FROM pedidos WHERE to"), vec!["total"]);
    }

    #[test]
    fn alias_after_multibyte_utf8() {
        assert_eq!(labels("SELECT * FROM clientes c WHERE \u{a0}c."), vec!["id", "nome"]);
        assert_eq!(labels("SELECT * FROM clientes c WHERE —c."), vec!["id", "nome"]);
        assert_eq!(labels("SELECT * FROM clientes c WHERE “c.n"), vec!["nome"]);
        assert_eq!(labels("SELECT \u{a0}c."), Vec::<String>::new());
    }

    #[test]
    fn invoked_with_empty_prefix_suggests_items() {
        let after_from = invoked_labels("SELECT * FROM ");
        assert!(after_from.contains(&"clientes".to_string()));
        assert!(after_from.contains(&"pedidos".to_string()));

        let after_select = invoked_labels("SELECT ");
        assert!(after_select.contains(&"clientes".to_string()));
        assert!(after_select.contains(&"DISTINCT".to_string()));

        let after_where = invoked_labels("SELECT * FROM pedidos WHERE ");
        assert!(after_where.contains(&"total".to_string()));
        assert!(after_where.contains(&"cliente_id".to_string()));

        // O range de inserção com prefixo vazio fica colado no cursor (sem apagar o espaço).
        let sql = "SELECT * FROM ";
        let rope = Rope::from(sql);
        let ctx = CompletionContext { trigger_kind: CompletionTriggerKind::INVOKED, trigger_character: None };
        let items = completions_for(&schema(), &rope, rope.len(), ctx);
        let pos = rope.offset_to_position(rope.len());
        let expected_range = lsp_types::Range::new(pos, pos);
        assert!(matches!(
            items.first().and_then(|i| i.text_edit.as_ref()),
            Some(CompletionTextEdit::Edit(edit)) if edit.range == expected_range
        ));
    }

    #[test]
    fn auto_trigger_still_blocks_empty_prefix_outside_dot() {
        assert!(auto_labels("SELECT * FROM ").is_empty());
        assert!(auto_labels("SELECT ").is_empty());
        assert!(auto_labels("").is_empty());

        // Depois de "alias." continua disparando automaticamente com prefixo vazio.
        assert_eq!(auto_labels("SELECT * FROM pedidos p WHERE p."), vec!["id", "cliente_id", "total"]);
        // Com prefixo parcial continua disparando automaticamente.
        assert_eq!(auto_labels("SELECT * FROM cl"), vec!["clientes"]);
    }

    #[test]
    fn invoked_with_partial_prefix_filters_and_replaces_prefix() {
        let sql = "SELECT * FROM cl";
        let rope = Rope::from(sql);
        let ctx = CompletionContext { trigger_kind: CompletionTriggerKind::INVOKED, trigger_character: None };
        let items = completions_for(&schema(), &rope, rope.len(), ctx);
        assert_eq!(items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), vec!["clientes"]);

        let expected_range =
            lsp_types::Range::new(rope.offset_to_position(sql.len() - 2), rope.offset_to_position(sql.len()));
        assert!(matches!(
            items[0].text_edit.as_ref(),
            Some(CompletionTextEdit::Edit(edit)) if edit.range == expected_range && edit.new_text == "clientes"
        ));
    }
}
