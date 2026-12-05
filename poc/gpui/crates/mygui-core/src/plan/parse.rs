use serde_json::{Map, Value};

use super::PlanError;
use super::cost::analyze;
use super::json::*;
use super::layout::layout;
use super::model::*;

const OPS: [(&str, &str); 11] = [
    ("ordering_operation", "ORDER BY"),
    ("grouping_operation", "GROUP BY"),
    ("duplicates_removal", "DISTINCT"),
    ("windowing", "WINDOW"),
    ("buffer_result", "BUFFER RESULT"),
    ("union_result", "UNION"),
    ("intersect_result", "INTERSECT"),
    ("except_result", "EXCEPT"),
    ("filesort", "ORDER BY"),
    ("temporary_table", "TABELA TEMPORÁRIA"),
    ("read_sorted_file", "LER ORDENADO"),
];
const SUBK: [(&str, &str); 8] = [
    ("attached_subqueries", "subquery na condição"),
    ("optimized_away_subqueries", "subquery otimizada"),
    ("having_subqueries", "subquery no HAVING"),
    ("select_list_subqueries", "subquery no SELECT"),
    ("order_by_subqueries", "subquery no ORDER BY"),
    ("group_by_subqueries", "subquery no GROUP BY"),
    ("update_value_subqueries", "subquery no SET"),
    ("subqueries", "subquery"),
];

fn skipped(k: &str) -> bool {
    matches!(
        k,
        "cost_info"
            | "cost"
            | "select_id"
            | "message"
            | "table_name"
            | "used_columns"
            | "possible_keys"
            | "used_key_parts"
            | "ref"
            | "key"
            | "key_length"
            | "windows"
            | "query_specifications"
            | "attached_condition"
            | "sort_key"
            | "filesort_key"
            | "functions"
            | "filtered"
            | "loops"
    ) || k.strip_prefix("r_").is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        || k.strip_prefix("rows").is_some_and(|r| r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

#[derive(Default)]
struct Extra {
    frame: Option<String>,
    sub: bool,
    dependent: bool,
}

pub fn parse(json: &Value) -> Result<Plan, PlanError> {
    let qb = json.as_object().map(|o| o.get("query_block")).filter(|qb| truthy(*qb)).flatten();
    let Some(qb) = qb else {
        return Err(PlanError(
            "Formato de plano não reconhecido (esperado EXPLAIN FORMAT=JSON com query_block).".into(),
        ));
    };
    let mut root = block(qb, Extra::default());
    let total = analyze(&mut root);
    let (width, height) = layout(&mut root);
    Ok(Plan { root, total, width, height })
}

fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k)
}

fn block(qb: &Value, extra: Extra) -> Node {
    let id = present(get(qb, "select_id")).map_or("1".to_string(), js_string);
    let mut n = Node::new(Kind::Block, Some(format!("query_block #{id}")), qb.clone());
    n.est.cost = num(present(get(qb, "cost_info").and_then(|c| c.get("query_cost"))).or_else(|| get(qb, "cost")));
    n.frame = extra.frame;
    n.sub = extra.sub;
    n.dependent = extra.dependent;
    if let Some(b) = body(qb) {
        n.children.push(b);
    }
    if truthy(get(qb, "message")) {
        n.children.push(Node::new(Kind::Msg, Some(js_string(&qb["message"])), qb.clone()));
    }
    subs(qb, &mut n);
    n
}

fn op(title: &str, x: &Value) -> Node {
    let mut n = Node::new(Kind::Op, Some(title.into()), x.clone());
    if truthy(get(x, "using_filesort")) {
        n.flags.push("filesort".into());
    }
    if truthy(get(x, "using_temporary_table")) || truthy(get(x, "temporary_table")) {
        n.flags.push("tabela temporária".into());
    }
    if truthy(get(x, "sort_key")) {
        n.detail = Some(js_string(&x["sort_key"]));
    }
    let sort_cost = get(x, "cost_info").and_then(|c| c.get("sort_cost"));
    if truthy(sort_cost) {
        n.est.cost = num(sort_cost);
    }
    if let Some(Value::Array(specs)) = get(x, "query_specifications") {
        for s in specs {
            let qb = get(s, "query_block").filter(|v| truthy(Some(v))).unwrap_or(s);
            if is_object(Some(qb)) {
                n.children.push(block(qb, Extra::default()));
            }
        }
    } else {
        // como a v1: `typeof === 'object'`, então um array vira o próprio conteúdo (sem nó extra)
        let inner = match get(x, "temporary_table") {
            Some(t) if is_object(Some(t)) => t,
            _ => x,
        };
        if let Some(b) = body(inner) {
            n.children.push(b);
        }
    }
    subs(x, &mut n);
    n
}

