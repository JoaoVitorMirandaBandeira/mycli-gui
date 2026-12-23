//! Integração com um MySQL/MariaDB descartável: `MYGUI_TEST_DSN=mysql://root:demo@127.0.0.1:3398/demo`.
//! Sem a variável, os testes passam sem fazer nada.
use mygui_core::plan;
use mygui_db as db;

fn session() -> Option<db::Session> {
    let url = std::env::var("MYGUI_TEST_DSN").ok()?;
    Some(db::Session::connect(&db::ConnInfo::from_url(&url).unwrap()).expect("conectar"))
}

#[test]
fn consulta_via_proxyjump_e_fecha_o_tunel() {
    let Ok(url) = std::env::var("MYGUI_TEST_SSH_DSN") else { return };
    let info = db::ConnInfo::from_url(&url).unwrap();
    assert!(info.ssh_host.is_some(), "informe o destino SSH na DSN do teste");
    let mut session = db::Session::connect(&info).expect("conectar pelo túnel");
    let result = session.query("SELECT 42", 1).unwrap();
    assert_eq!(result[0].rows[0][0].as_deref(), Some("42"));

    db::tunnel::close_all();
    assert!(session.query("SELECT 42", 1).is_err(), "o túnel continuou aberto");
}

#[test]
fn palette_catalog_finds_objects_across_databases() {
    use db::CatalogKind::*;
    let Some(mut s) = session() else { return };
    let commands = [
        "CREATE DATABASE IF NOT EXISTS _mygui_palette_176_a",
        "CREATE DATABASE IF NOT EXISTS _mygui_palette_176_b",
        "CREATE TABLE _mygui_palette_176_a.`order` (id INT PRIMARY KEY)",
        "CREATE VIEW _mygui_palette_176_b.v_pedidos AS SELECT id FROM _mygui_palette_176_a.`order`",
        "CREATE PROCEDURE _mygui_palette_176_a.processar() SELECT 1",
        "CREATE FUNCTION _mygui_palette_176_b.calcular() RETURNS INT DETERMINISTIC RETURN 1",
        "CREATE TRIGGER _mygui_palette_176_a.trg BEFORE INSERT ON _mygui_palette_176_a.`order` FOR EACH ROW SET NEW.id = 1",
    ];
    for sql in commands {
        s.query(sql, 0).unwrap();
    }
    let objects = s.palette_catalog();
    s.query("DROP DATABASE _mygui_palette_176_b", 0).unwrap();
    s.query("DROP DATABASE _mygui_palette_176_a", 0).unwrap();
    let objects = objects.unwrap();
    for (db, table, name, kind) in [
        ("a", "", "_mygui_palette_176_a", Database),
        ("a", "", "order", Table),
        ("b", "", "v_pedidos", View),
        ("a", "order", "id", Column),
        ("a", "", "processar", Procedure),
        ("b", "", "calcular", Function),
        ("a", "order", "trg", Trigger),
    ] {
        assert!(
            objects.iter().any(|o| o.db == format!("_mygui_palette_176_{db}")
                && o.table == table
                && o.name == name
                && o.kind == kind),
            "{kind:?} {name}"
        );
    }
}

