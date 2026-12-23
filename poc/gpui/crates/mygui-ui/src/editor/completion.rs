//! Autocomplete do editor: as regras são as da v1 (`mygui_core::sql::complete`, testadas por
//! `tests/spec/autocomplete.json`); aqui só se monta o catálogo da conexão e se convertem as
//! sugestões para o GPUI.
use std::sync::{Arc, Mutex};

use anyhow::Result;
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt};
use gpui_kit::{App, Entity, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, TextEdit,
};

use mygui_core::sql::{Catalog, ColumnEntry, ItemKind, MAX_AUTO_SQL, TableEntry, complete, table_alias_context};
use mygui_db::Schema;

use super::{AliasStyle, Preferences};
use crate::connection::Connection;

/// O que a conexão já carregou, no formato do autocomplete: o banco atual e seus bancos.
/// Tabelas e colunas de outros bancos não são lidas (a v1 as pede só quando o código as cita).
fn catalog(schema: &Schema, databases: &[String]) -> Catalog {
    let tables = schema
        .tables
        .iter()
        .map(|t| TableEntry { name: t.name.clone(), kind: if t.view { "VIEW" } else { "BASE TABLE" }.into() })
        .collect();
    let columns = schema
        .tables
        .iter()
        .map(|t| {
            let cols = t
                .columns
                .iter()
                .map(|c| ColumnEntry { name: c.name.clone(), ty: c.ty.clone(), key: c.key.clone() })
                .collect();
            (t.name.clone(), cols)
        })
        .collect();
    Catalog {
        db: schema.db.clone(),
        dbs: databases.to_vec(),
        tables: [(schema.db.clone(), tables)].into(),
        columns: [(schema.db.clone(), columns)].into(),
    }
}

/// Tabelas do banco atual citadas no texto (palavra solta ou entre crases) sem colunas lidas.
fn cited_tables(text: &str, schema: &Schema) -> Vec<String> {
    if text.len() > MAX_AUTO_SQL || schema.tables.iter().all(|t| t.loaded) {
        return vec![];
    }
    let words = text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'));
    schema.missing_columns(words)
}

type Cached = (Arc<Schema>, Arc<Vec<String>>, Arc<Catalog>);

pub struct SqlCompletion {
    connection: Entity<Connection>,
    /// O catálogo só se refaz quando o schema ou a lista de bancos mudam.
    cache: Mutex<Option<Cached>>,
}

impl SqlCompletion {
    pub fn new(connection: Entity<Connection>) -> Self {
        SqlCompletion { connection, cache: Mutex::new(None) }
    }

    fn catalog(&self, cx: &App) -> Arc<Catalog> {
        let c = self.connection.read(cx);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        match &*cache {
            Some((s, d, cat)) if Arc::ptr_eq(s, &c.schema) && Arc::ptr_eq(d, &c.databases) => cat.clone(),
            _ => {
                let cat = Arc::new(catalog(&c.schema, &c.databases));
                *cache = Some((c.schema.clone(), c.databases.clone(), cat.clone()));
                cat
            }
        }
    }
}

fn kind(k: ItemKind) -> CompletionItemKind {
    match k {
        ItemKind::Col => CompletionItemKind::FIELD,
        ItemKind::Table => CompletionItemKind::CLASS,
        ItemKind::Db => CompletionItemKind::MODULE,
        ItemKind::Kw => CompletionItemKind::KEYWORD,
        ItemKind::Fn => CompletionItemKind::FUNCTION,
        ItemKind::Snippet => CompletionItemKind::SNIPPET,
    }
}

