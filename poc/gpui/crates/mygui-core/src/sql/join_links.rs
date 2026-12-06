//! De onde vêm as colunas de um `SELECT` quando o servidor não diz: coluna de subconsulta ou
//! calculada. O próprio SQL ainda conta algo: `LEFT JOIN sentence s ON s.id = j.sentence_id` diz
//! que a coluna `j.sentence_id` do resultado aponta para `sentence.id`.
use std::collections::HashMap;

use super::format::{Token, TokenKind, lex};

/// Um item da lista do `SELECT` mais externo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectItem {
    /// A expressão sem espaços, sem comentários, em minúsculas fora das strings e sem crases.
    pub expr: String,
    /// `alias.coluna` ou `coluna` simples: (alias, coluna).
    pub column: Option<(Option<String>, String)>,
}

/// Coluna do resultado (posição) que um `ON x = alias.coluna` liga a uma tabela real.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinLink {
    pub column: usize,
    pub db: Option<String>,
    pub table: String,
    pub ref_column: String,
}

fn word(t: &Token, w: &str) -> bool {
    t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case(w)
}

fn op(t: &Token, o: &str) -> bool {
    t.kind == TokenKind::Op && t.text == o
}

fn name(t: &Token) -> Option<String> {
    match t.kind {
        TokenKind::Word if !t.text.starts_with('@') => Some(t.text.to_string()),
        TokenKind::Id => Some(t.text.trim_matches('`').replace("``", "`")),
        _ => None,
    }
}

fn normalize(tokens: &[Token]) -> String {
    let mut out = String::new();
    for t in tokens {
        match t.kind {
            TokenKind::Str => out.push_str(t.text),
            _ => out.push_str(&name(t).unwrap_or_else(|| t.text.to_string()).to_lowercase()),
        }
        // separa palavras vizinhas (`cast(x as unsigned)`), não `a.b` nem `f(x)`
        out.push(' ');
    }
    let squeezed: Vec<&str> = out.split(' ').filter(|s| !s.is_empty()).collect();
    squeezed.join(" ").replace(" . ", ".").replace(" ( ", "(").replace(" )", ")").replace("( ", "(")
}

/// Divide `tokens` nas vírgulas (ou no que `sep` aceitar) fora de parênteses.
fn split_top<'a, 'b>(tokens: &'b [Token<'a>], sep: impl Fn(&Token) -> bool) -> Vec<&'b [Token<'a>]> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (i, t) in tokens.iter().enumerate() {
        if op(t, "(") {
            depth += 1;
        } else if op(t, ")") {
            depth -= 1;
        } else if depth == 0 && sep(t) {
            out.push(&tokens[start..i]);
            start = i + 1;
        }
    }
    out.push(&tokens[start..]);
    out
}

/// Tira parênteses que envolvem a expressão toda: `((a = b))` → `a = b`.
fn unwrap_parens<'a, 'b>(mut tokens: &'b [Token<'a>]) -> &'b [Token<'a>] {
    while tokens.len() >= 2 && op(&tokens[0], "(") && op(&tokens[tokens.len() - 1], ")") {
        let mut depth = 0;
        let whole = tokens.iter().enumerate().all(|(i, t)| {
            if op(t, "(") {
                depth += 1;
            } else if op(t, ")") {
                depth -= 1;
            }
            depth > 0 || i == tokens.len() - 1
        });
        if !whole {
            break;
        }
        tokens = &tokens[1..tokens.len() - 1];
    }
    tokens
}

/// `alias.coluna` ou `coluna`.
fn plain_column(tokens: &[Token]) -> Option<(Option<String>, String)> {
    match tokens {
        [c] => Some((None, name(c)?)),
        [q, dot, c] if op(dot, ".") => Some((Some(name(q)?), name(c)?)),
        [_, d1, q, d2, c] if op(d1, ".") && op(d2, ".") => Some((Some(name(q)?), name(c)?)),
        _ => None,
    }
}

