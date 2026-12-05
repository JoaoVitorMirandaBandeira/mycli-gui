//! O editor SQL: destaque (tree-sitter), autocomplete e recolhimento pelas regras da v1.
mod completion;

pub use completion::SqlCompletion;

use std::collections::HashMap;

use gpui_kit::component::input::FoldRange;
use mygui_core::sql::Document;

/// Setas de recolher pelas regras da v1 (`tests/spec/fold.json`): uma por instrução de várias
/// linhas. O GPUI recolhe por linha inteira; o CodeMirror da v1, até o `;`.
pub fn fold_ranges(text: &str) -> Vec<FoldRange> {
    let doc = Document::new(text);
    let Some(folds) = doc.folds() else { return vec![] };
    let line = |pos: usize| doc.line_starts.partition_point(|&s| s <= pos) - 1;
    let mut out: Vec<FoldRange> = folds
        .iter()
        .map(|(&from, &(_, to))| (line(from), line(to.saturating_sub(1).max(from))))
        .filter(|(a, b)| b > a)
        .map(|(a, b)| FoldRange::new(a, b))
        .collect();
    out.sort_by_key(|r| r.start_line);
    out
}

fn from_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:from|join|update|into)\s+`?(\w+)`?(?:\s+(?:as\s+)?`?(\w+)`?)?")
            .expect("regex do FROM")
    })
}

/// alias → tabela, tirado do SQL (`FROM clientes c`, `JOIN pedidos AS p`). O diagrama mostra o
/// nome real da tabela e o alias ao lado, como a v1.
pub fn table_aliases(sql: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for c in from_re().captures_iter(sql) {
        if let Some(alias) = c.get(2) {
            let alias = alias.as_str();
            if !matches!(
                alias.to_lowercase().as_str(),
                "where" | "on" | "using" | "set" | "join" | "left" | "right" | "inner" | "group" | "order" | "limit"
            ) {
                out.insert(alias.to_lowercase(), c[1].to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_from_sql() {
        let a = table_aliases("SELECT * FROM clientes c JOIN pedidos AS p ON p.cliente_id = c.id WHERE 1");
        assert_eq!(a.get("c").map(String::as_str), Some("clientes"));
        assert_eq!(a.get("p").map(String::as_str), Some("pedidos"));
        assert!(table_aliases("SELECT * FROM entregas WHERE id = 1").is_empty());
    }

    #[test]
    fn one_fold_per_multiline_statement() {
        let r = fold_ranges("select 1;\nselect\n  2\nfrom t;\nselect 3;");
        assert_eq!(r.iter().map(|f| (f.start_line, f.end_line)).collect::<Vec<_>>(), vec![(1, 3)]);
    }
}