#[test]
fn objetos_do_banco_e_definicoes_no_servidor() {
    use db::objects::{EventInfo, ObjectKind::*, TriggerInfo, editor_text};
    let Some(mut s) = session() else { return };
    let schema = "_mygui_objects_35";
    let commands = [
        format!("CREATE DATABASE {schema}"),
        format!("CREATE TABLE {schema}.`pedido``x` (id INT PRIMARY KEY, obs VARCHAR(20))"),
        format!("CREATE VIEW {schema}.v AS SELECT id FROM {schema}.`pedido``x`"),
        format!("CREATE PROCEDURE {schema}.`proc` () BEGIN SELECT 1; SELECT 2; END"),
        format!("CREATE FUNCTION {schema}.`fn` () RETURNS INT DETERMINISTIC RETURN 1"),
        format!("CREATE TRIGGER {schema}.`trg` BEFORE INSERT ON {schema}.`pedido``x` FOR EACH ROW SET NEW.obs = 'a;b'"),
        format!("CREATE EVENT {schema}.`ev` ON SCHEDULE EVERY 1 DAY DISABLE DO BEGIN SELECT 1; END"),
    ];
    // tudo antes dos asserts, para o banco de teste sair mesmo se uma leitura falhar
    let result = (|| -> db::DbResult<_> {
        s.query(&format!("DROP DATABASE IF EXISTS {schema}"), 0)?;
        for sql in &commands {
            s.query(sql, 0)?;
        }
        let objects = s.db_objects(schema)?;
        let mut definitions = vec![];
        for (kind, name) in
            [(Table, "pedido`x"), (View, "v"), (Procedure, "proc"), (Function, "fn"), (Trigger, "trg"), (Event, "ev")]
        {
            definitions.push((kind, s.object_definition(schema, kind, name)?));
        }
        Ok((objects, definitions))
    })();
    s.query(&format!("DROP DATABASE IF EXISTS {schema}"), 0).unwrap();
    let (objects, definitions) = result.unwrap();

    assert_eq!(objects.procedures.unwrap(), ["proc"]);
    assert_eq!(objects.functions.unwrap(), ["fn"]);
    assert_eq!(
        objects.triggers.unwrap(),
        [TriggerInfo { name: "trg".into(), table: "pedido`x".into(), timing: "BEFORE".into(), event: "INSERT".into() }]
    );
    let events = objects.events.unwrap();
    assert_eq!(events, [EventInfo { name: "ev".into(), status: "DISABLED".into() }]);

    for (kind, def) in &definitions {
        let text = editor_text(*kind, def);
        assert_eq!(mygui_core::sql::statements(&text).unwrap().len(), 1, "{kind:?}: {text}");
    }
    // view e trigger podem vir qualificados com o banco (`_mygui_objects_35`.`v`) quando a sessão
    // está em outro banco: o marcador fica só no que não depende do prefixo
    let expected = [
        (Table, "CREATE TABLE `pedido``x`"),
        (View, "`v` AS"),
        (Procedure, "PROCEDURE `proc`"),
        (Function, "FUNCTION `fn`"),
        (Trigger, "`trg` BEFORE INSERT"),
        (Event, "EVENT `ev`"),
    ];
    for ((kind, def), (_, marker)) in definitions.iter().zip(expected) {
        assert!(def.contains(marker), "{kind:?}: {def}");
    }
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
    let p = plan::parse(&s.explain(&format!("SELECT * FROM `{}` LIMIT 10", t.name)).unwrap().plan).unwrap();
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

/// Espera até o servidor listar a conexão `id` executando a consulta marcada por `marker` em
/// `SHOW PROCESSLIST`, evitando `sleep` arbitrário antes de enviar `KILL QUERY`.
fn wait_for_query_running(info: &db::ConnInfo, id: u32, marker: &str) {
    let mut observer = db::Session::connect(info).expect("conectar observador");
    let target_id = id.to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if let Ok(sets) = observer.query("SHOW FULL PROCESSLIST", 1000)
            && let Some(set) = sets.first()
        {
            let id_col = set.columns.iter().position(|c| c.eq_ignore_ascii_case("Id"));
            let cmd_col = set.columns.iter().position(|c| c.eq_ignore_ascii_case("Command"));
            let info_col = set.columns.iter().position(|c| c.eq_ignore_ascii_case("Info"));
            if let (Some(ic), Some(cc), Some(qc)) = (id_col, cmd_col, info_col) {
                let running = set.rows.iter().any(|row| {
                    row.get(ic).and_then(|v| v.as_deref()) == Some(target_id.as_str())
                        && row.get(cc).and_then(|v| v.as_deref()) == Some("Query")
                        && row.get(qc).and_then(|v| v.as_deref()).is_some_and(|sql| sql.contains(marker))
                });
                if running {
                    return;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("consulta com marcador {marker} na conexão {id} não apareceu em SHOW FULL PROCESSLIST");
}

#[test]
fn kill_query_maps_error_1317_to_cancelled() {
    let Some(mut s) = session() else { return };
    let (info, id) = (s.info().clone(), s.connection_id());
    let marker = format!("_mygui_kill_1317_{id}");
    // Consulta autossuficiente (sem depender de `information_schema` ou tabelas/privilégios) que
    // sempre produz erro 1317 (`ER_QUERY_INTERRUPTED`) ao ser interrompida por `KILL QUERY`.
    let sql = format!(
        "SELECT /* {marker} */ SUM(a.n + b.n + c.n + d.n + e.n + f.n + g.n + h.n + i.n) \
         FROM (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) a \
         JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) b \
         JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) c \
         JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) d \
         JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) e \
         JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) f \
         JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) g \
         JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) h \
         JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 \
               UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) i"
    );
    let killer = std::thread::spawn(move || {
        wait_for_query_running(&info, id, &marker);
        db::kill_query(&info, id).unwrap();
    });
    let t = std::time::Instant::now();
    let r = s.query(&sql, 10);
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
         CONSTRAINT fk_pai FOREIGN KEY (x, y) REFERENCES _mygui_fk_pai (a, b) ON DELETE CASCADE ON UPDATE SET NULL)",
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
    assert_eq!((fks[0].on_delete.as_str(), fks[0].on_update.as_str()), ("CASCADE", "SET NULL"));
    assert!(fks[0].title().contains("ON DELETE CASCADE · ON UPDATE SET NULL"));
}

#[test]
fn indexes_incoming_fks_and_read_only_session() {
    let Some(mut s) = session() else { return };
    let Some(db) = s.current_db().unwrap() else { return };
    s.query("DROP TABLE IF EXISTS _mygui_mcp_item, _mygui_mcp_pedido", 0).unwrap();
    s.query("CREATE TABLE _mygui_mcp_pedido (id INT PRIMARY KEY, loja INT, KEY ix_loja (loja, id))", 0).unwrap();
    s.query(
        "CREATE TABLE _mygui_mcp_item (id INT PRIMARY KEY, pedido_id INT, \
         CONSTRAINT fk_item_pedido FOREIGN KEY (pedido_id) REFERENCES _mygui_mcp_pedido (id) ON DELETE CASCADE)",
        0,
    )
    .unwrap();
    let indexes = s.indexes(&db, "_mygui_mcp_pedido");
    let incoming = s.incoming_foreign_keys(&db, "_mygui_mcp_pedido");
    let mut ro = db::Session::connect(s.info()).unwrap();
    ro.set_read_only().unwrap();
    let write = ro.query("INSERT INTO _mygui_mcp_pedido VALUES (1, 1)", 0);
    let read = ro.query("SELECT COUNT(*) FROM _mygui_mcp_pedido", 10);
    s.query("DROP TABLE _mygui_mcp_item, _mygui_mcp_pedido", 0).unwrap();
    let indexes = indexes.unwrap();
    let ix = indexes.iter().find(|i| i.name == "ix_loja").expect("ix_loja");
    assert_eq!((ix.unique, ix.columns.as_slice()), (false, ["loja".to_string(), "id".to_string()].as_slice()));
    assert!(indexes.iter().any(|i| i.name == "PRIMARY" && i.unique));
    let incoming = incoming.unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!((incoming[0].table.as_str(), incoming[0].fk.name.as_str()), ("_mygui_mcp_item", "fk_item_pedido"));
    assert_eq!(incoming[0].fk.columns, ["pedido_id"]);
    assert_eq!(incoming[0].fk.on_delete, "CASCADE");
    assert!(write.is_err(), "sessão somente leitura aceitou INSERT");
    assert_eq!(read.unwrap()[0].rows[0][0].as_deref(), Some("0"));
}

/// Sessão do MCP (#41) aberta num servidor com `NO_BACKSLASH_ESCAPES` e `ANSI_QUOTES`: o modo sai,
/// os textos voltam a ser lidos como o filtro leu e o lote escondido num texto não apaga nada.
#[test]
fn mcp_session_drops_text_modes_and_stays_read_only() {
    let Some(mut s) = session() else { return };
    if s.current_db().unwrap().is_none() {
        return;
    }
    s.query("DROP TABLE IF EXISTS _mygui_mcp_modo", 0).unwrap();
    s.query("CREATE TABLE _mygui_mcp_modo (id INT PRIMARY KEY)", 0).unwrap();
    s.query("INSERT INTO _mygui_mcp_modo VALUES (1)", 0).unwrap();
    let attacks = [
        "SELECT 'a\\'; SET SESSION TRANSACTION READ WRITE; DELETE FROM _mygui_mcp_modo WHERE id=1; -- '",
        "SELECT 1 AS \"a\\\"; SET SESSION TRANSACTION READ WRITE; DELETE FROM _mygui_mcp_modo; -- \"",
    ];
    let mut outcome = vec![];
    for mode in ["NO_BACKSLASH_ESCAPES", "ANSI_QUOTES", "ANSI,NO_BACKSLASH_ESCAPES"] {
        // MySQL: `ANSI` expande na hora; MariaDB guarda `ANSI` e mostra os dois
        let mut ro = db::Session::connect(s.info()).unwrap();
        ro.query(&format!("SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',{mode}')"), 0).unwrap();
        ro.set_read_only().unwrap();
        let after = ro.query("SELECT @@SESSION.sql_mode", 10).unwrap()[0].rows[0][0].clone().unwrap_or_default();
        let ran: Vec<_> = attacks.iter().map(|sql| ro.query(sql, 10).map(|sets| sets.len())).collect();
        let write = ro.query("DELETE FROM _mygui_mcp_modo", 0);
        outcome.push((mode, after, ran, write.is_err()));
    }
    let left = s.query("SELECT COUNT(*) FROM _mygui_mcp_modo", 10).unwrap()[0].rows[0][0].clone();
    s.query("DROP TABLE _mygui_mcp_modo", 0).unwrap();
    for (mode, after, ran, write_refused) in outcome {
        let after: Vec<&str> = after.split(',').collect();
        assert!(
            !after.iter().any(|m| ["NO_BACKSLASH_ESCAPES", "ANSI_QUOTES", "ANSI"].contains(m)),
            "{mode}: {after:?}"
        );
        for r in ran {
            // um texto só: um resultado, nenhum DELETE
            assert_eq!(r.unwrap(), 1, "{mode}");
        }
        assert!(write_refused, "{mode}: sessão aceitou DELETE");
    }
    assert_eq!(left.as_deref(), Some("1"), "a linha foi apagada");
}

#[test]
fn er_map_declared_and_inferred() {
    use mygui_core::er::{Confidence, Origin};
    let Some(mut s) = session() else { return };
    let Some(db) = s.current_db().unwrap() else { return };
    s.query("DROP TABLE IF EXISTS _mygui_er_item, _mygui_er_pedido, _mygui_er_cliente", 0).unwrap();
    s.query("CREATE TABLE _mygui_er_cliente (id INT UNSIGNED PRIMARY KEY, nome VARCHAR(20))", 0).unwrap();
    s.query(
        "CREATE TABLE _mygui_er_pedido (id INT PRIMARY KEY, _mygui_er_cliente_id INT, KEY (_mygui_er_cliente_id))",
        0,
    )
    .unwrap();
    s.query(
        "CREATE TABLE _mygui_er_item (id INT PRIMARY KEY, pedido INT, \
         CONSTRAINT fk_er_pedido FOREIGN KEY (pedido) REFERENCES _mygui_er_pedido (id))",
        0,
    )
    .unwrap();
    let map = s.er_map(&db);
    s.query("DROP TABLE _mygui_er_item, _mygui_er_pedido, _mygui_er_cliente", 0).unwrap();
    let (tables, relations) = map.unwrap();
    let pedido = tables.iter().find(|t| t.name == "_mygui_er_pedido").expect("tabela no mapa");
    assert_eq!(
        pedido.columns.iter().map(|c| (c.name.as_str(), c.primary, c.indexed)).collect::<Vec<_>>(),
        [("id", true, true), ("_mygui_er_cliente_id", false, true)]
    );
    let got: Vec<_> = relations
        .iter()
        .filter(|r| r.from.starts_with("_mygui_er_"))
        .map(|r| (r.from.as_str(), r.from_columns.join(","), r.to.as_str(), r.origin))
        .collect();
    assert_eq!(
        got,
        [
            ("_mygui_er_item", "pedido".to_string(), "_mygui_er_pedido", Origin::Declared),
            (
                "_mygui_er_pedido",
                "_mygui_er_cliente_id".to_string(),
                "_mygui_er_cliente",
                Origin::Inferred(Confidence::High)
            ),
        ]
    );
    let text = mygui_core::er::mermaid(&tables, &relations);
    assert!(text.contains("\"_mygui_er_pedido\" ||--o{ \"_mygui_er_item\" : \"pedido\""), "{text}");
}

#[test]
fn conferencia_conta_a_amostra_e_recusa_o_que_pesaria() {
    use mygui_core::er::{Conferencia, Confidence, Origin, Relation, conferencia_sql, resumo};
    use std::time::{Duration, Instant};
    let Some(mut s) = session() else { return };
    let Some(banco) = s.current_db().unwrap() else { return };
    let url = std::env::var("MYGUI_TEST_DSN").unwrap();
    let info = std::sync::Arc::new(db::ConnInfo::from_url(&url).unwrap());
    s.query("DROP VIEW IF EXISTS _mygui_conf_visao", 0).unwrap();
    s.query(
        "DROP TABLE IF EXISTS _mygui_conf_pedido, _mygui_conf_cliente, _mygui_conf_sem_indice, _mygui_conf_vazia",
        0,
    )
    .unwrap();
    s.query("CREATE TABLE _mygui_conf_cliente (id INT PRIMARY KEY)", 0).unwrap();
    s.query("INSERT INTO _mygui_conf_cliente VALUES (1), (2), (3), (4), (5), (6), (7), (8)", 0).unwrap();
    s.query("CREATE TABLE _mygui_conf_pedido (id INT PRIMARY KEY, cliente_id INT NULL)", 0).unwrap();
    // 8 valores que existem, 2 órfãos e 1 nulo, que a amostra não lê
    s.query(
        "INSERT INTO _mygui_conf_pedido VALUES (1,1),(2,2),(3,3),(4,4),(5,5),(6,6),(7,7),(8,8),(9,99),(10,100),(11,NULL)",
        0,
    )
    .unwrap();
    s.query("CREATE TABLE _mygui_conf_vazia (id INT PRIMARY KEY, cliente_id INT NULL)", 0).unwrap();
    s.query("INSERT INTO _mygui_conf_vazia VALUES (1, NULL)", 0).unwrap();
    s.query("CREATE TABLE _mygui_conf_sem_indice (id INT NOT NULL)", 0).unwrap();
    s.query("CREATE VIEW _mygui_conf_visao AS SELECT id, cliente_id FROM _mygui_conf_pedido", 0).unwrap();
    let (tables, _) = s.er_map(&banco).unwrap();
    let ligacao = |de: &str, para: &str| Relation {
        from: de.into(),
        from_columns: vec!["cliente_id".into()],
        to: para.into(),
        to_columns: vec!["id".into()],
        origin: Origin::Inferred(Confidence::High),
    };
    let rodar = |r: &Relation| {
        let sql = conferencia_sql(&tables, r).unwrap();
        let (_consulta, resposta) = db::ConferenciaQuery::start(info.clone(), banco.clone(), r.clone(), sql).unwrap();
        resposta.recv_blocking().unwrap().unwrap()
    };

    let cheia = ligacao("_mygui_conf_pedido", "_mygui_conf_cliente");
    let contada = rodar(&cheia);
    assert_eq!(contada, Conferencia::Contada { total: 10, existem: 8 });
    let linhas = resumo(&cheia, &contada);
    assert_eq!(linhas[0], "80% dos 10 valores conferidos existem em `_mygui_conf_cliente.id`");
    assert_eq!(linhas[1], "2 não existem");

    let vazia = rodar(&ligacao("_mygui_conf_vazia", "_mygui_conf_cliente"));
    assert_eq!(vazia, Conferencia::Contada { total: 0, existem: 0 });
    assert_eq!(resumo(&cheia, &vazia), ["não há valores para conferir"]);

    let sem_indice = ligacao("_mygui_conf_pedido", "_mygui_conf_sem_indice");
    let Conferencia::Recusada(motivo) = rodar(&sem_indice) else { panic!("destino sem índice devia recusar") };
    assert_eq!(motivo, "`_mygui_conf_sem_indice.id` não tem índice: a conferência leria a tabela inteira");

    let visao = ligacao("_mygui_conf_visao", "_mygui_conf_cliente");
    let Conferencia::Recusada(motivo) = rodar(&visao) else { panic!("view na origem devia recusar") };
    assert_eq!(motivo, "`_mygui_conf_visao` é uma view: a conferência só roda em tabelas");

    // outra sessão trava a leitura de `pedido`: a conferência fica presa no servidor e, ao ser
    // solta, o servidor interrompe a consulta (o catálogo, que não usa a tabela, já passou)
    let mut trava = db::Session::connect(&info).unwrap();
    trava.query("LOCK TABLES _mygui_conf_pedido WRITE", 0).unwrap();
    let (consulta, resposta) = db::ConferenciaQuery::start(
        info.clone(),
        banco.clone(),
        cheia.clone(),
        conferencia_sql(&tables, &cheia).unwrap(),
    )
    .unwrap();
    let prazo = Instant::now() + Duration::from_secs(5);
    loop {
        let presas = s
            .query(
                "SELECT COUNT(*) FROM information_schema.processlist WHERE id <> CONNECTION_ID() \
                 AND info LIKE '%EXISTS (SELECT 1 FROM%'",
                1,
            )
            .unwrap();
        if presas[0].rows[0][0].as_deref() == Some("1") {
            break;
        }
        assert!(Instant::now() < prazo, "a conferência não chegou ao servidor");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(consulta);
    let prazo = Instant::now() + Duration::from_secs(10);
    let outcome = loop {
        if let Ok(outcome) = resposta.try_recv() {
            break outcome;
        }
        assert!(Instant::now() < prazo, "o servidor não interrompeu a conferência");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(matches!(outcome, Err(db::DbError::Cancelled)), "{outcome:?}");

    // sem soltar a conferência, o limite de tempo do servidor encerra a espera na trava
    let (_consulta, resposta) = db::ConferenciaQuery::start(
        info.clone(),
        banco.clone(),
        cheia.clone(),
        conferencia_sql(&tables, &cheia).unwrap(),
    )
    .unwrap();
    let inicio = Instant::now();
    let outcome = loop {
        if let Ok(outcome) = resposta.try_recv() {
            break outcome;
        }
        assert!(inicio.elapsed() < Duration::from_secs(30), "o limite de tempo não chegou ao servidor");
        std::thread::sleep(Duration::from_millis(20));
    };
    let decorrido = inicio.elapsed();
    let mensagem = match outcome {
        Err(db::DbError::Conferencia(texto)) => texto,
        outro => panic!("{outro:?}"),
    };
    assert_eq!(
        mensagem,
        format!("A conferência passou de {} s no servidor e foi interrompida.", mygui_core::er::TEMPO_SEGUNDOS)
    );
    assert!(decorrido >= Duration::from_secs(4) && decorrido < Duration::from_secs(15), "{decorrido:?}");
    trava.query("UNLOCK TABLES", 0).unwrap();

    s.query("DROP VIEW IF EXISTS _mygui_conf_visao", 0).unwrap();
    s.query(
        "DROP TABLE IF EXISTS _mygui_conf_pedido, _mygui_conf_cliente, _mygui_conf_sem_indice, _mygui_conf_vazia",
        0,
    )
    .unwrap();
}

#[test]
fn links_without_declared_fk() {
    let Some(mut s) = session() else { return };
    let Some(db) = s.current_db().unwrap() else { return };
    s.query("DROP TABLE IF EXISTS _mygui_lk_jobs, _mygui_lk_sentence", 0).unwrap();
    s.query("CREATE TABLE _mygui_lk_sentence (id INT PRIMARY KEY)", 0).unwrap();
    s.query("CREATE TABLE _mygui_lk_jobs (id INT PRIMARY KEY, _mygui_lk_sentence_id INT, queue_id INT)", 0).unwrap();
    let links = s.links(&db, "_mygui_lk_jobs");
    s.query("DROP TABLE _mygui_lk_jobs, _mygui_lk_sentence", 0).unwrap();
    let got: Vec<_> = links
        .unwrap()
        .into_iter()
        .map(|l| (l.columns.join(","), l.ref_table, l.ref_columns.join(","), l.kind))
        .collect();
    assert_eq!(
        got,
        [
            ("_mygui_lk_sentence_id".into(), "_mygui_lk_sentence".into(), "id".into(), db::LinkKind::Inferred),
            ("id".into(), "_mygui_lk_jobs".into(), "id".into(), db::LinkKind::Primary),
        ]
    );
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
    // num JOIN com alias, a origem traz o alias e a tabela/coluna reais (o ↗ das FKs usa isso)
    let j = s
        .query("SELECT a.id AS x, b.nome FROM _mygui_ed a JOIN _mygui_ed b ON b.id = a.id", 10)
        .unwrap()
        .pop()
        .unwrap();
    let o: Vec<_> = j.origins.iter().map(|o| (o.table.as_str(), o.org_table.as_str(), o.org_name.as_str())).collect();
    assert_eq!(o, [("a", "_mygui_ed", "id"), ("b", "_mygui_ed", "nome")]);
    assert!(s.check_edit_table(None, "_mygui_ed").is_ok());
    assert!(s.check_edit_table(Some(&dbname), "_mygui_ed").is_ok());
    assert_eq!(
        s.check_edit_table(None, "_mygui_ed_v").unwrap_err().to_string(),
        "A edição está disponível para tabelas permanentes."
    );
    assert_eq!(
        s.check_edit_table(None, "_mygui_ed; DELETE FROM _mygui_ed; -- ").unwrap_err().to_string(),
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
    let p = plan::parse(&plan_val.plan).unwrap();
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
        on_delete: "RESTRICT".into(),
        on_update: "RESTRICT".into(),
        kind: db::LinkKind::Declared,
    };

    for (tricky, expected_cell) in [("O'Brien \\ x", "O'Brien \\ x"), ("a\\b\0c", "a\\b\0c")] {
        let insert = db::edit::insert_sql(
            &dbname,
            "_mygui_esc",
            &[("k".into(), Some(tricky.into())), ("v".into(), Some("ok".into()))],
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
fn edit_revalida_a_tabela_e_deixa_bit_de_fora_da_inclusao() {
    use db::edit::{self, Change, ChangeKind};
    let Some(mut s) = session() else { return };
    let Some(dbname) = s.current_db().unwrap() else { return };
    let info = s.info().clone();
    s.query("DROP TABLE IF EXISTS _mygui_ed2", 0).unwrap();
    s.query(
        "CREATE TABLE _mygui_ed2 (id INT PRIMARY KEY, nome VARCHAR(20) NOT NULL, flag BIT(8) NULL, \
         obs VARCHAR(20) NULL) ENGINE=InnoDB",
        0,
    )
    .unwrap();
    s.query("INSERT INTO _mygui_ed2 (id, nome, flag, obs) VALUES (1, 'a', b'00000001', 'x')", 0).unwrap();

    let r = s.query("SELECT * FROM _mygui_ed2 ORDER BY id", 100).unwrap().pop().unwrap();
    let ed = s.table_edit(&dbname, "_mygui_ed2", &r.columns).unwrap();
    assert_eq!(ed.editable, [1, 3], "BIT não é editável pela grade");
    assert_eq!(ed.not_null, [0, 1], "id e nome são NOT NULL; flag e obs aceitam NULL");

    // a inclusão não oferece o BIT (fica com o DEFAULT) e recusa coluna repetida
    let names: Vec<_> =
        edit::insert_fields(&info, &dbname, "_mygui_ed2").unwrap().into_iter().map(|f| f.name).collect();
    assert_eq!(names, ["id", "nome", "obs"]);
    let repetida = [("id".into(), Some("2".into())), ("id".into(), Some("3".into()))];
    let e = edit::insert_row(&info, &dbname, "_mygui_ed2", &repetida).unwrap_err().to_string();
    assert!(e.contains("mais de uma vez"), "{e}");
    edit::insert_row(
        &info,
        &dbname,
        "_mygui_ed2",
        &[("id".into(), Some("2".into())), ("nome".into(), Some("b".into()))],
    )
    .unwrap();

    // obs deixa de ser editável (vira BLOB): a gravação é recusada, sem mexer nas linhas
    s.query("ALTER TABLE _mygui_ed2 MODIFY obs BLOB NULL", 0).unwrap();
    let change = [Change { row: r.rows[0].clone(), kind: ChangeKind::Update(vec![(3, Some("novo".into()))]) }];
    let e = edit::apply_changes(&info, &ed, &r.columns, &change).unwrap_err().to_string();
    assert!(e.contains("A tabela mudou"), "{e}");

    s.query("DROP TABLE _mygui_ed2", 0).unwrap();
}

/// Nomes que diferem só na caixa: no Linux são tabelas diferentes, e o `information_schema` não
/// deve misturá-las em `schema()` nem em `foreign_keys()`. Também confere o rótulo do servidor.
#[test]
fn schema_e_fks_separam_nomes_so_de_caixa_e_rotulo_real() {
    let Some(mut s) = session() else { return };
    s.read_server_label().unwrap();
    let label = s.server_label().to_string();
    assert!(label.starts_with("MySQL ") || label.starts_with("MariaDB "), "rótulo: {label}");
    assert!(!label.contains("5.5.5"), "rótulo não pode trazer o 5.5.5 do handshake: {label}");

    for sql in [
        "DROP TABLE IF EXISTS mygui_it_filho, mygui_it_Filho, mygui_it_pai, mygui_it_Pai",
        "CREATE TABLE mygui_it_pai (id INT PRIMARY KEY)",
        "CREATE TABLE mygui_it_Pai (id INT PRIMARY KEY, n INT)",
        "CREATE TABLE mygui_it_filho (pai INT, CONSTRAINT fk_it_a FOREIGN KEY (pai) REFERENCES mygui_it_pai (id))",
        "CREATE TABLE mygui_it_Filho (pai INT, CONSTRAINT fk_it_b FOREIGN KEY (pai) REFERENCES mygui_it_Pai (id))",
    ] {
        s.query(sql, 10).unwrap();
    }

    let mut schema = s.schema().unwrap();
    let wanted: Vec<String> =
        schema.tables.iter().filter(|t| t.name.starts_with("mygui_it_")).map(|t| t.name.clone()).collect();
    assert!(schema.tables.iter().all(|t| !t.loaded), "a lista não traz colunas");
    let db = s.info().db.clone().unwrap();
    schema.set_columns(&wanted, s.columns(&db, &wanted).unwrap());
    let cols = |name: &str| -> Vec<String> {
        schema.tables.iter().filter(|t| t.name == name).flat_map(|t| t.columns.iter().map(|c| c.name.clone())).collect()
    };
    assert_eq!(cols("mygui_it_pai"), ["id"]);
    assert_eq!(cols("mygui_it_Pai"), ["id", "n"]);
    assert_eq!(cols("mygui_it_filho"), ["pai"]);
    assert_eq!(cols("mygui_it_Filho"), ["pai"]);
    assert_eq!(schema.tables.iter().filter(|t| t.name.starts_with("mygui_it_")).count(), 4);

    let fks = s.foreign_keys(&db, "mygui_it_filho").unwrap();
    assert_eq!(fks.len(), 1, "{fks:?}");
    assert_eq!(fks[0].name, "fk_it_a");
    assert_eq!(fks[0].ref_table, "mygui_it_pai");
    let fks = s.foreign_keys(&db, "mygui_it_Filho").unwrap();
    assert_eq!(fks.len(), 1, "{fks:?}");
    assert_eq!(fks[0].ref_table, "mygui_it_Pai");

    s.query("DROP TABLE IF EXISTS mygui_it_filho, mygui_it_Filho, mygui_it_pai, mygui_it_Pai", 10).unwrap();
}

#[test]
fn test_connection_reports_server_and_latency() {
    let Ok(url) = std::env::var("MYGUI_TEST_DSN") else { return };
    let info = db::ConnInfo::from_url(&url).unwrap();
    let t = db::test_connection(&info).expect("testar");
    assert!(t.server.starts_with("MySQL ") || t.server.starts_with("MariaDB "), "{}", t.server);
    assert!(t.latency < std::time::Duration::from_secs(5));

    let wrong = db::ConnInfo { password: Some("senha-errada-xyz".into()), ..info };
    assert!(db::test_connection(&wrong).is_err());
}

#[test]
fn creates_and_drops_an_index_on_a_separate_connection() {
    let Some(mut s) = session() else { return };
    let Some(db_name) = s.current_db().unwrap() else { return };
    for sql in ["DROP TABLE IF EXISTS _mygui_ix_t", "CREATE TABLE _mygui_ix_t (id INT PRIMARY KEY, a INT, b INT)"] {
        s.query(sql, 10).unwrap();
    }
    let info = s.info().clone();
    let new = db::NewIndex {
        db: db_name.clone(),
        table: "_mygui_ix_t".into(),
        name: "ix_b_a".into(),
        columns: vec!["b".into(), "a".into()],
        unique: false,
    };
    db::create_index(&info, &new).expect("criar índice");
    let keys = |s: &mut db::Session| -> Vec<(String, String)> {
        let r = s.query(&format!("SHOW INDEX FROM `_mygui_ix_t` FROM `{db_name}`"), 100).unwrap();
        let col = |n: &str| r[0].columns.iter().position(|c| c == n).unwrap();
        let (k, c) = (col("Key_name"), col("Column_name"));
        r[0].rows.iter().map(|row| (row[k].as_deref().unwrap().into(), row[c].as_deref().unwrap().into())).collect()
    };
    let after_create = keys(&mut s);
    assert!(after_create.contains(&("ix_b_a".into(), "b".into())), "{after_create:?}");
    // duplicado: o servidor recusa
    assert!(db::create_index(&info, &new).is_err());
    db::drop_index(&info, &db_name, "_mygui_ix_t", "ix_b_a").expect("excluir índice");
    db::drop_index(&info, &db_name, "_mygui_ix_t", "PRIMARY").expect("excluir chave primária");
    assert!(keys(&mut s).is_empty());
    s.query("DROP TABLE IF EXISTS _mygui_ix_t", 10).unwrap();
}

#[test]
fn schema_without_database_is_empty_not_an_error() {
    let Ok(url) = std::env::var("MYGUI_TEST_DSN") else { return };
    let info = db::ConnInfo { db: None, ..db::ConnInfo::from_url(&url).unwrap() };
    let mut s = db::Session::connect(&info).expect("conectar sem banco");
    let schema = s.schema().expect("sem banco não é erro");
    assert!(schema.tables.is_empty());
    assert!(!s.databases().expect("SHOW DATABASES").is_empty());
}

#[test]
fn explain_traz_aviso_tabela_e_consulta_reescrita() {
    let Some(mut s) = session() else { return };
    let var = |s: &mut db::Session| {
        let sets = s.query("SELECT CAST(@@SESSION.explain_json_format_version AS CHAR)", 1).ok()?;
        sets.first()?.rows.first()?[0].as_deref().map(str::to_string)
    };
    let before = var(&mut s);
    let report = s.explain("SELECT 1 AS n").unwrap();
    // só o MySQL manda a consulta reescrita (nota 1003) no EXPLAIN FORMAT=JSON; o MariaDB só com EXTENDED
    if !report.server.is_mariadb() {
        assert!(report.rewritten.as_deref().is_some_and(|r| r.contains("select")), "{:?}", report.rewritten);
    }
    assert!(!report.tabular.columns.is_empty() && !report.tabular.rows.is_empty());
    assert!(matches!(report.server.flavor.as_str(), "MySQL" | "MariaDB"));
    // o EXPLAIN não deixa a sessão com outro formato de JSON
    assert_eq!(var(&mut s), before);
}

#[test]
fn medir_so_aceita_leitura_e_devolve_tempo() {
    let Some(mut s) = session() else { return };
    assert!(matches!(s.measure_query("DELETE FROM _mygui_nao_existe", &|| false), Err(db::DbError::Explain(_))));
    let info = s.server_info().unwrap();
    if info.can_measure() {
        let m = s.measure_query("SELECT SLEEP(0.01)", &|| false).unwrap();
        assert!(m.ms >= 0.0);
    }
}

#[test]
fn explain_forca_json_v1_e_restaura_o_formato_da_sessao() {
    let Some(mut s) = session() else { return };
    if !s.server_info().unwrap().can_measure() || s.server_info().unwrap().is_mariadb() {
        return;
    }
    // só o MySQL 8.3+ tem a variável; antes, a tentativa de mudar falha e não há o que conferir
    if s.query("SET @@SESSION.explain_json_format_version = 2", 1).is_err() {
        return;
    }
    let report = s.explain("SELECT 1 AS n").unwrap();
    // o diagrama só lê o v1: o plano veio no formato 1 mesmo com a sessão no 2
    assert!(plan::parse(&report.plan).is_ok(), "{}", report.plan);
    let v = s.query("SELECT CAST(@@SESSION.explain_json_format_version AS CHAR)", 1).unwrap();
    assert_eq!(v[0].rows[0][0].as_deref(), Some("2"));
}

#[test]
fn medir_de_verdade_devolve_tempo_do_servidor() {
    let Some(mut s) = session() else { return };
    let info = s.server_info().unwrap();
    if !info.can_measure() {
        return;
    }
    // `SELECT SLEEP()` seria resolvida antes da execução (raiz "Rows fetched before execution")
    let heavy = "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 1000) SELECT COUNT(*) FROM c a JOIN c b";
    let m = s.measure_query(heavy, &|| false).unwrap();
    assert!(m.server_ms && m.ms > 0.0, "{m:?}");
    // o ANALYZE FORMAT=JSON do MariaDB não informa as linhas
    if !info.is_mariadb() {
        assert_eq!(m.rows, Some(1.0), "{m:?}");
    }
    // consulta rápida roda duas vezes e fica com o menor tempo; cancelada entre as duas, só uma
    let m = s.measure_query("SELECT 1", &|| true).unwrap();
    assert!(m.ms < 2000.0);
    assert!(matches!(s.measure_query("UPDATE _mygui_nao_existe SET a = 1", &|| false), Err(db::DbError::Explain(_))));
}

/// Painel do servidor (#36) contra um servidor de verdade: uma espera de bloqueio real entre duas
/// sessões de teste, o processo da própria sessão, a réplica, o ranking, a pulsação e o `KILL` só
/// numa conexão criada aqui.
#[test]
fn painel_do_servidor_contra_servidor_real() {
    use db::server_panel::{self as painel, PainelError};
    use std::time::{Duration, Instant};
    let Some(mut a) = session() else { return };
    let Some(_dbname) = a.current_db().unwrap() else { return };
    let info = a.info().clone();
    let ver = a.server_info().unwrap();
    a.query("DROP TABLE IF EXISTS _mygui_painel_lock", 0).unwrap();
    a.query("CREATE TABLE _mygui_painel_lock (id INT PRIMARY KEY, v INT) ENGINE=InnoDB", 0).unwrap();
    let id_a = u64::from(a.connection_id());
    // A insere uma chave nova sem commit (lock implícito); B insere a mesma chave e espera por A.
    // É o caso em que o thread que materializa o lock não é o dono da transação.
    a.query("START TRANSACTION", 0).unwrap();
    a.query("INSERT INTO _mygui_painel_lock VALUES (2, 0)", 0).unwrap();
    let mut b = db::Session::connect(&info).unwrap();
    let id_b = u64::from(b.connection_id());
    let espera = std::thread::spawn(move || {
        b.query("SET SESSION innodb_lock_wait_timeout = 10", 0).unwrap();
        b.query("INSERT INTO _mygui_painel_lock VALUES (2, 0)", 0).is_ok()
    });

    // observador: consulta a cada 200 ms (o cache do information_schema do InnoDB demora a renovar)
    let mut c = db::Session::connect(&info).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut visto: Option<Result<Vec<painel::Bloqueio>, PainelError>> = None;
    while Instant::now() < deadline {
        match c.bloqueios(&ver) {
            Ok(lista) if lista.iter().any(|x| x.bloqueado == id_b && x.bloqueador == id_a) => {
                visto = Some(Ok(lista));
                break;
            }
            Ok(_) => {}
            Err(e) => {
                visto = Some(Err(e));
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let processos = c.processos(&ver);
    let top = c.top_consultas(10);
    // desfaz antes de qualquer assert: uma falha não pode deixar a linha travada
    a.query("ROLLBACK", 0).unwrap();
    espera.join().unwrap();
    a.query("DROP TABLE _mygui_painel_lock", 0).unwrap();

    let bloqueios = visto.unwrap_or_else(|| Ok(vec![])).expect("bloqueios()");
    let espera_achada = bloqueios.iter().find(|x| x.bloqueado == id_b && x.bloqueador == id_a).cloned();
    let e = espera_achada.unwrap_or_else(|| panic!("espera de {id_b} por {id_a} não apareceu: {bloqueios:?}"));
    assert!(e.tabela.as_deref().is_some_and(|t| t.contains("_mygui_painel_lock")), "{e:?}");
    assert!(e.sql.as_deref().is_some_and(|s| s.starts_with("INSERT INTO _mygui_painel_lock")), "{e:?}");
    let cad = painel::cadeias(&bloqueios);
    assert!(cad.cadeias.contains(&vec![id_a, id_b]), "{cad:?}");

    let processos = processos.expect("processos()");
    assert!(processos.iter().any(|p| p.id == id_a) && processos.iter().any(|p| p.id == id_b), "{processos:?}");
    // o INFO chega cortado, com o tamanho e o MD5 do texto inteiro: a conferência do KILL QUERY usa os dois
    let bloqueado = processos.iter().find(|p| p.id == id_b).expect("processo bloqueado");
    assert!(bloqueado.sql_tamanho.is_some() && bloqueado.sql_md5.is_some(), "{bloqueado:?}");

    // o Performance Schema decide o que é esperado no ranking, não o sabor do servidor
    let ps_ligado = c.query("SELECT @@performance_schema", 1).unwrap()[0].rows[0][0].as_deref() == Some("1");
    match (ps_ligado, top) {
        (false, Err(PainelError::Indisponivel(m))) => assert!(m.contains("Performance Schema"), "{m}"),
        (true, Ok(_)) => {}
        (true, Err(PainelError::Indisponivel(m))) => assert!(m.contains("statements_digest"), "{m}"),
        (ps, outro) => panic!("performance_schema ligado = {ps}: {outro:?}"),
    }

    // versão falsa: o item dá erro e o seguinte, na mesma sessão, continua dando resultado
    let ruim = if ver.is_mariadb() {
        db::ServerInfo { flavor: "MySQL".into(), version: "8.0.36".into() }
    } else {
        db::ServerInfo { flavor: "MySQL".into(), version: "5.7.44".into() }
    };
    assert!(c.bloqueios(&ruim).is_err());
    assert!(c.status_global().unwrap().contains_key("Threads_connected"));

    // servidor de teste sem réplica: nenhum dado, sem erro
    assert!(c.replicacao(&ver).unwrap().is_empty());
    assert!(c.variaveis().unwrap().contains_key("version"));
    assert!(c.ultimo_deadlock().is_ok());

    let antes = c.amostra_status().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let depois = c.amostra_status().unwrap();
    let pulso = painel::pulso(&antes, &depois);
    assert!(!pulso.reiniciou, "{pulso:?}");
    assert!(pulso.threads_conectadas.is_some(), "{pulso:?}");
    assert!(pulso.qps.is_some_and(|q| q >= 0.0), "{pulso:?}");

    // KILL só numa conexão criada aqui; id zero é recusado antes de qualquer conexão
    assert!(matches!(painel::kill_processo(&info, 0, false), Err(PainelError::IdInvalido)));
    let mut vitima = db::Session::connect(&info).unwrap();
    let id_v = u64::from(vitima.connection_id());
    painel::kill_processo(&info, id_v, false).unwrap();
    let mut morreu = false;
    for _ in 0..50 {
        if vitima.query("SELECT 1", 1).is_err() {
            morreu = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(morreu, "KILL {id_v} não derrubou a conexão de teste");
}

/// O cadeado do cabeçalho (#23): sem TLS não há cifra; com TLS exigido, a cifra da sessão aparece.
#[test]
fn ssl_cipher_reflects_the_session() {
    let Ok(url) = std::env::var("MYGUI_TEST_DSN") else { return };
    let mut info = db::ConnInfo::from_url(&url).unwrap();
    info.ssl_mode = db::SslMode::Disabled;
    let mut plain = db::Session::connect(&info).unwrap();
    assert_eq!(plain.ssl_cipher().unwrap(), None);
    // nem todo servidor de teste tem TLS (MariaDB 10.11 sem certificado): aí não há o que conferir
    info.ssl_mode = db::SslMode::Required;
    if let Ok(mut tls) = db::Session::connect(&info) {
        assert!(tls.ssl_cipher().unwrap().is_some_and(|c| !c.is_empty()));
        // o cadeado de REQUIRED avisa que o certificado não foi validado (#174)
        let badge = db::TlsState::from_query(tls.ssl_cipher()).badge(db::SslMode::Required).unwrap();
        assert!(badge.starts_with("🔒 ") && badge.ends_with("certificado não validado"), "{badge}");
    }
    // PREFERRED: com TLS no servidor, mostra a cifra; sem, cai para sem TLS e avisa
    info.ssl_mode = db::SslMode::Preferred;
    let mut preferred = db::Session::connect(&info).unwrap();
    let badge = db::TlsState::from_query(preferred.ssl_cipher()).badge(db::SslMode::Preferred).unwrap();
    assert!(badge.starts_with("🔒 ") || badge == "🔓 sem TLS", "{badge}");
}

/// Apaga os bancos do teste mesmo quando uma asserção ou o teste falha (panic).
struct LimpezaDeBancos {
    info: db::ConnInfo,
    nomes: Vec<&'static str>,
}

impl LimpezaDeBancos {
    fn nova(s: &db::Session, nomes: &[&'static str]) -> Self {
        Self { info: s.info().clone(), nomes: nomes.to_vec() }
    }
}

impl Drop for LimpezaDeBancos {
    fn drop(&mut self) {
        let Ok(mut s) = db::Session::connect(&self.info) else { return };
        for nome in &self.nomes {
            let _ = s.query(&format!("DROP DATABASE IF EXISTS {nome}"), 0);
        }
    }
}

fn aplicar_script(base: &db::Session, banco: &str, roteiro: &str) -> db::DbResult<()> {
    let instrucoes = mygui_core::sql::statements(roteiro).map_err(|e| db::DbError::Edit(e.to_string()))?;
    let info = db::ConnInfo { db: Some(banco.to_string()), ..base.info().clone() };
    let mut alvo = db::Session::connect(&info)?;
    for instr in &instrucoes {
        alvo.query(&roteiro[instr.from..instr.body_end], 0)?;
    }
    Ok(())
}

#[test]
fn schema_read_de_dois_bancos_iguais_da_diff_vazio() {
    let Some(mut s) = session() else { return };
    let a = "_mygui_diff_37_igual_a";
    let b = "_mygui_diff_37_igual_b";
    let _limpeza = LimpezaDeBancos::nova(&s, &[a, b]);
    let resultado = (|| -> db::DbResult<(db::Leitura, db::Leitura)> {
        for db in [a, b] {
            s.query(&format!("DROP DATABASE IF EXISTS {db}"), 0)?;
            s.query(&format!("CREATE DATABASE {db}"), 0)?;
            s.query(
                &format!("CREATE TABLE {db}.cliente (id INT PRIMARY KEY, nome VARCHAR(30) NOT NULL COMMENT 'nome d''água \\\\ fim') ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='d''água \\\\ fim'"),
                0,
            )?;
            s.query(
                &format!("CREATE TABLE {db}.conta (id INT PRIMARY KEY, a INT NOT NULL, b INT NOT NULL, soma INT GENERATED ALWAYS AS (a + b) STORED, criado_em TIMESTAMP NULL DEFAULT CURRENT_TIMESTAMP) ENGINE=InnoDB"),
                0,
            )?;
            s.query(
                &format!("CREATE TABLE {db}.pedido (id INT PRIMARY KEY, cliente_id INT NOT NULL, status INT NOT NULL, INDEX ix_ped_cli (cliente_id, status), CONSTRAINT fk_ped_cli FOREIGN KEY (cliente_id) REFERENCES {db}.cliente (id)) ENGINE=InnoDB"),
                0,
            )?;
            s.query(&format!("CREATE VIEW {db}.v_base AS SELECT id, nome FROM {db}.cliente"), 0)?;
            s.query(&format!("CREATE VIEW {db}.v_topo AS SELECT id FROM {db}.v_base"), 0)?;
            s.query(&format!("CREATE PROCEDURE {db}.p_conta() BEGIN SELECT COUNT(*) FROM cliente; SELECT 1; END"), 0)?;
        }
        let leitura_a = s.ler_banco(a)?;
        let leitura_b = s.ler_banco(b)?;
        Ok((leitura_a, leitura_b))
    })();
    let (leitura_a, leitura_b) = resultado.unwrap();

    assert_eq!(leitura_a.banco.tabelas.len(), 3);
    assert_eq!(leitura_a.banco.codigo.len(), 3);
    let dif = mygui_core::schema_diff::diff(&leitura_a.banco, &leitura_b.banco);
    assert!(dif.vazia(), "{}", mygui_core::schema_diff::script(&dif));
    assert!(leitura_a.avisos.iter().any(|aviso| aviso.contains("DEFINER")), "avisos: {:?}", leitura_a.avisos);
    let cliente = leitura_a.banco.tabelas.iter().find(|t| t.nome == "cliente").unwrap();
    assert_eq!(cliente.comentario, "d'água \\ fim");
    let nome = cliente.colunas.iter().find(|c| c.nome == "nome").unwrap();
    assert_eq!(nome.comentario, "nome d'água \\ fim");
    let soma = leitura_a
        .banco
        .tabelas
        .iter()
        .find(|t| t.nome == "conta")
        .unwrap()
        .colunas
        .iter()
        .find(|c| c.nome == "soma")
        .unwrap();
    assert!(soma.gerada.as_ref().is_some_and(|g| g.armazenada), "gerada: {:?}", soma.gerada);
}

#[test]
fn schema_read_script_ativo_no_destino_deixa_so_o_comentado() {
    let Some(mut s) = session() else { return };
    let src = "_mygui_diff_37_src";
    let dest = "_mygui_diff_37_dest";
    let _limpeza = LimpezaDeBancos::nova(&s, &[src, dest]);
    let resultado = (|| -> db::DbResult<(
        db::Leitura,
        db::Leitura,
        db::Leitura,
        mygui_core::schema_diff::Diferencas,
        db::Leitura,
        mygui_core::schema_diff::Diferencas,
    )> {
            for db in [src, dest] {
                s.query(&format!("DROP DATABASE IF EXISTS {db}"), 0)?;
                s.query(&format!("CREATE DATABASE {db}"), 0)?;
            }

            for sql in [
                format!("CREATE TABLE {dest}.cliente (id INT PRIMARY KEY, nome VARCHAR(20) NOT NULL COMMENT 'antes', ativo TINYINT(1) NULL) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='antes'"),
                format!("CREATE TABLE {dest}.conta (id INT PRIMARY KEY, a INT NOT NULL, b INT NOT NULL, criado_em TIMESTAMP NULL) ENGINE=InnoDB"),
                format!("CREATE TABLE {dest}.item (id INT PRIMARY KEY, a INT NOT NULL, b INT NOT NULL, c INT NOT NULL, INDEX ix_muda (a)) ENGINE=InnoDB"),
                format!("CREATE TABLE {dest}.pedido (id INT PRIMARY KEY, cliente_id INT NOT NULL, status INT NOT NULL) ENGINE=InnoDB"),
                format!("CREATE TABLE {dest}.ciclo_a (id INT PRIMARY KEY, b_id INT NULL, INDEX ix_ciclo_a_b (b_id)) ENGINE=InnoDB"),
                format!("CREATE TABLE {dest}.ciclo_b (id INT PRIMARY KEY, a_id INT NULL, INDEX ix_ciclo_b_a (a_id)) ENGINE=InnoDB"),
                format!("CREATE TABLE {dest}.sobra (id INT PRIMARY KEY) ENGINE=InnoDB"),
            ] {
                s.query(&sql, 0)?;
            }
            s.query(&format!("CREATE VIEW {dest}.v_so_destino AS SELECT id FROM {dest}.cliente"), 0)?;
            s.query(
                &format!("CREATE PROCEDURE {dest}.p_so_destino() BEGIN SELECT COUNT(*) FROM {dest}.cliente; END"),
                0,
            )?;

            for sql in [
                format!("CREATE TABLE {src}.cliente (id INT PRIMARY KEY, nome VARCHAR(80) NOT NULL COMMENT 'd''água \\\\ fim', ativo TINYINT(1) NULL, novo_campo INT NULL) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='d''água \\\\ fim'"),
                format!("CREATE TABLE {src}.conta (id INT PRIMARY KEY, a INT NOT NULL, b INT NOT NULL, criado_em TIMESTAMP NULL DEFAULT CURRENT_TIMESTAMP, soma INT GENERATED ALWAYS AS (a + b) STORED) ENGINE=InnoDB"),
                format!("CREATE TABLE {src}.item (id INT PRIMARY KEY, a INT NOT NULL, b INT NOT NULL, c INT NOT NULL, INDEX ix_muda (a, b), INDEX ix_novo (c)) ENGINE=InnoDB"),
                format!("CREATE TABLE {src}.pedido (id INT PRIMARY KEY, cliente_id INT NOT NULL, status INT NOT NULL, INDEX ix_ped_cli (cliente_id, status), CONSTRAINT fk_ped_cli FOREIGN KEY (cliente_id) REFERENCES {src}.cliente (id) ON DELETE CASCADE ON UPDATE RESTRICT) ENGINE=InnoDB"),
                format!("CREATE TABLE {src}.ciclo_a (id INT PRIMARY KEY, b_id INT NULL, INDEX ix_ciclo_a_b (b_id)) ENGINE=InnoDB"),
                format!("CREATE TABLE {src}.ciclo_b (id INT PRIMARY KEY, a_id INT NULL, INDEX ix_ciclo_b_a (a_id)) ENGINE=InnoDB"),
                format!(
                    "ALTER TABLE {src}.ciclo_a ADD CONSTRAINT fk_a_b FOREIGN KEY (b_id) \
                 REFERENCES {src}.ciclo_b (id) ON DELETE SET NULL ON UPDATE CASCADE"
                ),
                format!(
                    "ALTER TABLE {src}.ciclo_b ADD CONSTRAINT fk_b_a FOREIGN KEY (a_id) \
                 REFERENCES {src}.ciclo_a (id) ON DELETE RESTRICT ON UPDATE RESTRICT"
                ),
                format!("CREATE VIEW {src}.v_base AS SELECT id, nome FROM {src}.cliente"),
                format!("CREATE VIEW {src}.v_topo AS SELECT id FROM {src}.v_base"),
                format!(
                    "CREATE PROCEDURE {src}.p_conta() BEGIN \
                   SELECT COUNT(*) FROM {src}.cliente; \
                   SELECT '{src}.cliente' AS nome; \
                 END"
                ),
            ] {
                s.query(&sql, 0)?;
            }

            let origem = s.ler_banco(src)?;
            let antes = s.ler_banco(dest)?;
            let dif = mygui_core::schema_diff::diff(&origem.banco, &antes.banco);
            let roteiro = mygui_core::schema_diff::script(&dif);
            aplicar_script(&s, dest, &roteiro)?;

            let depois = s.ler_banco(dest)?;
            let novo = mygui_core::schema_diff::diff(&origem.banco, &depois.banco);
            let roteiro_novo = mygui_core::schema_diff::script(&novo);
            aplicar_script(&s, dest, &roteiro_novo)?;

            let depois2 = s.ler_banco(dest)?;
            let novo2 = mygui_core::schema_diff::diff(&origem.banco, &depois2.banco);
            Ok((origem, antes, depois, novo, depois2, novo2))
        })();
    let (origem, antes, depois, novo, depois2, novo2) = resultado.unwrap();

    let cliente = origem.banco.tabelas.iter().find(|t| t.nome == "cliente").unwrap();
    assert_eq!(cliente.comentario, "d'água \\ fim");
    let nome = cliente.colunas.iter().find(|c| c.nome == "nome").unwrap();
    assert_eq!(nome.comentario, "d'água \\ fim");
    assert!(nome.tipo.eq_ignore_ascii_case("varchar(80)"));
    let conta = origem.banco.tabelas.iter().find(|t| t.nome == "conta").unwrap();
    let soma = conta.colunas.iter().find(|c| c.nome == "soma").unwrap();
    assert!(soma.gerada.as_ref().is_some_and(|g| g.armazenada), "gerada: {:?}", soma.gerada);
    let criado = conta.colunas.iter().find(|c| c.nome == "criado_em").unwrap();
    assert!(
        matches!(criado.padrao, Some(mygui_core::schema_diff::Padrao::Expressao(_))),
        "padrão: {:?}",
        criado.padrao
    );
    let proc = origem.banco.codigo.iter().find(|c| c.nome == "p_conta").unwrap();
    assert!(proc.definicao.contains(&format!("'{src}.cliente'")), "{}", proc.definicao);
    assert!(
        origem.banco.codigo.iter().all(|c| !c.definicao.contains(&format!("`{src}`."))),
        "sobrou qualificador do banco de origem"
    );
    assert!(origem.avisos.iter().any(|aviso| aviso.contains("DEFINER")), "avisos: {:?}", origem.avisos);

    for leitura in [&depois, &depois2] {
        assert!(leitura.banco.tabelas.iter().any(|t| t.nome == "sobra"), "tabela só do destino sumiu");
        assert!(
            leitura
                .banco
                .codigo
                .iter()
                .any(|c| c.nome == "v_so_destino" && c.tipo == mygui_core::schema_diff::TipoCodigo::View),
            "view só do destino sumiu"
        );
        assert!(
            leitura
                .banco
                .codigo
                .iter()
                .any(|c| c.nome == "p_so_destino" && c.tipo == mygui_core::schema_diff::TipoCodigo::Procedure),
            "procedure só do destino sumiu"
        );
    }

    let dif = mygui_core::schema_diff::diff(&origem.banco, &antes.banco);
    assert!(!dif.vazia(), "os bancos deveriam diferir antes do script");
    let roteiro = mygui_core::schema_diff::script(&dif);
    let ativas = mygui_core::sql::statements(&roteiro).unwrap();
    assert!(!ativas.is_empty(), "o script não mostrou instruções ativas:\n{roteiro}");

    assert!(!novo.vazia(), "o diff novo deveria manter só o bloco comentado");
    let restante = mygui_core::schema_diff::script(&novo);
    let sobrou_ativo = mygui_core::sql::statements(&restante).unwrap();
    assert!(sobrou_ativo.is_empty(), "sobrou instrução ativa depois de rodar o script:\n{restante}");
    assert!(restante.contains("DESTRUTIVO") || restante.contains("PENDENTE"), "esperava bloco comentado:\n{restante}");

    let restante2 = mygui_core::schema_diff::script(&novo2);
    let sobrou_ativo2 = mygui_core::sql::statements(&restante2).unwrap();
    assert!(sobrou_ativo2.is_empty(), "sobrou instrução ativa depois de rodar o script de novo:\n{restante2}");
    assert!(
        restante2.contains("DESTRUTIVO") || restante2.contains("PENDENTE"),
        "esperava bloco comentado no diff seguinte:\n{restante2}"
    );
    for nome in ["sobra", "v_so_destino", "p_so_destino"] {
        assert!(restante.contains(nome), "faltou {nome} no bloco comentado:\n{restante}");
        assert!(restante2.contains(nome), "faltou {nome} no bloco comentado seguinte:\n{restante2}");
    }
}

#[test]
fn schema_read_expressoes_do_show_create_ida_e_volta() {
    let Some(mut s) = session() else { return };
    let src = "_mygui_diff_37_expr_src";
    let dest = "_mygui_diff_37_expr_dest";
    let _limpeza = LimpezaDeBancos::nova(&s, &[src, dest]);
    let resultado = (|| -> db::DbResult<(db::Leitura, String, mygui_core::schema_diff::Diferencas)> {
        for db in [src, dest] {
            s.query(&format!("DROP DATABASE IF EXISTS {db}"), 0)?;
            s.query(&format!("CREATE DATABASE {db}"), 0)?;
        }
        s.query(
            &format!(
                "CREATE TABLE {src}.t (a VARCHAR(20), \
                 g VARCHAR(80) GENERATED ALWAYS AS (concat(a,'x\\\\y')) VIRTUAL, \
                 d VARCHAR(80) DEFAULT (concat('it''s','b'))) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
            ),
            0,
        )?;
        let origem = s.ler_banco(src)?;
        let antes = s.ler_banco(dest)?;
        let dif = mygui_core::schema_diff::diff(&origem.banco, &antes.banco);
        let roteiro = mygui_core::schema_diff::script(&dif);
        aplicar_script(&s, dest, &roteiro)?;
        let depois = s.ler_banco(dest)?;
        let novo = mygui_core::schema_diff::diff(&origem.banco, &depois.banco);
        Ok((origem, roteiro, novo))
    })();
    let (origem, roteiro, novo) = resultado.unwrap();
    let mariadb = s.server_info().unwrap().is_mariadb();

    let t = &origem.banco.tabelas[0];
    let g = t.colunas.iter().find(|c| c.nome == "g").unwrap();
    let gexp = &g.gerada.as_ref().expect("expressão gerada").expressao;
    assert!(gexp.contains("concat("), "{gexp}");
    assert!(gexp.contains(r"'x\\y'"), "a barra precisa chegar escapada: {gexp}");
    if !mariadb {
        assert!(gexp.contains("_utf8mb4'"), "{gexp}");
    }
    let d = t.colunas.iter().find(|c| c.nome == "d").unwrap();
    let Some(mygui_core::schema_diff::Padrao::Expressao(dexpr)) = &d.padrao else {
        panic!("padrão de expressão: {:?}", d.padrao);
    };
    assert!(dexpr.contains("concat("), "{dexpr}");
    assert!(dexpr.contains("'it''s'") || dexpr.contains(r"'it\'s'"), "as aspas precisam chegar escapadas: {dexpr}");
    assert!(dexpr.contains("'b'"), "{dexpr}");
    if !mariadb {
        assert!(dexpr.contains("_utf8mb4'"), "{dexpr}");
    }
    assert!(!origem.avisos.iter().any(|a| a.contains("SHOW CREATE TABLE")), "{:?}", origem.avisos);
    assert!(!roteiro.contains("_latin1"), "{roteiro}");
    assert!(novo.vazia(), "{}", mygui_core::schema_diff::script(&novo));
}

#[test]
fn schema_read_spatial_sem_prefixo_ida_e_volta() {
    let Some(mut s) = session() else { return };
    let src = "_mygui_diff_37_spatial_src";
    let dest = "_mygui_diff_37_spatial_dest";
    let _limpeza = LimpezaDeBancos::nova(&s, &[src, dest]);
    let resultado = (|| -> db::DbResult<(db::Leitura, String, mygui_core::schema_diff::Diferencas)> {
        for db in [src, dest] {
            s.query(&format!("DROP DATABASE IF EXISTS {db}"), 0)?;
            s.query(&format!("CREATE DATABASE {db}"), 0)?;
        }
        s.query(
            &format!(
                "CREATE TABLE {src}.local (id INT PRIMARY KEY, p POINT NOT NULL, \
                 SPATIAL INDEX ix_p (p)) ENGINE=InnoDB"
            ),
            0,
        )?;
        let origem = s.ler_banco(src)?;
        let antes = s.ler_banco(dest)?;
        let dif = mygui_core::schema_diff::diff(&origem.banco, &antes.banco);
        let roteiro = mygui_core::schema_diff::script(&dif);
        aplicar_script(&s, dest, &roteiro)?;
        let depois = s.ler_banco(dest)?;
        let novo = mygui_core::schema_diff::diff(&origem.banco, &depois.banco);
        Ok((origem, roteiro, novo))
    })();
    let (origem, roteiro, novo) = resultado.unwrap();

    let t = &origem.banco.tabelas[0];
    let ix = t.indices.iter().find(|i| i.nome == "ix_p").expect("índice espacial");
    assert_eq!(ix.tipo, "SPATIAL");
    assert_eq!(ix.colunas[0].prefixo, None);
    assert!(!roteiro.contains("(32)"), "{roteiro}");
    assert!(novo.vazia(), "{}", mygui_core::schema_diff::script(&novo));
}

#[test]
fn schema_read_indice_invisivel_nao_gera_drop_nem_add() {
    let Some(mut s) = session() else { return };
    let src = "_mygui_diff_37_inv_src";
    let dest = "_mygui_diff_37_inv_dest";
    let _limpeza = LimpezaDeBancos::nova(&s, &[src, dest]);
    let mariadb = s.server_info().unwrap().is_mariadb();
    let opcao = if mariadb { "IGNORED" } else { "INVISIBLE" };
    let aviso_indice = if mariadb { "IGNORED (ignorado)" } else { "invisível" };
    let aviso_diff = if mariadb { "ignorado" } else { "invisível" };
    let resultado = (|| -> db::DbResult<(db::Leitura, db::Leitura, mygui_core::schema_diff::Diferencas)> {
        for db in [src, dest] {
            s.query(&format!("DROP DATABASE IF EXISTS {db}"), 0)?;
            s.query(&format!("CREATE DATABASE {db}"), 0)?;
        }
        for sql in [
            format!("CREATE TABLE {src}.sem_drop (id INT PRIMARY KEY, a INT, INDEX ix (a) {opcao}) ENGINE=InnoDB"),
            format!("CREATE TABLE {dest}.sem_drop (id INT PRIMARY KEY, a INT, INDEX ix (a)) ENGINE=InnoDB"),
            format!("CREATE TABLE {src}.sem_add (id INT PRIMARY KEY, a INT, INDEX ix (a)) ENGINE=InnoDB"),
            format!("CREATE TABLE {dest}.sem_add (id INT PRIMARY KEY, a INT, INDEX ix (a) {opcao}) ENGINE=InnoDB"),
        ] {
            s.query(&sql, 0)?;
        }
        let origem = s.ler_banco(src)?;
        let destino = s.ler_banco(dest)?;
        let dif = mygui_core::schema_diff::diff(&origem.banco, &destino.banco);
        Ok((origem, destino, dif))
    })();
    let (origem, destino, dif) = resultado.unwrap();

    assert!(origem.avisos.iter().any(|a| a.contains("ix") && a.contains(aviso_indice)), "{:?}", origem.avisos);
    assert!(destino.avisos.iter().any(|a| a.contains("ix") && a.contains(aviso_indice)), "{:?}", destino.avisos);
    assert!(dif.vazia(), "{}", mygui_core::schema_diff::script(&dif));
    assert!(dif.avisos.iter().any(|a| a.contains("ix") && a.contains(aviso_diff)), "{:?}", dif.avisos);
    let roteiro = mygui_core::schema_diff::script(&dif);
    assert!(!roteiro.contains("DROP INDEX") && !roteiro.contains("ADD INDEX"), "{roteiro}");
}

#[test]
fn schema_read_nome_igual_ao_banco_no_servidor() {
    let Some(mut s) = session() else { return };
    let db = "_mygui_diff_37_loja";
    let _limpeza = LimpezaDeBancos::nova(&s, &[db]);
    let resultado = (|| -> db::DbResult<db::Leitura> {
        s.query(&format!("DROP DATABASE IF EXISTS {db}"), 0)?;
        s.query(&format!("CREATE DATABASE {db}"), 0)?;
        for sql in [
            format!("CREATE TABLE `{db}`.`{db}` (`id` INT PRIMARY KEY, `{db}` INT) ENGINE=InnoDB"),
            format!("CREATE TABLE `{db}`.`t` (`id` INT PRIMARY KEY, `x` INT) ENGINE=InnoDB"),
            format!("CREATE VIEW `{db}`.`v_tab` AS SELECT `{db}`.`id`, `{db}`.`{db}` FROM `{db}`.`{db}`"),
            format!("CREATE VIEW `{db}`.`v_alias` AS SELECT `{db}`.`x` FROM `{db}`.`t` AS `{db}`"),
            format!(
                "CREATE PROCEDURE `{db}`.`p`(IN `{db}` INT) BEGIN \
                 UPDATE `{db}` SET `{db}` = `{db}` + 1 WHERE `{db}`.`id` = 1; END"
            ),
        ] {
            s.query(&sql, 0)?;
        }
        s.ler_banco(db)
    })();
    let leitura = resultado.unwrap();

    let v_tab = leitura.banco.codigo.iter().find(|c| c.nome == "v_tab").expect("view v_tab");
    assert!(v_tab.definicao.contains(&format!("`{db}`.`id` AS `id`")), "{}", v_tab.definicao);
    assert!(v_tab.definicao.contains(&format!("`{db}`.`{db}` AS `{db}`")), "{}", v_tab.definicao);
    assert!(v_tab.definicao.contains(&format!("from `{db}`")), "{}", v_tab.definicao);
    assert!(!v_tab.definicao.contains(&format!("`{db}`.`{db}`.`id`")), "{}", v_tab.definicao);

    let v_alias = leitura.banco.codigo.iter().find(|c| c.nome == "v_alias").expect("view v_alias");
    assert!(v_alias.definicao.contains(&format!("`{db}`.`x` AS `x`")), "{}", v_alias.definicao);
    assert!(v_alias.definicao.contains(&format!("from `t` `{db}`")), "{}", v_alias.definicao);

    let p = leitura.banco.codigo.iter().find(|c| c.nome == "p").expect("procedure p");
    assert!(p.definicao.contains(&format!("WHERE `{db}`.`id` = 1")), "{}", p.definicao);
    assert!(!p.definicao.contains("WHERE `id` = 1"), "{}", p.definicao);

    let avisos = leitura.avisos.join("\n");
    assert!(avisos.contains("v_alias") && avisos.contains(&format!("`{db}.`")), "{avisos}");
    assert!(avisos.contains("`p`") && avisos.contains("corpo"), "{avisos}");
}

#[test]
fn schema_read_banco_de_sistema_e_erro_claro() {
    let Some(mut s) = session() else { return };
    for nome in ["mysql", "information_schema"] {
        let err = s.ler_banco(nome).expect_err("banco de sistema deve ser erro");
        assert!(err.to_string().contains("sistema") && err.to_string().contains(nome), "{err}");
    }
}