pub(super) fn completions_for(
    catalog: &Catalog,
    text: &Rope,
    offset: usize,
    context: CompletionContext,
    alias_style: AliasStyle,
) -> Vec<CompletionItem> {
    // Acima de 300 mil caracteres o autocomplete desliga, como na v1.
    if text.len_utf16() > MAX_AUTO_SQL {
        return vec![];
    }
    let force = context.trigger_kind == CompletionTriggerKind::INVOKED;
    let sql = text.to_string();
    let Some(found) = complete(catalog, &sql, offset, force) else { return vec![] };
    let alias = if alias_style != AliasStyle::Off && found.items.iter().any(|i| i.kind == ItemKind::Table) {
        table_alias_context(&sql, found.start, offset)
    } else {
        None
    };
    let start = text.offset_to_position(found.start);
    let range = lsp_types::Range::new(start, text.offset_to_position(offset));
    found
        .items
        .iter()
        .map(|it| {
            let mut new_text = it.insert_text(&found.prefix);
            let mut range = range;
            if it.kind == ItemKind::Snippet {
                let start = offset - it.label.len();
                range.start = text.offset_to_position(start);
                if sql[..start].trim_end_matches(mygui_core::sql::is_js_space).ends_with('(') {
                    new_text = new_text.trim_end_matches(';').to_string();
                }
            }
            if let Some(alias) = alias.as_ref().filter(|_| it.kind == ItemKind::Table) {
                new_text.push_str(if alias_style == AliasStyle::WithAs { " AS " } else { " " });
                new_text.push_str(&alias.alias_for(&it.label));
                range.end = text.offset_to_position(alias.replace_end);
            }
            CompletionItem {
                label: it.label.clone(),
                kind: Some(kind(it.kind)),
                detail: (!it.detail.is_empty()).then(|| it.detail.clone()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
                ..Default::default()
            }
        })
        .collect()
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
        // as colunas vêm sob demanda: pede as das tabelas que o código cita e responde com o que há
        let cited = cited_tables(&text.to_string(), &self.connection.read(cx).schema);
        if !cited.is_empty() {
            self.connection.update(cx, |c, cx| c.ensure_columns(cited.iter().map(String::as_str), cx));
        }
        let catalog = self.catalog(cx);
        Task::ready(Ok(CompletionResponse::Array(completions_for(
            &catalog,
            text,
            offset,
            context,
            Preferences::of(cx).auto_alias,
        ))))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text.chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '*')
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_db::{ColumnInfo, TableInfo};

    fn catalog_for_tests() -> Catalog {
        let col = |n: &str, key: &str| ColumnInfo {
            name: n.into(),
            ty: "int".into(),
            key: key.into(),
            primary: key == "PRI",
        };
        let schema = Schema {
            db: "app".into(),
            tables: vec![
                TableInfo {
                    name: "clientes".into(),
                    view: false,
                    loaded: true,
                    columns: vec![col("id", "PRI"), col("nome", "")],
                },
                TableInfo {
                    name: "pedidos".into(),
                    view: false,
                    loaded: true,
                    columns: vec![col("id", "PRI"), col("cliente_id", "MUL"), col("total", "")],
                },
            ],
        };
        catalog(&schema, &["app".into(), "log".into()])
    }

    fn run(before: &str, kind: CompletionTriggerKind) -> Vec<CompletionItem> {
        let rope = Rope::from(before);
        let ctx =
            CompletionContext { trigger_kind: kind, trigger_character: before.chars().last().map(|c| c.to_string()) };
        completions_for(&catalog_for_tests(), &rope, rope.len(), ctx, AliasStyle::Off)
    }

    fn labels(before: &str, kind: CompletionTriggerKind) -> Vec<String> {
        run(before, kind).into_iter().map(|i| i.label).collect()
    }

    const AUTO: CompletionTriggerKind = CompletionTriggerKind::TRIGGER_CHARACTER;
    const INVOKED: CompletionTriggerKind = CompletionTriggerKind::INVOKED;

    #[test]
    fn alias_columns() {
        assert_eq!(labels("SELECT p. FROM pedidos p WHERE p.t", AUTO), vec!["total", "cliente_id"]);
        assert_eq!(labels("SELECT * FROM pedidos AS p JOIN clientes c ON c.", AUTO), vec!["id", "nome"]);
        // depois de "alias." o detalhe traz o tipo e o PK, como na v1
        let items = run("SELECT * FROM clientes c WHERE c.", AUTO);
        assert_eq!(items[0].detail.as_deref(), Some("int · PK"));
    }

    #[test]
    fn tables_keywords_and_cited_columns() {
        assert_eq!(labels("SELECT * FROM cl", AUTO), vec!["clientes"]);
        assert!(labels("sel", AUTO).contains(&"select".to_string()));
        assert_eq!(labels("SELECT * FROM pedidos WHERE to", AUTO)[0], "total");
    }

    #[test]
    fn keyword_follows_the_case_of_the_prefix() {
        let up = run("SEL", AUTO);
        let select = up.iter().find(|i| i.label == "select").unwrap();
        assert!(matches!(&select.text_edit, Some(CompletionTextEdit::Edit(e)) if e.new_text == "SELECT"));
    }

    #[test]
    fn invoked_with_empty_prefix_suggests_items() {
        let after_from = labels("SELECT * FROM ", INVOKED);
        assert!(after_from.contains(&"clientes".to_string()) && after_from.contains(&"pedidos".to_string()));
        assert!(after_from.contains(&"log".to_string()));
        assert!(labels("SELECT * FROM pedidos WHERE ", INVOKED).contains(&"cliente_id".to_string()));

        // O range de inserção com prefixo vazio fica colado no cursor (sem apagar o espaço).
        let rope = Rope::from("SELECT * FROM ");
        let items = run("SELECT * FROM ", INVOKED);
        let pos = rope.offset_to_position(rope.len());
        assert!(matches!(
            items.first().and_then(|i| i.text_edit.as_ref()),
            Some(CompletionTextEdit::Edit(edit)) if edit.range == lsp_types::Range::new(pos, pos)
        ));
    }

    #[test]
    fn auto_trigger_blocks_empty_prefix_outside_dot() {
        assert!(labels("SELECT * FROM ", AUTO).is_empty());
        assert!(labels("SELECT ", AUTO).is_empty());
        assert!(labels("", AUTO).is_empty());
        assert_eq!(labels("SELECT * FROM pedidos p WHERE p.", AUTO), vec!["cliente_id", "id", "total"]);
    }

    #[test]
    fn partial_prefix_replaces_only_the_prefix() {
        let sql = "SELECT * FROM cl";
        let rope = Rope::from(sql);
        let items = run(sql, INVOKED);
        assert_eq!(items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), vec!["clientes"]);
        let range = lsp_types::Range::new(rope.offset_to_position(sql.len() - 2), rope.offset_to_position(sql.len()));
        assert!(matches!(
            items[0].text_edit.as_ref(),
            Some(CompletionTextEdit::Edit(edit)) if edit.range == range && edit.new_text == "clientes"
        ));
    }

    #[test]
    fn table_suggestions_can_add_an_alias_with_or_without_as() {
        fn apply(sql: &str, mode: AliasStyle, label: &str) -> String {
            let cursor = sql.find('|').expect("marcador do cursor");
            let mut sql = sql.replace('|', "");
            let rope = Rope::from(sql.as_str());
            let context = CompletionContext { trigger_kind: INVOKED, trigger_character: None };
            let item = completions_for(&catalog_for_tests(), &rope, cursor, context, mode)
                .into_iter()
                .find(|item| item.label == label)
                .expect("sugestão");
            let Some(CompletionTextEdit::Edit(edit)) = item.text_edit else { panic!("edição") };
            let range = rope.position_to_offset(&edit.range.start)..rope.position_to_offset(&edit.range.end);
            sql.replace_range(range, &edit.new_text);
            sql
        }

        let from = "SELECT * FROM cl|";
        assert_eq!(apply(from, AliasStyle::Off, "clientes"), "SELECT * FROM clientes");
        assert_eq!(apply(from, AliasStyle::WithAs, "clientes"), "SELECT * FROM clientes AS c");
        assert_eq!(apply(from, AliasStyle::WithoutAs, "clientes"), "SELECT * FROM clientes c");
        assert_eq!(
            apply("SELECT * FROM pedidos c JOIN app.`cl|` ON TRUE", AliasStyle::WithAs, "clientes"),
            "SELECT * FROM pedidos c JOIN app.`clientes` AS c2 ON TRUE",
        );
        assert_eq!(apply("SELECT * FROM cl| alias", AliasStyle::WithAs, "clientes"), "SELECT * FROM clientes alias");
        assert_eq!(
            apply("SELECT * FROM pedidos c, cl|", AliasStyle::WithAs, "clientes"),
            "SELECT * FROM pedidos c, clientes AS c2",
        );
        assert_eq!(
            apply("SELECT * FROM (SELECT 1) c JOIN cl| ON TRUE", AliasStyle::WithAs, "clientes"),
            "SELECT * FROM (SELECT 1) c JOIN clientes AS c2 ON TRUE",
        );
        assert_eq!(
            apply("SELECT * FROM cl| JOIN pedidos AS c ON TRUE", AliasStyle::WithoutAs, "clientes"),
            "SELECT * FROM clientes c2 JOIN pedidos AS c ON TRUE",
        );
        assert_eq!(
            apply("SELECT * FROM pedidos c; SELECT * FROM cl|", AliasStyle::WithAs, "clientes"),
            "SELECT * FROM pedidos c; SELECT * FROM clientes AS c"
        );
        assert_eq!(apply("INSERT INTO cl| (id)", AliasStyle::WithAs, "clientes"), "INSERT INTO clientes (id)");
        assert_eq!(apply("SELECT cl|", AliasStyle::WithAs, "clientes"), "SELECT clientes");
    }

    #[test]
    fn multibyte_text_before_the_cursor_does_not_panic() {
        assert_eq!(labels("SELECT * FROM clientes c WHERE \u{a0}c.", AUTO), vec!["id", "nome"]);
        assert_eq!(labels("SELECT * FROM clientes c WHERE “c.n", AUTO), vec!["nome"]);
        assert!(labels("SELECT 'ação' FROM clientes c WHERE c.", AUTO).contains(&"nome".to_string()));
    }

    #[test]
    fn snippet_item_tem_descricao_e_texto_expandido() {
        let items = run("del", AUTO);
        assert_eq!(items[0].label, "delete");
        assert_eq!(items[0].kind, Some(CompletionItemKind::KEYWORD));
        let snippet = &items[1];
        assert_eq!(snippet.label, "del");
        assert_eq!(snippet.detail.as_deref(), Some("Apagar linhas (com WHERE)"));
        assert_eq!(snippet.kind, Some(CompletionItemKind::SNIPPET));
        assert!(matches!(
            &snippet.text_edit,
            Some(CompletionTextEdit::Edit(edit)) if edit.new_text == "DELETE FROM tabela WHERE condicao;"
        ));
    }

    #[test]
    fn join_vira_trecho_no_meio_da_instrucao() {
        let items = run("SELECT * FROM clientes join", AUTO);
        let snippet = items.iter().find(|i| i.kind == Some(CompletionItemKind::SNIPPET)).expect("snippet join");
        assert!(matches!(
            &snippet.text_edit,
            Some(CompletionTextEdit::Edit(edit)) if edit.new_text == "JOIN tabela ON condicao"
        ));
        assert!(items.iter().all(|i| i.kind != Some(CompletionItemKind::SNIPPET) || i.label == "join"));
    }

    #[test]
    fn script_with_parse_error_does_not_suggest() {
        assert!(labels("CREATE PROCEDURE p() BEGIN SELECT 1; END;\nSELECT cl", AUTO).is_empty());
    }
}