fn body(o: &Value) -> Option<Node> {
    if let Value::Array(list) = o {
        return seq(list);
    }
    for (k, title) in OPS {
        let Some(x) = get(o, k).filter(|x| truthy(Some(x)) && is_object(Some(x))) else { continue };
        if let Value::Array(list) = x {
            let mut n = Node::new(Kind::Op, Some(title.into()), x.clone());
            if let Some(c) = seq(list) {
                n.children.push(c);
            }
            return Some(n);
        }
        let mut n = op(title, x);
        if k == "filesort" && !n.flags.iter().any(|f| f == "filesort") {
            n.flags.insert(0, "filesort".into());
        }
        return Some(n);
    }
    if truthy(get(o, "nested_loop")) {
        return match &o["nested_loop"] {
            Value::Array(list) => seq(list),
            _ => None,
        };
    }
    if truthy(get(o, "table")) {
        return Some(table(&o["table"]));
    }
    if truthy(get(o, "block-nl-join")) {
        return item(o);
    }
    if truthy(get(o, "query_block")) {
        return Some(block(&o["query_block"], Extra::default()));
    }
    // Chave desconhecida com conteúdo: vira uma operação genérica em vez de sumir do diagrama.
    let Value::Object(map) = o else { return None };
    for (k, x) in map {
        if truthy(Some(x)) && is_object(Some(x)) && !skipped(k) && !SUBK.iter().any(|(s, _)| s == k) {
            let title: String =
                k.split(['_', '-']).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ").to_uppercase();
            let mut n = Node::new(Kind::Op, Some(title), x.clone());
            if let Some(c) = body(x) {
                n.children.push(c);
            }
            subs(x, &mut n);
            return Some(n);
        }
    }
    None
}

fn item(x: &Value) -> Option<Node> {
    if !matches!(x, Value::Object(_) | Value::Array(_)) {
        return None;
    }
    if truthy(get(x, "table")) {
        return Some(table(&x["table"]));
    }
    if let Some(b) = get(x, "block-nl-join").filter(|b| truthy(Some(b))) {
        let empty = Value::Object(Map::new());
        let t_raw = get(b, "table").filter(|t| truthy(Some(t))).unwrap_or(&empty);
        let mut t = table(t_raw);
        let join_type = get(b, "join_type").filter(|j| truthy(Some(j))).map(js_string);
        t.flags.push(match &join_type {
            Some(j) => format!("join buffer ({j})"),
            None => "join buffer".into(),
        });
        t.buffer = Some(join_type.unwrap_or_else(|| "BNL".into()));
        if truthy(get(b, "attached_condition")) && t.cond.is_none() {
            t.cond = Some(js_string(&b["attached_condition"]));
        }
        return Some(t);
    }
    body(x)
}

fn join_label(c: &Node) -> String {
    let buffer = get(&c.raw, "using_join_buffer")
        .filter(|v| truthy(Some(v)))
        .map(js_string)
        .or_else(|| c.buffer.clone())
        .unwrap_or_default();
    let lower = buffer.to_lowercase();
    let j = if lower.contains("hash") {
        "hash join"
    } else if lower.contains("batched") {
        "batched key access"
    } else if !buffer.is_empty() {
        "block nested loop"
    } else {
        "nested loop"
    };
    let suffix = if truthy(get(&c.raw, "not_exists")) {
        " · anti"
    } else if truthy(get(&c.raw, "first_match")) {
        " · semi"
    } else {
        ""
    };
    format!("{j}{suffix}")
}

fn seq(list: &[Value]) -> Option<Node> {
    let mut items: Vec<Node> = list.iter().filter_map(item).collect();
    match items.len() {
        0 => None,
        1 => items.pop(),
        _ => {
            let mut n = Node::new(Kind::Nl, None, Value::Array(list.to_vec()));
            n.joins = items[1..].iter().map(join_label).collect();
            n.children = items;
            Some(n)
        }
    }
}

