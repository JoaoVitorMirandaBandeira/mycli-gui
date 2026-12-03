//! As fixtures da v1 (`tests/spec/` na raiz do repositório) rodando contra as regras da v2:
//! a mesma especificação, outra implementação.
use std::path::PathBuf;

use mygui_core::{plan, sql};
use serde_json::Value;

const CURSOR: char = '\u{2038}';

fn load(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../tests/spec").join(name);
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn build(doc: &Value) -> String {
    match doc {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            parts.iter().map(|p| p[0].as_str().unwrap().repeat(p[1].as_u64().unwrap() as usize)).collect()
        }
        _ => panic!("doc inválido"),
    }
}

fn with_cursor(doc: &Value) -> (String, usize) {
    let raw = build(doc);
    let pos = raw.find(CURSOR).expect("cursor");
    (raw.replacen(CURSOR, "", 1), pos)
}

fn name(c: &Value) -> &str {
    c["name"].as_str().unwrap()
}

#[test]
fn sql_statements() {
    for c in load("sql-statements.json").as_array().unwrap() {
        let text = c["sql"].as_str().unwrap();
        match (sql::statements(text), c.get("error")) {
            (Err(e), Some(err)) => assert!(e.0.contains(err.as_str().unwrap()), "{}: {e}", name(c)),
            (Ok(r), None) => {
                let got: Vec<&str> = r
                    .iter()
                    .map(|s| text[s.from..if s.to > s.body_end { s.to - s.delimiter.len() } else { s.to }].trim_end())
                    .collect();
                assert_eq!(serde_json::json!(got), c["statements"], "{}", name(c));
            }
            (got, _) => panic!("{}: {got:?}", name(c)),
        }
    }
}

#[test]
fn sql_command() {
    for c in load("sql-command.json").as_array().unwrap() {
        assert_eq!(sql::sql_command(c["sql"].as_str().unwrap()), c["command"].as_str().unwrap(), "{}", name(c));
    }
}

#[test]
fn statement_at() {
    for c in load("statement-at.json")["cases"].as_array().unwrap() {
        let (text, pos) = with_cursor(&c["doc"]);
        let doc = sql::Document::new(&text);
        match (doc.statement_at(pos), c.get("error")) {
            (Err(e), Some(err)) => assert_eq!(e.0, err.as_str().unwrap(), "{}", name(c)),
            (Ok(None), None) => assert!(c["statement"].is_null(), "{}", name(c)),
            (Ok(Some(s)), None) => {
                assert_eq!(&text[s.from..s.to], c["statement"].as_str().unwrap(), "{}", name(c));
                assert_eq!(s.delimiter, c["delimiter"].as_str().unwrap(), "{}", name(c));
            }
            (got, _) => panic!("{}: {got:?}", name(c)),
        }
    }
}

#[test]
fn fold() {
    let spec = load("fold.json");
    assert_eq!(sql::MAX_AUTO_SQL as u64, spec["limit"].as_u64().unwrap());
    for c in spec["cases"].as_array().unwrap() {
        let text = build(&c["doc"]);
        let doc = sql::Document::new(&text);
        let got: Vec<Value> = doc
            .line_starts
            .iter()
            .enumerate()
            .filter_map(|(i, &start)| {
                doc.fold_at(start).map(|(a, b)| serde_json::json!({"line": i + 1, "hidden": &text[a..b]}))
            })
            .collect();
        assert_eq!(Value::Array(got), c["folds"], "{}", name(c));
    }
}

/// `Number(x.toPrecision(6))` do JavaScript, que no empate escolhe o maior valor.
fn round(x: f64) -> f64 {
    if x.fract() == 0.0 || !x.is_finite() {
        return x;
    }
    // A expansão decimal exata (o Rust imprime todos os dígitos pedidos sem arredondar antes).
    let exact = format!("{:.60e}", x.abs());
    let (mantissa, exp) = exact.split_once('e').unwrap();
    let digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).map(|d| d - b'0').collect();
    let mut kept: u64 = digits[..6].iter().fold(0, |n, &d| n * 10 + d as u64);
    let rest = &digits[6..];
    let half = rest[0] > 5 || (rest[0] == 5 && rest[1..].iter().any(|&d| d > 0));
    let tie = rest[0] == 5 && rest[1..].iter().all(|&d| d == 0);
    if half || (tie && x > 0.0) {
        kept += 1;
    }
    let value: f64 = format!("{kept}e{}", exp.parse::<i32>().unwrap() - 5).parse().unwrap();
    value.copysign(x)
}

/// Todo número vira f64, para comparar 12441 com 12441.0.
fn numbers_as_f64(v: Value) -> Value {
    match v {
        Value::Number(n) => serde_json::json!(n.as_f64().unwrap()),
        Value::Array(a) => Value::Array(a.into_iter().map(numbers_as_f64).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, numbers_as_f64(v))).collect()),
        other => other,
    }
}

