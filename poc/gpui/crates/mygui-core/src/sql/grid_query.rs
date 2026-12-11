//! Reescrita segura de `SELECT` para aplicar filtros (`WHERE`) e ordenação (`ORDER BY`) da
//! grade no servidor ou no editor SQL (#33).
use crate::column_filter::ident;

use super::lexer::{Quotes, char_at, directive, quoted, trivia};
use super::{is_single_read_only, simple_select};

#[derive(Debug, Clone)]
struct Clause {
    kind: ClauseKind,
    start: usize,
    body_start: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClauseKind {
    Where,
    OrderBy,
    Limit,
    Lock,
}

/// Aplica `predicates` (`WHERE`) e/ou `order_by` (`(coluna, asc)`) a `sql` quando for uma única
/// consulta `SELECT` ou `WITH` de leitura. Devolve `None` se a instrução não aceita `WHERE`/`ORDER BY`
/// (ex.: `SHOW`, `DESCRIBE`, `EXPLAIN`, múltiplas instruções).
pub fn apply_grid_clauses(sql: &str, predicates: &[String], order_by: Option<(&str, bool)>) -> Option<String> {
    if !is_single_read_only(sql) {
        return None;
    }
    if predicates.is_empty() && order_by.is_none() {
        return Some(sql.to_string());
    }
    let words = top_level_words(sql);
    let first = words.first()?.2.to_ascii_lowercase();
    if first != "select" && first != "with" {
        return None;
    }
    let (body_end, has_semi) = strip_trailing_semicolon(sql);
    let order_clause = order_by.map(|(col, asc)| {
        let dir = if asc { "ASC" } else { "DESC" };
        format!("ORDER BY {} {dir}", ident(col))
    });
    let joined_preds = (!predicates.is_empty()).then(|| predicates.join(" AND "));

    if simple_select(sql).is_some() {
        let clauses = find_clauses(&words, body_end);
        let rewritten = rewrite_simple(&sql[..body_end], &clauses, joined_preds.as_deref(), order_clause.as_deref());
        return Some(if has_semi { format!("{rewritten};") } else { rewritten });
    }

    let inner = sql[..body_end].trim();
    let mut out = format!("SELECT * FROM (\n{inner}\n) AS _mygui_q");
    if let Some(preds) = &joined_preds {
        out.push_str("\nWHERE ");
        out.push_str(preds);
    }
    if let Some(order) = &order_clause {
        out.push('\n');
        out.push_str(order);
    }
    if has_semi {
        out.push(';');
    }
    Some(out)
}

fn strip_trailing_semicolon(sql: &str) -> (usize, bool) {
    let trimmed = sql.trim_end();
    match trimmed.strip_suffix(';') {
        Some(before) => (before.len(), true),
        None => (trimmed.len(), false),
    }
}

/// Palavras no nível 0 de parênteses, ignorando comentários e textos entre aspas.
fn top_level_words(sql: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut depth = 0usize;
    while i < sql.len() {
        if let Some(end) = trivia(sql, i) {
            i = end;
            continue;
        }
        if let Some((end, _)) = directive(sql, i, Quotes::Escape) {
            i = end;
            continue;
        }
        if let Some(end) = quoted(sql, i, Quotes::Escape) {
            i = end;
            continue;
        }
        let Some(c) = char_at(sql, i) else { break };
        match c {
            '(' => {
                depth += 1;
                i += 1;
            }
            ')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ if c.is_ascii_alphanumeric() || c == '_' || c == '$' => {
                let start = i;
                while let Some(ch) = char_at(sql, i).filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '$')
                {
                    i += ch.len_utf8();
                }
                if depth == 0 {
                    out.push((start, i, sql[start..i].to_string()));
                }
            }
            _ => i += c.len_utf8(),
        }
    }
    out
}

fn find_clauses(words: &[(usize, usize, String)], body_end: usize) -> Vec<Clause> {
    let mut clauses = Vec::new();
    let mut idx = 0;
    while idx < words.len() {
        let (start, end, word) = &words[idx];
        if *start >= body_end {
            break;
        }
        let lower = word.to_ascii_lowercase();
        match lower.as_str() {
            "where" => {
                clauses.push(Clause { kind: ClauseKind::Where, start: *start, body_start: *end });
            }
            "order" if words.get(idx + 1).is_some_and(|w| w.2.eq_ignore_ascii_case("by")) => {
                let by_end = words[idx + 1].1;
                clauses.push(Clause { kind: ClauseKind::OrderBy, start: *start, body_start: by_end });
                idx += 1;
            }
            "limit" => {
                clauses.push(Clause { kind: ClauseKind::Limit, start: *start, body_start: *end });
            }
            "for" | "lock" => {
                clauses.push(Clause { kind: ClauseKind::Lock, start: *start, body_start: *end });
            }
            _ => {}
        }
        idx += 1;
    }
    clauses
}

