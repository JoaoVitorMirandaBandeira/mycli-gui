//! Integração com um MySQL/MariaDB descartável: `MYGUI_TEST_DSN=mysql://root:demo@127.0.0.1:3398/demo`.
//! Sem a variável, os testes passam sem fazer nada.
use mygui_core::plan;
use mygui_db as db;

fn session() -> Option<db::Session> {
    let url = std::env::var("MYGUI_TEST_DSN").ok()?;
    Some(db::Session::connect(&db::ConnInfo::from_url(&url).unwrap()).expect("conectar"))
}

#[test]
fn query_with_limit_and_types() {
    let Some(mut s) = session() else { return };
    let r = s.query("SELECT 1 AS a, NULL AS b, 'x' AS c, 0xFF00 AS d UNION ALL SELECT 2, NULL, 'y', NULL", 1).unwrap();
    assert_eq!(r[0].columns, ["a", "b", "c", "d"]);
    assert_eq!(r[0].rows.len(), 1);
    assert!(r[0].truncated);
    assert_eq!(r[0].rows[0][0].as_deref(), Some("1"));
    assert_eq!(r[0].rows[0][1], None);
    assert_eq!(r[0].rows[0][3].as_deref(), Some("0xff00"));
}

#[test]
fn explain_becomes_a_plan() {
    let Some(mut s) = session() else { return };
    if s.current_db().unwrap().is_none() {
        return;
    }
    let schema = s.schema().unwrap();
    let Some(t) = schema.tables.first() else { return };
    let p = plan::parse(&s.explain(&format!("SELECT * FROM `{}` LIMIT 10", t.name)).unwrap()).unwrap();
    assert!(p.nodes().iter().any(|(n, _)| n.kind == plan::Kind::Table));
}

#[test]
fn kill_query_cancels() {
    let Some(mut s) = session() else { return };
    let (info, id) = (s.info().clone(), s.connection_id());
    let killer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        db::kill_query(&info, id).unwrap();
    });
    let t = std::time::Instant::now();
    let r = s.query("SELECT SLEEP(10)", 10);
    killer.join().unwrap();
    assert!(t.elapsed().as_secs() < 5, "{r:?}");
}

#[test]
fn databases_and_foreign_keys() {
    let Some(mut s) = session() else { return };
    let Some(db) = s.current_db().unwrap() else { return };
    assert!(s.databases().unwrap().contains(&db));
    s.query("DROP TABLE IF EXISTS _mygui_fk_filho, _mygui_fk_pai", 0).unwrap();
    s.query("CREATE TABLE _mygui_fk_pai (a INT, b INT, PRIMARY KEY (a, b))", 0).unwrap();
    s.query(
        "CREATE TABLE _mygui_fk_filho (id INT PRIMARY KEY, x INT, y INT, \
         CONSTRAINT fk_pai FOREIGN KEY (x, y) REFERENCES _mygui_fk_pai (a, b))",
        0,
    )
    .unwrap();
    let fks = s.foreign_keys(&db, "_mygui_fk_filho");
    s.query("DROP TABLE _mygui_fk_filho, _mygui_fk_pai", 0).unwrap();
    let fks = fks.unwrap();
    assert_eq!(fks.len(), 1);
    assert_eq!(fks[0].columns, ["x", "y"]);
    assert_eq!((fks[0].ref_db.as_str(), fks[0].ref_table.as_str()), (db.as_str(), "_mygui_fk_pai"));
    assert_eq!(fks[0].ref_columns, ["a", "b"]);
}