fn table(t: &Value) -> Node {
    if !truthy(get(t, "table_name")) && truthy(get(t, "message")) {
        return Node::new(Kind::Msg, Some(js_string(&t["message"])), t.clone());
    }
    let empty = Value::Object(Map::new());
    let ci = get(t, "cost_info").filter(|c| truthy(Some(c))).unwrap_or(&empty);
    let scan = num(present(get(t, "rows_examined_per_scan")).or_else(|| get(t, "rows")));
    let filtered = num(get(t, "filtered"));
    let rows = num(get(t, "rows_produced_per_join")).or(match (scan, filtered) {
        (Some(s), Some(f)) => Some(s * f / 100.0),
        _ => scan,
    });
    let (read, eval) = (present(get(ci, "read_cost")), present(get(ci, "eval_cost")));
    let zero_nan = |x: Option<f64>| x.filter(|v| *v != 0.0 && !v.is_nan()).unwrap_or(0.0);
    let cost = if read.is_some() || eval.is_some() {
        Some(zero_nan(num(read)) + zero_nan(num(eval)))
    } else {
        num(get(t, "cost"))
    };
    let title = get(t, "table_name").filter(|v| truthy(Some(v))).map_or("?".into(), js_string);
    let mut n = Node::new(Kind::Table, Some(title.clone()), t.clone());
    n.access = present(get(t, "access_type")).map(js_string);
    n.key = present(get(t, "key")).map(js_string);
    n.cond = get(t, "attached_condition").filter(|v| truthy(Some(v))).map(js_string);
    n.est = Est {
        rows,
        scan,
        filtered,
        cost,
        read: num(read),
        eval: num(eval),
        prefix: num(get(ci, "prefix_cost")),
        data: present(get(ci, "data_read_per_join")).cloned(),
    };
    if truthy(get(t, "using_index")) {
        n.flags.push("índice de cobertura".into());
    }
    if truthy(get(t, "using_index_condition")) || truthy(get(t, "index_condition")) {
        n.flags.push("index condition pushdown".into());
    }
    if truthy(get(t, "using_join_buffer")) {
        n.flags.push(format!("join buffer ({})", js_string(&t["using_join_buffer"])));
    }
    if truthy(get(t, "using_temporary_table")) {
        n.flags.push("tabela temporária".into());
    }
    if truthy(get(t, "using_filesort")) {
        n.flags.push("filesort".into());
    }
    let m = get(t, "materialized_from_subquery").filter(|v| truthy(Some(v))).or_else(|| get(t, "materialized"));
    if let Some(m) = m.filter(|m| truthy(get(m, "query_block"))) {
        n.derived = true;
        let dependent = truthy(get(m, "dependent"));
        let name = get(t, "table_name").filter(|v| truthy(Some(v))).map_or(String::new(), js_string);
        let kind = if dependent { "derivada DEPENDENTE " } else { "tabela derivada " };
        n.children.push(block(
            &m["query_block"],
            Extra { frame: Some(format!("{kind}{name} (materializada)")), sub: false, dependent },
        ));
    }
    subs(t, &mut n);
    n
}

fn subs(o: &Value, n: &mut Node) {
    for (k, label) in SUBK {
        let Some(Value::Array(list)) = get(o, k) else { continue };
        for s in list {
            let qb = [
                get(s, "query_block"),
                get(s, "materialized").and_then(|m| get(m, "query_block")),
                get(s, "expression_cache").and_then(|e| get(e, "subquery")).and_then(|q| get(q, "query_block")),
            ]
            .into_iter()
            .find(|v| truthy(*v))
            .flatten();
            let Some(qb) = qb else { continue };
            let dependent = truthy(get(s, "dependent"));
            let id = present(get(qb, "select_id")).map_or(String::new(), js_string);
            let frame = format!("{} #{id}", if dependent { "subquery DEPENDENTE" } else { label });
            n.children.push(block(qb, Extra { frame: Some(frame), sub: true, dependent }));
        }
    }
}

#[cfg(test)]
mod tests {

    /// `temporary_table` em array sai como o conteúdo direto, sem o nó "TABELA TEMPORÁRIA" (v1).
    #[test]
    fn temporary_table_em_array_nao_cria_no_extra() {
        let json = serde_json::json!({
            "query_block": {
                "select_id": 1,
                "ordering_operation": {
                    "using_filesort": false,
                    "temporary_table": [
                        { "table": { "table_name": "t", "access_type": "ALL" } }
                    ]
                }
            }
        });
        let p = crate::plan::parse(&json).unwrap();
        assert!(p.nodes().iter().all(|(n, _)| n.title.as_deref() != Some("TABELA TEMPORÁRIA")));
        assert!(p.nodes().iter().any(|(n, _)| n.title.as_deref() == Some("t")));
    }
}