fn clause_end(clauses: &[Clause], kind: ClauseKind, body_end: usize) -> Option<(usize, usize, usize)> {
    let pos = clauses.iter().position(|c| c.kind == kind)?;
    let next = clauses.get(pos + 1).map_or(body_end, |c| c.start);
    Some((clauses[pos].start, clauses[pos].body_start, next))
}

fn rewrite_simple(body: &str, clauses: &[Clause], preds: Option<&str>, order: Option<&str>) -> String {
    let body_end = body.len();
    let where_span = clause_end(clauses, ClauseKind::Where, body_end);
    let order_span = clause_end(clauses, ClauseKind::OrderBy, body_end);
    let limit_pos =
        clauses.iter().find(|c| matches!(c.kind, ClauseKind::Limit | ClauseKind::Lock)).map_or(body_end, |c| c.start);

    // Monta as peças em ordem: prefixo antes de WHERE/ORDER/LIMIT, WHERE, ORDER BY, sufixo (LIMIT…)
    let prefix_end = where_span.map(|s| s.0).or_else(|| order_span.map(|s| s.0)).unwrap_or(limit_pos);

    let raw_prefix = &body[..prefix_end];
    let mut out = raw_prefix.trim_end().to_string();
    let mut first_sep = if raw_prefix[out.len()..].contains('\n') { "\n" } else { " " };
    let mut push_clause = |clause: &str| {
        out.push_str(first_sep);
        out.push_str(clause);
        first_sep = " ";
    };

    match (where_span, preds) {
        (Some((_, b_start, end)), Some(new_preds)) => {
            let orig = body[b_start..end].trim();
            push_clause(&format!("WHERE ({orig}) AND {new_preds}"));
        }
        (Some((start, _, end)), None) => push_clause(body[start..end].trim()),
        (None, Some(new_preds)) => push_clause(&format!("WHERE {new_preds}")),
        (None, None) => {}
    }

    if let Some(new_order) = order {
        push_clause(new_order);
    } else if let Some((start, _, end)) = order_span {
        push_clause(body[start..end].trim());
    }

    let suffix = body[limit_pos..].trim_start();
    if !suffix.is_empty() {
        push_clause(suffix);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_select_ganha_where_e_order_by_preservando_limit_e_ponto_virgula() {
        let sql = "SELECT * FROM clientes LIMIT 200;";
        let preds = vec!["`uf` = 'SP'".into()];
        assert_eq!(
            apply_grid_clauses(sql, &preds, Some(("nome", true))).as_deref(),
            Some("SELECT * FROM clientes WHERE `uf` = 'SP' ORDER BY `nome` ASC LIMIT 200;")
        );
    }

    #[test]
    fn simple_select_preserva_where_com_or_entre_parenteses_e_troca_order_by() {
        let sql = "SELECT id, nome FROM clientes WHERE uf = 'SP' OR uf = 'RJ' ORDER BY id DESC LIMIT 50";
        let preds = vec!["`ativo` = 1".into()];
        assert_eq!(
            apply_grid_clauses(sql, &preds, Some(("nome", false))).as_deref(),
            Some(
                "SELECT id, nome FROM clientes WHERE (uf = 'SP' OR uf = 'RJ') AND `ativo` = 1 ORDER BY `nome` DESC LIMIT 50"
            )
        );
    }

    #[test]
    fn ignora_where_e_order_by_em_comentarios_e_strings() {
        let sql = "SELECT * FROM pedidos -- WHERE fake\nWHERE nota = 'ORDER BY x' LIMIT 10";
        let preds = vec!["`id` = 5".into()];
        assert_eq!(
            apply_grid_clauses(sql, &preds, None).as_deref(),
            Some("SELECT * FROM pedidos -- WHERE fake\nWHERE (nota = 'ORDER BY x') AND `id` = 5 LIMIT 10")
        );
    }

    #[test]
    fn consulta_com_join_ou_cte_usa_wrapper_seguro() {
        let sql = "SELECT u.id, p.total FROM usuarios u JOIN pedidos p ON p.user_id = u.id;";
        let preds = vec!["`total` >= 100".into()];
        assert_eq!(
            apply_grid_clauses(sql, &preds, Some(("total", false))).as_deref(),
            Some(
                "SELECT * FROM (\nSELECT u.id, p.total FROM usuarios u JOIN pedidos p ON p.user_id = u.id\n) AS _mygui_q\nWHERE `total` >= 100\nORDER BY `total` DESC;"
            )
        );

        let cte = "WITH x AS (SELECT 1 AS n) SELECT * FROM x";
        assert!(apply_grid_clauses(cte, &preds, None).unwrap().contains("AS _mygui_q\nWHERE `total` >= 100"));
    }

    #[test]
    fn recusa_comandos_sem_where_ou_escritas() {
        let preds = vec!["`a` = 1".into()];
        assert_eq!(apply_grid_clauses("SHOW TABLES", &preds, None), None);
        assert_eq!(apply_grid_clauses("DESCRIBE clientes", &preds, None), None);
        assert_eq!(apply_grid_clauses("DELETE FROM clientes", &preds, None), None);
        assert_eq!(apply_grid_clauses("SELECT 1; SELECT 2", &preds, None), None);
    }
}
