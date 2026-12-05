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
    let id_before = s.connection_id();
    let r = s.query("SELECT 1 AS a, NULL AS b, 'x' AS c, 0xFF00 AS d UNION ALL SELECT 2, NULL, 'y', NULL", 1).unwrap();
    assert_eq!(r[0].columns, ["a", "b", "c", "d"]);
    assert_eq!(r[0].rows.len(), 1);
    assert!(r[0].truncated);
    assert_eq!(r[0].rows[0][0].as_deref(), Some("1"));
    assert_eq!(r[0].rows[0][1], None);
    assert_eq!(r[0].rows[0][3].as_deref(), Some("0xff00"));
    // Truncamento descarta o socket imediatamente; a consulta seguinte reconecta de forma transparente.
    assert!(!s.is_connected());
    assert_eq!(s.connection_id(), 0);
    let r2 = s.query("SELECT 42 AS n", 10).unwrap();
    assert!(!r2[0].truncated);
    assert_eq!(r2[0].rows[0][0].as_deref(), Some("42"));
    assert!(s.is_connected());
    assert_ne!(s.connection_id(), id_before);
}

#[test]
fn explain_becomes_a_plan() {
    let Some(mut s) = session() else { return };
    if s.current_db().unwrap().is_none() {
        return;
    }
    let schema = s.schema().unwrap();
    // as tabelas `_mygui_*` são criadas e apagadas pelos outros testes, em paralelo
    let Some(t) = schema.tables.iter().find(|t| !t.name.starts_with("_mygui")) else { return };
    let p = plan::parse(&s.explain(&format!("SELECT * FROM `{}` LIMIT 10", t.name)).unwrap()).unwrap();
    assert!(p.nodes().iter().any(|(n, _)| n.kind == plan::Kind::Table));
}

#[test]
fn kill_query_cancels() {
    let Some(mut s) = session() else { return };
    let mut info = s.info().clone();
    // Mesmo que o banco configurado não exista mais, `KILL QUERY` precisa conectar sem `db_name`.
    info.db = Some("_mygui_db_inexistente".into());
    let id = s.connection_id();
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
fn kill_query_maps_error_1317_to_cancelled() {
    let Some(mut s) = session() else { return };
    let (info, id) = (s.info().clone(), s.connection_id());
    let killer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        db::kill_query(&info, id).unwrap();
    });
    let t = std::time::Instant::now();
    // Consulta pesada (sem `SLEEP`): `KILL QUERY` devolve erro 1317 (`ER_QUERY_INTERRUPTED`).
    let r = s.query(
        "SELECT COUNT(*) FROM information_schema.columns a \
         JOIN information_schema.columns b \
         JOIN information_schema.columns c",
        10,
    );
    killer.join().unwrap();
    assert!(t.elapsed().as_secs() < 5, "{r:?}");
    let err = r.unwrap_err();
    assert!(matches!(err, db::DbError::Cancelled), "esperava DbError::Cancelled, veio {err:?}");
    assert_eq!(err.to_string(), "Consulta cancelada");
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