fn node_spec(n: &plan::Node, depth: usize) -> Value {
    let mut o = serde_json::Map::new();
    o.insert("depth".into(), depth.into());
    o.insert("kind".into(), n.kind.name().into());
    o.insert("title".into(), n.title.clone().into());
    if n.kind == plan::Kind::Table {
        o.insert("access".into(), n.access.clone().into());
        o.insert("key".into(), n.key.clone().into());
        o.insert("color".into(), n.access_color().into());
    }
    o.insert("flags".into(), n.flags.clone().into());
    let mut est = serde_json::Map::new();
    let e = &n.est;
    for (k, v) in [
        ("rows", e.rows),
        ("scan", e.scan),
        ("filtered", e.filtered),
        ("cost", e.cost),
        ("read", e.read),
        ("eval", e.eval),
        ("prefix", e.prefix),
    ] {
        if let Some(v) = v {
            est.insert(k.into(), round(v).into());
        }
    }
    if let Some(d) = &e.data {
        est.insert("data".into(), d.clone());
    }
    o.insert("est".into(), est.into());
    o.insert("pct".into(), round(n.pct).into());
    o.insert("mult".into(), round(n.mult).into());
    if n.kind == plan::Kind::Nl {
        o.insert("joins".into(), n.joins.clone().into());
    }
    for (k, v) in [("cond", &n.cond), ("detail", &n.detail), ("frame", &n.frame)] {
        if let Some(v) = v {
            o.insert(k.into(), v.clone().into());
        }
    }
    for (k, v) in [("sub", n.sub), ("dependent", n.dependent), ("derived", n.derived)] {
        if v {
            o.insert(k.into(), true.into());
        }
    }
    numbers_as_f64(Value::Object(o))
}

fn plan_json(c: &Value) -> Value {
    match &c["plan"] {
        Value::String(file) => load(&format!("plans/{file}.json"))["plan"].clone(),
        inline => inline.clone(),
    }
}

#[test]
fn plan_core() {
    let spec = load("plan-core.json");
    for c in spec["cases"].as_array().unwrap() {
        match (plan::parse(&plan_json(c)), c.get("error")) {
            (Err(e), Some(err)) => assert_eq!(e.0, err.as_str().unwrap(), "{}", name(c)),
            (Ok(p), None) => {
                assert_eq!(round(p.total), c["total"].as_f64().unwrap(), "{}: total", name(c));
                let nodes = p.nodes();
                let expected = c["nodes"].as_array().unwrap();
                assert_eq!(nodes.len(), expected.len(), "{}: número de nós", name(c));
                for ((n, depth), e) in nodes.iter().zip(expected) {
                    assert_eq!(node_spec(n, *depth), numbers_as_f64(e.clone()), "{}", name(c));
                }
            }
            (got, _) => panic!("{}: {:?}", name(c), got.err()),
        }
    }
    for pair in spec["heat"].as_array().unwrap() {
        assert_eq!(plan::heat(pair[0].as_f64().unwrap()), pair[1].as_str().unwrap());
    }
    for (access, a) in spec["access"].as_object().unwrap() {
        assert_eq!(plan::access_color(Some(access)), a["color"].as_str().unwrap(), "{access}");
    }
    for pair in spec["fmtN"].as_array().unwrap() {
        assert_eq!(plan::fmt_n(pair[0].as_f64()), pair[1].as_str().unwrap(), "{}", pair[0]);
    }
    for pair in spec["pctS"].as_array().unwrap() {
        assert_eq!(plan::pct_s(pair[0].as_f64()), pair[1].as_str().unwrap(), "{}", pair[0]);
    }
    for pair in spec["num"].as_array().unwrap() {
        let got = plan::num(Some(&pair[0]));
        assert_eq!(got, pair[1].as_f64(), "{}", pair[0]);
    }
}

#[test]
fn plan_layout_has_no_overlap() {
    for c in load("plan-core.json")["cases"].as_array().unwrap() {
        let Ok(p) = plan::parse(&plan_json(c)) else { continue };
        let boxes: Vec<[f64; 4]> = p.nodes().iter().flat_map(|(n, _)| n.boxes()).collect();
        for (i, a) in boxes.iter().enumerate() {
            for b in &boxes[i + 1..] {
                assert!(a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1], "{}: {a:?} × {b:?}", name(c));
            }
        }
        assert!(p.width > 0.0 && p.height > 0.0);
        assert_eq!(plan::frames(&p).len(), p.nodes().iter().filter(|(n, _)| n.frame.is_some()).count());
    }
}

#[test]
fn editable_select() {
    let spec = load("editable-select.json");
    for c in spec["target"].as_array().unwrap() {
        let got = sql::select_target(c["sql"].as_str().unwrap());
        assert_eq!(serde_json::json!(got), c["target"], "{}", name(c));
    }
    for c in spec["source"].as_array().unwrap() {
        let fields: Vec<sql::ColumnOrigin> = c["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| sql::ColumnOrigin {
                db: f["db"].as_str().unwrap(),
                org_table: f["org_table"].as_str().unwrap(),
                name: f["name"].as_str().unwrap(),
                org_name: f["org_name"].as_str().unwrap(),
            })
            .collect();
        assert_eq!(serde_json::json!(sql::select_source(&fields)), c["source"], "{}", name(c));
    }
}