/// Partes da instrução no nível de fora: (lista do SELECT, cláusula FROM).
fn outer_parts<'a>(tokens: &'a [Token<'a>]) -> Option<(&'a [Token<'a>], &'a [Token<'a>])> {
    if !word(tokens.first()?, "select") {
        return None;
    }
    let (mut depth, mut from, mut end) = (0i32, None, tokens.len());
    for (i, t) in tokens.iter().enumerate() {
        if op(t, "(") {
            depth += 1;
        } else if op(t, ")") {
            depth -= 1;
        } else if depth == 0 && i > 0 {
            if from.is_none() && word(t, "from") {
                from = Some(i);
            } else if word(t, "union") || word(t, "intersect") || word(t, "except") {
                return None;
            } else if from.is_some()
                && ["where", "group", "order", "having", "limit", "window", "for", "lock", "into"]
                    .iter()
                    .any(|w| word(t, w))
                || op(t, ";")
            {
                end = i;
                break;
            }
        }
    }
    let from = from?;
    Some((&tokens[1..from], &tokens[from + 1..end]))
}

const MODIFIERS: &[&str] =
    &["distinct", "all", "distinctrow", "straight_join", "sql_calc_found_rows", "sql_no_cache", "high_priority"];

/// Os itens do `SELECT` mais externo, na ordem das colunas do resultado. `None` se a instrução não
/// é um `SELECT` simples de ler (com `*`, `UNION`, `WITH`…), porque aí as posições não batem.
pub fn select_items(sql: &str) -> Option<Vec<SelectItem>> {
    let tokens: Vec<Token> = lex(sql).into_iter().filter(|t| t.kind != TokenKind::Comment).collect();
    let (mut list, _) = outer_parts(&tokens)?;
    while list.first().is_some_and(|t| MODIFIERS.iter().any(|m| word(t, m))) {
        list = &list[1..];
    }
    let mut out = Vec::new();
    for item in split_top(list, |t| op(t, ",")) {
        if item.iter().any(|t| op(t, "*")) && plain_star(item) {
            return None;
        }
        let expr = strip_alias(item);
        if expr.is_empty() {
            return None;
        }
        out.push(SelectItem { expr: normalize(expr), column: plain_column(expr) });
    }
    Some(out)
}

fn plain_star(item: &[Token]) -> bool {
    matches!(item, [s] if op(s, "*")) || matches!(item, [.., d, s] if op(d, ".") && op(s, "*"))
}

/// A expressão sem o `AS alias` (ou o alias sem `AS`: `s.in_batch lote`, `CASE … END diag`).
fn strip_alias<'a, 'b>(item: &'b [Token<'a>]) -> &'b [Token<'a>] {
    if let [rest @ .., a, _] = item
        && word(a, "as")
    {
        return rest;
    }
    if let [.., prev, last] = item {
        let alias = last.kind == TokenKind::Id
            || (last.kind == TokenKind::Word && !last.text.starts_with('@') && !super::format::is_keyword(last.text));
        let value_end =
            op(prev, ")") || matches!(prev.kind, TokenKind::Word | TokenKind::Id | TokenKind::Num | TokenKind::Str);
        if alias && value_end {
            return &item[..item.len() - 1];
        }
    }
    item
}

/// Alias (minúsculo) → (banco, tabela) real; `None` para subconsulta.
type Aliases = HashMap<String, Option<(Option<String>, String)>>;