#[test]
fn edit_update_delete_insert() {
    use db::edit::{self, Change, ChangeKind};
    let Some(mut s) = session() else { return };
    let Some(dbname) = s.current_db().unwrap() else { return };
    let info = s.info().clone();
    s.query("DROP TABLE IF EXISTS _mygui_ed", 0).unwrap();
    s.query("DROP VIEW IF EXISTS _mygui_ed_v", 0).unwrap();
    s.query(
        "CREATE TABLE _mygui_ed (id INT PRIMARY KEY, nome VARCHAR(20) NOT NULL, obs TEXT NULL, \
         dobro INT AS (id * 2)) ENGINE=InnoDB",
        0,
    )
    .unwrap();
    s.query("CREATE VIEW _mygui_ed_v AS SELECT * FROM _mygui_ed", 0).unwrap();
    s.query("INSERT INTO _mygui_ed (id, nome, obs) VALUES (1, 'a', NULL), (2, 'b', 'x')", 0).unwrap();

    let run = |s: &mut db::Session| {
        let r = s.query("SELECT * FROM _mygui_ed ORDER BY id", 100).unwrap().pop().unwrap();
        assert_eq!((r.origins[0].db.as_str(), r.origins[0].org_table.as_str()), (dbname.as_str(), "_mygui_ed"));
        r
    };
    let r = run(&mut s);
    assert!(s.check_edit_table(None, "_mygui_ed").is_ok());
    assert!(s.check_edit_table(Some(&dbname), "_mygui_ed").is_ok());
    assert_eq!(
        s.check_edit_table(None, "_mygui_ed_v").unwrap_err(),
        "A edição está disponível para tabelas permanentes."
    );
    assert_eq!(
        s.check_edit_table(None, "_mygui_ed; DELETE FROM _mygui_ed; -- ").unwrap_err(),
        "A definição da tabela está indisponível."
    );
    assert_eq!(run(&mut s).rows.len(), 2); // injeção em check_edit_table não executa DELETE
    let ed = s.table_edit(&dbname, "_mygui_ed", &r.columns).unwrap();
    assert_eq!(ed.editable, [1, 2]); // id é a chave; dobro é gerada

    let changes = [
        Change {
            row: r.rows[0].clone(),
            kind: ChangeKind::Update(vec![(1, Some("O'Brien \\".into())), (2, Some("y".into()))]),
        },
        Change { row: r.rows[1].clone(), kind: ChangeKind::Delete },
    ];
    let saved = edit::apply_changes(&info, &ed, &r.columns, &changes).unwrap();
    assert_eq!(saved[0].as_ref().unwrap()[1].as_deref(), Some("O'Brien \\"));
    assert!(saved[1].is_none());

    // a linha mudou desde a consulta: nada é gravado
    let stale = [Change { row: r.rows[0].clone(), kind: ChangeKind::Update(vec![(2, None)]) }];
    let e = edit::apply_changes(&info, &ed, &r.columns, &stale).unwrap_err().to_string();
    assert!(e.contains("mudou"), "{e}");

    let fields = edit::insert_fields(&info, &dbname, "_mygui_ed").unwrap();
    assert_eq!(
        fields.iter().map(|f| (f.name.as_str(), f.required)).collect::<Vec<_>>(),
        [("id", true), ("nome", true), ("obs", false)]
    );
    let e = edit::insert_row(&info, &dbname, "_mygui_ed", &[("id".into(), Some("3".into()))]).unwrap_err();
    assert_eq!(e.to_string(), "Informe um valor para nome.");
    let values = [("id".into(), Some("3".into())), ("nome".into(), Some("c".into()))];
    edit::insert_row(&info, &dbname, "_mygui_ed", &values).unwrap();

    let after = run(&mut s);
    s.query("DROP VIEW _mygui_ed_v", 0).unwrap();
    s.query("DROP TABLE _mygui_ed", 0).unwrap();
    let ids: Vec<_> = after.rows.iter().map(|r| r[0].as_deref().unwrap().to_string()).collect();
    assert_eq!(ids, ["1", "3"]);
    assert_eq!(after.rows[0][2].as_deref(), Some("y")); // a alteração recusada não gravou nada
}

