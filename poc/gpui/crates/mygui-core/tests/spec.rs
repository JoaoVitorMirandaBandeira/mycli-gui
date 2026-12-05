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

fn aliases(c: &Value) -> plan::Aliases {
    c.get("alias")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v["table"].as_str().unwrap().to_string())).collect())
        .unwrap_or_default()
}

/// Diagnósticos no formato da fixture; `node` é a posição do nó em pré-ordem.
fn insight_spec(i: &plan::Insight) -> Value {
    let mut o = serde_json::json!({"sev": i.sev.name(), "node": i.node, "t": i.title, "p": i.text});
    if let Some(f) = &i.fix {
        o["fix"] = serde_json::json!({"sql": f.sql, "why": f.why});
    }
    o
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
                let got: Vec<Value> = plan::insights(&p, &aliases(c)).iter().map(insight_spec).collect();
                assert_eq!(Value::Array(got), c["insights"], "{}: diagnósticos", name(c));
            }
            (got, _) => panic!("{}: {:?}", name(c), got.err()),
        }
    }
    for pair in spec["heat"].as_array().unwrap() {
        assert_eq!(plan::heat(pair[0].as_f64().unwrap()), pair[1].as_str().unwrap());
    }
    let known = spec["access"].as_object().unwrap();
    for (access, a) in known {
        assert_eq!(plan::access_color(Some(access)), a["color"].as_str().unwrap(), "{access}");
        let m = plan::access(access).unwrap_or_else(|| panic!("{access}"));
        assert_eq!(serde_json::json!({"color": m.color, "en": m.en, "pt": m.pt, "hint": m.hint}), *a, "{access}");
    }
    assert_eq!(plan::ACCESS.len(), known.len());
    assert!(plan::access("hash_ALL").is_none());
    for pair in spec["cleanCond"].as_array().unwrap() {
        let got = pair[0].as_str().map(plan::clean_cond);
        assert_eq!(serde_json::json!(got), pair[1], "{}", pair[0]);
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

#[test]
fn danger() {
    for c in load("danger.json").as_array().unwrap() {
        let text = c["sql"].as_str().unwrap();
        match (sql::danger(text), c.get("error")) {
            (Err(e), Some(err)) => assert!(e.0.contains(err.as_str().unwrap()), "{}: {e}", name(c)),
            (Ok(got), None) => assert_eq!(serde_json::json!(got), c["danger"], "{}", name(c)),
            (got, _) => panic!("{}: {got:?}", name(c)),
        }
    }
}

#[test]
fn format() {
    // Textos, identificadores, números e comentários não mudam.
    let keep = |s: &str| -> Vec<String> {
        sql::lex(s).iter().filter(|t| t.kind != sql::TokenKind::Word).map(|t| t.text.to_string()).collect()
    };
    for c in load("format.json").as_array().unwrap() {
        let (input, output) = (c["input"].as_str().unwrap(), c["output"].as_str().unwrap());
        let got = sql::format_sql(input);
        assert_eq!(got, output, "{}", name(c));
        if c["idempotent"] != false {
            assert_eq!(sql::format_sql(&got), got, "{}: idempotência", name(c));
        }
        if c["keeps_tokens"] != false {
            assert_eq!(keep(&got), keep(input), "{}: tokens", name(c));
        }
    }
}

fn catalog(schema: &Value) -> sql::Catalog {
    let s = |v: &Value| v.as_str().unwrap().to_string();
    let tables = |v: &Value| -> Vec<sql::TableEntry> {
        v.as_array().unwrap().iter().map(|t| sql::TableEntry { name: s(&t[0]), kind: s(&t[1]) }).collect()
    };
    sql::Catalog {
        db: s(&schema["db"]),
        dbs: schema["dbs"].as_array().unwrap().iter().map(s).collect(),
        tables: schema["tables"].as_object().unwrap().iter().map(|(db, t)| (db.clone(), tables(t))).collect(),
        columns: schema["columns"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(db, ts)| {
                let cols = ts.as_object().unwrap().iter().map(|(t, cs)| {
                    let cs = cs.as_array().unwrap().iter().map(|c| sql::ColumnEntry {
                        name: s(&c[0]),
                        ty: s(&c[1]),
                        key: s(&c[2]),
                    });
                    (t.clone(), cs.collect())
                });
                (db.clone(), cols.collect())
            })
            .collect(),
    }
}

#[test]
fn autocomplete() {
    let spec = load("autocomplete.json");
    let catalog = catalog(&spec["schema"]);
    for c in spec["cases"].as_array().unwrap() {
        let (text, pos) = with_cursor(&c["doc"]);
        let got = sql::complete(&catalog, &text, pos, c["force"].as_bool().unwrap()).map(|r| {
            let items: Vec<Value> =
                r.items.iter().map(|i| serde_json::json!([i.kind.name(), i.label, i.detail])).collect();
            serde_json::json!({"prefix": r.prefix, "items": items})
        });
        assert_eq!(got.unwrap_or(Value::Null), c["expect"], "{}", name(c));
    }
}

fn server(c: &Value) -> Option<plan::Server> {
    c.get("server").map(|s| plan::Server {
        flavor: s["flavor"].as_str().unwrap().into(),
        version: s["version"].as_str().unwrap().into(),
    })
}

#[test]
fn plan_rewrite() {
    let spec = load("plan-rewrite.json");
    for c in spec["rewrites"].as_array().unwrap() {
        let p = plan::parse(&plan_json(c)).unwrap_or_else(|e| panic!("{}: {e}", name(c)));
        let notes: Vec<plan::Note> = c["notes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|n| plan::Note {
                        level: n[0].as_str().unwrap().into(),
                        code: n[1].as_i64().unwrap(),
                        message: n[2].as_str().unwrap().into(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let got: Vec<Value> = plan::rewrites(c["sql"].as_str().unwrap(), &p, &aliases(c), &notes, server(c).as_ref())
            .iter()
            .map(|r| {
                let mut o = serde_json::json!({"id": r.id, "title": r.title, "sql": r.sql, "why": r.why});
                if let Some(caveat) = &r.caveat {
                    o["caveat"] = caveat.clone().into();
                }
                if r.hint {
                    o["kind"] = "hint".into();
                    o["expect"] = r.expect.clone().into();
                }
                o
            })
            .collect();
        assert_eq!(Value::Array(got), c["expect"], "{}", name(c));
    }
    for c in spec["advice"].as_array().unwrap() {
        let p = plan::parse(&plan_json(c)).unwrap_or_else(|e| panic!("{}: {e}", name(c)));
        let got: Vec<Value> =
            plan::advice(c["sql"].as_str().unwrap(), &p, &aliases(c)).iter().map(insight_spec).collect();
        assert_eq!(Value::Array(got), c["expect"], "{}", name(c));
    }
}

/// Todo plano de `tests/spec/plans/` é lido por algum caso das fixtures do plano.
#[test]
fn every_plan_fixture_is_used() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../tests/spec/plans");
    let mut used: Vec<String> = Vec::new();
    let core = load("plan-core.json");
    let rewrite = load("plan-rewrite.json");
    let cases = core["cases"]
        .as_array()
        .unwrap()
        .iter()
        .chain(rewrite["rewrites"].as_array().unwrap())
        .chain(rewrite["advice"].as_array().unwrap());
    for c in cases {
        if let Some(file) = c["plan"].as_str() {
            plan::parse(&plan_json(c)).unwrap_or_else(|e| panic!("{file}: {e}"));
            used.push(file.to_string());
        }
    }
    for entry in std::fs::read_dir(dir).unwrap() {
        let file = entry.unwrap().path();
        let stem = file.file_stem().unwrap().to_string_lossy().into_owned();
        assert!(used.contains(&stem), "plano sem caso nas fixtures: {stem}");
    }
}
