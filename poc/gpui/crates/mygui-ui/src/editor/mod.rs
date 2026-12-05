//! O editor SQL: destaque (tree-sitter), autocomplete e recolhimento pelas regras da v1.
mod completion;

pub use completion::SqlCompletion;

use std::collections::HashMap;

use gpui_kit::component::input::FoldRange;
use mygui_core::sql::Document;

/// O que o editor tira do texto a cada mudança: as setas de recolher e, se o script não dá para
/// dividir em instruções (rotina sem `DELIMITER`, por exemplo), a mensagem do erro.
pub struct Analysis {
    pub folds: Vec<FoldRange>,
    pub error: Option<String>,
}

/// Lê o texto uma vez só para as duas coisas.
pub fn analyze(text: &str) -> Analysis {
    let doc = Document::new(text);
    let error = doc.error().map(|e| e.0.clone());
    let Some(folds) = doc.folds() else { return Analysis { folds: vec![], error } };
    let line = |pos: usize| doc.line_starts.partition_point(|&s| s <= pos) - 1;
    let mut folds: Vec<FoldRange> = folds
        .iter()
        .map(|(&from, &(_, to))| (line(from), line(to.saturating_sub(1).max(from))))
        .filter(|(a, b)| b > a)
        .map(|(a, b)| FoldRange::new(a, b))
        .collect();
    folds.sort_by_key(|r| r.start_line);
    Analysis { folds, error }
}

/// Setas de recolher pelas regras da v1 (`tests/spec/fold.json`): uma por instrução de várias
/// linhas. O GPUI recolhe por linha inteira; o CodeMirror da v1, até o `;`.
pub fn fold_ranges(text: &str) -> Vec<FoldRange> {
    analyze(text).folds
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
    fn rotina_sem_delimiter_marca_erro_e_sem_recolher() {
        let a = analyze("CREATE PROCEDURE p() BEGIN\n  SELECT 1;\nEND;");
        assert!(a.error.as_deref().is_some_and(|e| e.contains("DELIMITER")), "{:?}", a.error);
        assert!(a.folds.is_empty());
    }

    #[test]
    fn script_valido_nao_tem_erro() {
        assert_eq!(analyze("select 1;\nselect\n  2\nfrom t;").error, None);
        let a = analyze("DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; END$$\nDELIMITER ;");
        assert_eq!(a.error, None);
        assert_eq!(analyze("").error, None);
    }

    #[test]
    fn one_fold_per_multiline_statement() {
        let r = fold_ranges("select 1;\nselect\n  2\nfrom t;\nselect 3;");
        assert_eq!(r.iter().map(|f| (f.start_line, f.end_line)).collect::<Vec<_>>(), vec![(1, 3)]);
    }
}