#[test]
fn value_conversion_preserves_text_and_formats_binary_as_hex() {
    let Some(mut s) = session() else { return };
    if s.current_db().unwrap().is_none() {
        return;
    }

    // Literais e expressões que reproduzem a issue #62
    let r = s
        .query(
            "SELECT 'a\tb' AS tab_txt, 'a\rb' AS cr_txt, 'ação\n2' AS utf8_txt, \
             0x000a01 AS bin_nul_lf, b'01000001' AS bit_lit, CAST(0x4142 AS BINARY(2)) AS cast_bin",
            10,
        )
        .unwrap();
    let row = &r[0].rows[0];
    assert_eq!(row[0].as_deref(), Some("a\tb"));
    assert_eq!(row[1].as_deref(), Some("a\rb"));
    assert_eq!(row[2].as_deref(), Some("ação\n2"));
    assert_eq!(row[3].as_deref(), Some("0x000a01"));
    assert_eq!(row[4].as_deref(), Some("0x41"));
    assert_eq!(row[5].as_deref(), Some("0x4142"));

    // Colunas tipadas em tabela real: BIT, BINARY, VARBINARY, BLOB, VARCHAR/TEXT (com e sem *_bin), JSON, DATE, INT
    s.query("DROP TABLE IF EXISTS _mygui_val62", 0).unwrap();
    s.query(
        "CREATE TABLE _mygui_val62 ( \
         id INT PRIMARY KEY, \
         v_tab VARCHAR(32) CHARACTER SET utf8mb4, \
         v_cr VARCHAR(32) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin, \
         t_utf8 TEXT CHARACTER SET utf8mb4, \
         j_val JSON, \
         d_val DATE, \
         b_bit BIT(8), \
         b_bin BINARY(2), \
         b_varbin VARBINARY(8), \
         b_blob BLOB \
         ) ENGINE=InnoDB",
        0,
    )
    .unwrap();
    s.query(
        "INSERT INTO _mygui_val62 VALUES ( \
         1, 'col1\tcol2', 'linha1\rlinha2', 'olá\tmundo\r\nfim', '{\"a\":1}', '2026-01-02', \
         b'01000001', 0x4142, 0x000a01, 0x410a42 \
         )",
        0,
    )
    .unwrap();

    let res = s.query("SELECT * FROM _mygui_val62", 10);
    let latin1_res = (|| -> db::DbResult<_> {
        s.query("SET NAMES latin1", 0)?;
        let out = s.query("SELECT t_utf8 FROM _mygui_val62", 10)?;
        s.query("SET NAMES utf8mb4", 0)?;
        Ok(out)
    })();
    let edit_res = (|| -> db::DbResult<_> {
        let dbname = s.current_db()?.unwrap();
        let info = s.info().clone();
        let before = s.query("SELECT * FROM _mygui_val62", 10)?.pop().unwrap();
        let ed = s.table_edit(&dbname, "_mygui_val62", &before.columns).unwrap();
        let changes = [db::Change {
            row: before.rows[0].clone(),
            kind: db::ChangeKind::Update(vec![(1, Some("novo\tvalor".into())), (2, Some("com\rretorno".into()))]),
        }];
        db::edit::apply_changes(&info, &ed, &before.columns, &changes)
    })();
    s.query("DROP TABLE IF EXISTS _mygui_val62", 0).unwrap();

    let r = res.unwrap();
    let row = &r[0].rows[0];
    assert_eq!(row[0].as_deref(), Some("1"));
    assert_eq!(row[1].as_deref(), Some("col1\tcol2"));
    assert_eq!(row[2].as_deref(), Some("linha1\rlinha2"));
    assert_eq!(row[3].as_deref(), Some("olá\tmundo\r\nfim"));
    assert!(matches!(row[4].as_deref(), Some("{\"a\": 1}" | "{\"a\":1}")), "{:?}", row[4]);
    assert_eq!(row[5].as_deref(), Some("2026-01-02"));
    assert_eq!(row[6].as_deref(), Some("0x41"));
    assert_eq!(row[7].as_deref(), Some("0x4142"));
    assert_eq!(row[8].as_deref(), Some("0x000a01"));
    assert_eq!(row[9].as_deref(), Some("0x410a42"));

    let lr = latin1_res.unwrap();
    assert_eq!(lr[0].rows[0][0].as_deref(), Some("olá\tmundo\r\nfim"));

    let saved = edit_res.unwrap();
    assert_eq!(saved[0].as_ref().unwrap()[1].as_deref(), Some("novo\tvalor"));
    assert_eq!(saved[0].as_ref().unwrap()[2].as_deref(), Some("com\rretorno"));
}