/// Aliases do `FROM` → tabela real (`None` para subconsulta), e as condições dos `ON`.
fn from_clause<'a, 'b>(from: &'b [Token<'a>]) -> (Aliases, Vec<&'b [Token<'a>]>) {
    let mut aliases = HashMap::new();
    let mut conditions = Vec::new();
    let mut i = 0;
    let mut expect_table = true;
    while i < from.len() {
        let t = &from[i];
        if op(t, ",") || word(t, "join") || word(t, "straight_join") {
            expect_table = true;
            i += 1;
            continue;
        }
        if word(t, "on") {
            let start = i + 1;
            let (mut depth, mut j) = (0i32, start);
            while j < from.len() {
                let u = &from[j];
                if op(u, "(") {
                    depth += 1;
                } else if op(u, ")") {
                    depth -= 1;
                } else if depth == 0
                    && (op(u, ",")
                        || ["join", "left", "right", "inner", "cross", "natural", "straight_join"]
                            .iter()
                            .any(|w| word(u, w)))
                {
                    break;
                }
                j += 1;
            }
            conditions.push(&from[start..j]);
            i = j;
            continue;
        }
        if expect_table {
            expect_table = false;
            let (target, next) = if op(t, "(") {
                let mut depth = 0;
                let mut j = i;
                while j < from.len() {
                    if op(&from[j], "(") {
                        depth += 1;
                    } else if op(&from[j], ")") {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                (None, j + 1)
            } else {
                match &from[i..] {
                    [d, dot, tb, ..] if op(dot, ".") => match (name(d), name(tb)) {
                        (Some(d), Some(tb)) => (Some((Some(d), tb)), i + 3),
                        _ => return (aliases, conditions),
                    },
                    [tb, ..] => match name(tb) {
                        Some(tb) => (Some((None, tb)), i + 1),
                        None => return (aliases, conditions),
                    },
                    [] => break,
                }
            };
            let mut k = next;
            if from.get(k).is_some_and(|t| word(t, "as")) {
                k += 1;
            }
            let alias = from
                .get(k)
                .filter(|t| {
                    t.kind == TokenKind::Id || (t.kind == TokenKind::Word && !super::format::is_keyword(t.text))
                })
                .and_then(name);
            match alias {
                Some(a) => {
                    aliases.insert(a.to_lowercase(), target);
                    i = k + 1;
                }
                None => {
                    if let Some((_, tb)) = &target {
                        aliases.insert(tb.to_lowercase(), target.clone());
                    }
                    i = next;
                }
            }
            continue;
        }
        i += 1;
    }
    (aliases, conditions)
}

/// Colunas do resultado que um `ON a.coluna = expressão` liga a uma tabela real: a expressão é a
/// mesma de um item do `SELECT` (`j.sentence_id`, ou até um `CAST(...)` inteiro). Só para
/// colunas cujo item não vem da própria tabela.
pub fn join_links(sql: &str) -> Vec<JoinLink> {
    let Some(items) = select_items(sql) else { return vec![] };
    let tokens: Vec<Token> = lex(sql).into_iter().filter(|t| t.kind != TokenKind::Comment).collect();
    let Some((_, from)) = outer_parts(&tokens) else { return vec![] };
    let (aliases, conditions) = from_clause(from);
    let mut out: Vec<JoinLink> = Vec::new();
    for cond in conditions {
        for part in split_top(unwrap_parens(cond), |t| word(t, "and")) {
            let part = unwrap_parens(part);
            let sides = split_top(part, |t| op(t, "="));
            let [left, right] = sides.as_slice() else { continue };
            let (left, right) = (unwrap_parens(left), unwrap_parens(right));
            for (key, other) in [(left, right), (right, left)] {
                let Some((Some(q), col)) = plain_column(key) else { continue };
                let Some(Some((db, table))) = aliases.get(&q.to_lowercase()) else { continue };
                let other = normalize(other);
                for (i, item) in items.iter().enumerate() {
                    if item.expr == other && !out.iter().any(|l| l.column == i) {
                        out.push(JoinLink { column: i, db: db.clone(), table: table.clone(), ref_column: col.clone() });
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUERY: &str = r#"SELECT
  j.id AS job_id,
  j.sentence_id as sentenca_id,
  s.sentence AS codigo_sentenca,
  c.name AS cliente,
  IF(j.reserved_at IS NULL, 'aguardando', 'rodando') AS situacao_job,
  CASE WHEN j.reserved_at IS NOT NULL THEN 'x' ELSE 'y' END AS diagnostico,
  s.in_batch lote
FROM (
  SELECT id, CAST(REGEXP_REPLACE(cmd, '(?s)^.*id";(?:s:[0-9]+:"|i:)([0-9]+).*$', '$1') AS UNSIGNED) AS sentence_id
  FROM (SELECT id, payload AS cmd FROM jobs) x
) j
LEFT JOIN sentence s ON s.id = j.sentence_id
LEFT JOIN app.client AS c ON c.id = s.client_id
LEFT JOIN status st ON st.id = s.status_id
ORDER BY sentenca_executando;"#;

    #[test]
    fn itens_do_select_externo() {
        let items = select_items(QUERY).unwrap();
        assert_eq!(items.len(), 7);
        assert_eq!(items[0].column, Some((Some("j".into()), "id".into())));
        assert_eq!(items[1].expr, "j.sentence_id");
        assert_eq!(items[4].column, None);
        assert_eq!(items[6].column, Some((Some("s".into()), "in_batch".into())));
        assert_eq!(select_items("SELECT * FROM t"), None);
        assert_eq!(select_items("SELECT a.*, b.x FROM a JOIN b"), None);
        assert_eq!(select_items("SELECT 1 UNION SELECT 2"), None);
        assert_eq!(select_items("SELECT a * 2 AS dobro FROM t").unwrap()[0].expr, "a * 2");
    }

    #[test]
    fn liga_a_coluna_da_subconsulta_pelo_on() {
        let links = join_links(QUERY);
        assert_eq!(links, [JoinLink { column: 1, db: None, table: "sentence".into(), ref_column: "id".into() }]);
    }

    #[test]
    fn liga_expressao_calculada_igual_a_do_on() {
        let sql = "SELECT jobs.id AS job_id, cast(regexp_replace(jobs.payload, 'a', '$1') AS unsigned) AS id_sentenca \
                   FROM jobs LEFT JOIN sentence s ON((s.id = CAST(REGEXP_REPLACE(jobs.payload, 'a', '$1') AS UNSIGNED))) \
                   WHERE 1";
        assert_eq!(
            join_links(sql),
            [JoinLink { column: 1, db: None, table: "sentence".into(), ref_column: "id".into() }]
        );
    }

    #[test]
    fn banco_e_crases_na_tabela_do_join() {
        let sql = "SELECT o.cliente_id FROM pedidos o JOIN `app`.`clientes` AS `c` ON `c`.`id` = o.cliente_id";
        assert_eq!(
            join_links(sql),
            [JoinLink { column: 0, db: Some("app".into()), table: "clientes".into(), ref_column: "id".into() }]
        );
    }
}