#[test]
fn explain_blocks_stacked_and_analyze_and_strips_prefix() {
    let Some(mut s) = session() else { return };
    if s.current_db().unwrap().is_none() {
        return;
    }
    s.query("DROP TABLE IF EXISTS _mygui_explain_safe", 0).unwrap();
    s.query("CREATE TABLE _mygui_explain_safe (id INT PRIMARY KEY)", 0).unwrap();
    s.query("INSERT INTO _mygui_explain_safe VALUES (1)", 0).unwrap();

    // Instrução empilhada após `;` nunca deve executar o DELETE.
    assert!(matches!(s.explain("SELECT 1; DELETE FROM _mygui_explain_safe;"), Err(db::DbError::Explain(_))));
    let count = s.query("SELECT COUNT(*) FROM _mygui_explain_safe", 10).unwrap();
    assert_eq!(count[0].rows[0][0].as_deref(), Some("1"));

    // Prefixo EXPLAIN já escrito pelo usuário é removido (não gera erro 1064).
    let plan_val = s.explain("EXPLAIN SELECT * FROM _mygui_explain_safe").unwrap();
    let p = plan::parse(&plan_val).unwrap();
    assert!(p.nodes().iter().any(|(n, _)| n.kind == plan::Kind::Table));

    // EXPLAIN ANALYZE é recusado.
    assert!(matches!(s.explain("EXPLAIN ANALYZE SELECT * FROM _mygui_explain_safe"), Err(db::DbError::Explain(_))));

    // Com NO_BACKSLASH_ESCAPES, `'\'` fecha a string e `; DELETE` não pode passar.
    s.query("SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')", 0).unwrap();
    assert!(matches!(s.explain("SELECT '\\'; DELETE FROM _mygui_explain_safe; -- '"), Err(db::DbError::Explain(_))));
    let count = s.query("SELECT COUNT(*) FROM _mygui_explain_safe", 10).unwrap();
    assert_eq!(count[0].rows[0][0].as_deref(), Some("1"));

    s.query("DROP TABLE _mygui_explain_safe", 0).unwrap();
}

#[test]
fn lookup_and_edit_preview_work_under_no_backslash_escapes() {
    let Some(mut s) = session() else { return };
    let Some(dbname) = s.current_db().unwrap() else { return };
    s.query("DROP TABLE IF EXISTS _mygui_esc", 0).unwrap();
    s.query("CREATE TABLE _mygui_esc (k VARCHAR(40) PRIMARY KEY, v VARCHAR(40)) ENGINE=InnoDB", 0).unwrap();

    s.query("SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')", 0).unwrap();
    let fk = db::ForeignKey {
        name: "f".into(),
        columns: vec!["k".into()],
        ref_db: dbname.clone(),
        ref_table: "_mygui_esc".into(),
        ref_columns: vec!["k".into()],
    };

    for (tricky, expected_cell) in [("O'Brien \\ x", "O'Brien \\ x"), ("a\\b\0c", "a\\b\0c")] {
        let insert = db::edit::insert_sql(
            &dbname,
            "_mygui_esc",
            &[("k".into(), db::edit::quote(tricky)), ("v".into(), db::edit::quote("ok"))],
        );
        s.query(&insert, 0).unwrap();

        let lookup = fk.lookup_sql(&[(tricky, false)]).unwrap();
        let res = s.query(&lookup, 10).unwrap();
        assert_eq!(res[0].rows.len(), 1);
        assert_eq!(res[0].rows[0][0].as_deref(), Some(expected_cell));
        assert_eq!(res[0].rows[0][1].as_deref(), Some("ok"));
    }

    s.query("DROP TABLE _mygui_esc", 0).unwrap();
}

#[test]
fn edit_respeita_not_null_geradas_bit_e_mudanca_de_engine() {
    use db::edit::{self, Change, ChangeKind};
    let Some(mut s) = session() else { return };
    let Some(dbname) = s.current_db().unwrap() else { return };
    let info = s.info().clone();
    s.query("DROP TABLE IF EXISTS _mygui_gap", 0).unwrap();
    s.query(
        "CREATE TABLE _mygui_gap (id INT PRIMARY KEY, nome VARCHAR(20) NOT NULL, obs TEXT NULL, \
         flag BIT(3) NULL, hash BINARY(4) NOT NULL, dobro INT AS (id * 2) STORED) ENGINE=InnoDB",
        0,
    )
    .unwrap();
    s.query("INSERT INTO _mygui_gap (id, nome, obs, flag, hash) VALUES (1, 'a', 'x', b'1', 'abcd')", 0).unwrap();
    let r = s.query("SELECT * FROM _mygui_gap ORDER BY id", 100).unwrap().pop().unwrap();

    // NOT NULL vira posição; a gerada (STORED, no MySQL e no MariaDB) não é editável
    let ed = s.table_edit(&dbname, "_mygui_gap", &r.columns).unwrap();
    assert_eq!(ed.not_null, [0, 1, 4]); // id é PK (NOT NULL implícito)
    assert_eq!(ed.editable, [1, 2]); // BIT e BINARY não entram na alteração de células

    // NULL numa NOT NULL é recusado pelo servidor (ou pela conferência), e nada é gravado
    let bad = [Change { row: r.rows[0].clone(), kind: ChangeKind::Update(vec![(1, None)]) }];
    assert!(edit::apply_changes(&info, &ed, &r.columns, &bad).is_err());

    // BIT: 101 vira b'101', e não o texto ASCII
    let flag =
        [("id".into(), Some("2".into())), ("nome".into(), Some("b".into())), ("flag".into(), Some("101".into()))];
    let e = edit::insert_row(&info, &dbname, "_mygui_gap", &flag).unwrap_err().to_string();
    assert!(e.contains("não a preenche"), "BINARY(4) obrigatória não editável: {e}");
    let no_hash =
        [("id".into(), Some("2".into())), ("nome".into(), Some("b".into())), ("hash".into(), Some("x".into()))];
    let e = edit::insert_row(&info, &dbname, "_mygui_gap", &no_hash).unwrap_err().to_string();
    assert!(e.contains("não pode ser preenchida"), "{e}");
    let bit_ok = edit::insert_fields(&info, &dbname, "_mygui_gap").unwrap();
    assert!(bit_ok.iter().any(|f| f.name == "flag" && f.editable));
    assert!(bit_ok.iter().any(|f| f.name == "hash" && !f.editable && f.required));
    s.query("DROP TABLE _mygui_gap", 0).unwrap();

    // a tabela mudou de engine depois da consulta: a grade está velha e nada é gravado
    s.query("DROP TABLE IF EXISTS _mygui_eng", 0).unwrap();
    s.query("CREATE TABLE _mygui_eng (id INT PRIMARY KEY, nome VARCHAR(20)) ENGINE=InnoDB", 0).unwrap();
    s.query("INSERT INTO _mygui_eng VALUES (1, 'a')", 0).unwrap();
    let r = s.query("SELECT * FROM _mygui_eng", 10).unwrap().pop().unwrap();
    let ed = s.table_edit(&dbname, "_mygui_eng", &r.columns).unwrap();
    s.query("ALTER TABLE _mygui_eng ENGINE=MyISAM", 0).unwrap();
    let change = [Change { row: r.rows[0].clone(), kind: ChangeKind::Update(vec![(1, Some("z".into()))]) }];
    let e = edit::apply_changes(&info, &ed, &r.columns, &change).unwrap_err().to_string();
    assert!(e.contains("mudou desde a consulta"), "{e}");
    let after = s.query("SELECT nome FROM _mygui_eng", 10).unwrap().pop().unwrap();
    assert_eq!(after.rows[0][0].as_deref(), Some("a"));
    s.query("DROP TABLE _mygui_eng", 0).unwrap();
}
