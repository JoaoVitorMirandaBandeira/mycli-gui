use super::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Modifiers, TestAppContext, WindowOptions};
use mygui_core::er::Confidence;
use mygui_db::ConnInfo;

fn preparar(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<ErView>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap();
            let connection = cx.new(|cx| Connection::new(info, None, cx));
            cx.new(|cx| {
                let mut v = ErView::new(connection, "sintetico".into(), window, cx);
                let map = Arc::new(Map::new(
                    ["foo-bar", "outra"].map(|name| ErTable { name: name.into(), columns: vec![] }).into(),
                    vec![],
                ));
                v.whole = Some(map.clone());
                v.map = Some(map);
                v
            })
        })
        .unwrap()
    })
}

#[gpui_kit::test]
fn busca_recebe_letras_e_sinais_sem_ajustar_mapa(cx: &mut TestAppContext) {
    let (handle, view) = preparar(cx);
    let before = cx
        .update_window(handle, |_, window, cx| {
            window.activate_window();
            window.render_frame(cx);
            view.update(cx, |v, cx| {
                v.transform = Transform { zoom: 0.7, offset: point(px(12.), px(34.)) };
                v.fitted = true;
                v.search.update(cx, |s, cx| s.focus(window, cx));
                (v.transform.zoom, v.transform.offset)
            })
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
    for key in ["f", "-", "=", "+"] {
        cx.simulate_keystrokes(handle, key);
    }
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.search.read(cx).value(), "f-=+");
        assert_eq!((v.transform.zoom, v.transform.offset), before);
    });
    cx.simulate_keystrokes(handle, "escape");
    cx.read(|cx| assert!(view.read(cx).search.read(cx).value().is_empty()));
    cx.simulate_keystrokes(handle, "f");
    cx.simulate_keystrokes(handle, "enter");
    cx.update_window(handle, |_, window, cx| {
        assert_eq!(view.read(cx).selected, BTreeSet::from([0]));
        assert!(view.read(cx).focus.is_focused(window));
        view.read(cx).search.clone().update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
    })
    .unwrap();
    cx.simulate_keystrokes(handle, "escape");
    cx.update_window(handle, |_, window, cx| assert!(view.read(cx).focus.is_focused(window))).unwrap();
}

#[gpui_kit::test]
fn selecao_combina_com_modificador_da_plataforma(cx: &mut TestAppContext) {
    let (handle, view) = preparar(cx);
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.transform = Transform { zoom: 1., offset: point(px(0.), px(0.)) };
            for i in 0..2 {
                let c = v.map.as_ref().unwrap().layout.cards[i];
                let position = v.bounds.get().origin + point(px(c.x as f32 + 2.), px(c.y as f32 + 2.));
                v.drag = Some(position);
                let mut modifiers = Modifiers::default();
                if cx.platform_info().is_mac() {
                    modifiers.platform = true;
                } else {
                    modifiers.control = true;
                }
                v.up(&MouseUpEvent { position, modifiers, ..Default::default() }, window, cx);
            }
            assert_eq!(v.selected, BTreeSet::from([0, 1]));
        });
    })
    .unwrap();
}

fn coluna(nome: &str, ty: &str, chave: bool) -> er::ErColumn {
    er::ErColumn { name: nome.into(), ty: ty.into(), primary: chave, indexed: chave }
}

/// Abre o mapa de `tables` e `relations` numa janela, com a conexão `info` no banco `db`.
fn abrir(
    cx: &mut TestAppContext,
    info: ConnInfo,
    db: &str,
    ambiente: Environment,
    tables: Vec<ErTable>,
    relations: Vec<Relation>,
) -> (gpui_kit::AnyWindowHandle, Entity<ErView>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            let connection = cx.new(|cx| Connection::new(info, None, cx));
            connection.update(cx, |c, _| c.environment = ambiente);
            cx.new(|cx| {
                let mut v = ErView::new(connection, db.into(), window, cx);
                let map = Arc::new(Map::new(tables, relations));
                v.whole = Some(map.clone());
                v.map = Some(map);
                v
            })
        })
        .unwrap()
    })
}

/// Mapa com uma ligação declarada (0) e uma deduzida (1), numa conexão do `ambiente`.
fn com_ligacoes(cx: &mut TestAppContext, ambiente: Environment) -> (gpui_kit::AnyWindowHandle, Entity<ErView>) {
    let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap();
    let tables = vec![
        ErTable {
            name: "clientes".into(),
            columns: vec![coluna("id", "int", true), coluna("nome", "varchar(80)", false)],
        },
        ErTable {
            name: "pedidos".into(),
            columns: vec![
                coluna("id", "int", true),
                coluna("cliente_id", "int", false),
                coluna("vendedor_id", "int", false),
            ],
        },
    ];
    let para_clientes = |de: &str| Relation {
        from: "pedidos".into(),
        from_columns: vec![de.into()],
        to: "clientes".into(),
        to_columns: vec!["id".into()],
        origin: Origin::Inferred(Confidence::High),
    };
    let declarada = Relation { origin: Origin::Declared, ..para_clientes("vendedor_id") };
    abrir(cx, info, "sintetico", ambiente, tables, vec![declarada, para_clientes("cliente_id")])
}

/// Espera o foco terminar: o mapa recortado fica pronto, sem a leitura em andamento.
fn esperar_foco(cx: &mut TestAppContext, view: &Entity<ErView>) {
    for _ in 0..500 {
        cx.run_until_parked();
        if cx.read(|cx| !view.read(cx).loading && view.read(cx).focused) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("o foco não terminou a tempo");
}

/// Espera a conferência terminar (a consulta roda em thread real, que `run_until_parked` não espera).
fn esperar_conferencia(cx: &mut TestAppContext, view: &Entity<ErView>) {
    for _ in 0..500 {
        cx.run_until_parked();
        if cx.read(|cx| view.read(cx).check.as_ref().is_some_and(|c| c.lines.is_some())) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("a conferência não terminou a tempo");
}

#[gpui_kit::test]
fn conferir_so_aparece_na_ligacao_deduzida_e_abrir_nao_roda(cx: &mut TestAppContext) {
    let (handle, view) = com_ligacoes(cx, Environment::Unspecified);
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        view.update(cx, |v, _| v.relation = Some(0));
        window.render_frame(cx);
        assert!(window.try_find("er-check").is_none(), "a FK declarada não tem conferência");
        view.update(cx, |v, _| v.relation = Some(1));
        window.render_frame(cx);
        assert!(window.try_find("er-check").is_some(), "a deduzida tem o botão");
    })
    .unwrap();
    cx.read(|cx| assert!(view.read(cx).check.is_none(), "selecionar a ligação não roda a consulta"));
}

#[gpui_kit::test]
fn conferir_mostra_resultado_so_na_ligacao_e_alterna_o_sql(cx: &mut TestAppContext) {
    let (handle, view) = com_ligacoes(cx, Environment::Unspecified);
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        view.update(cx, |v, _| v.relation = Some(1));
        window.render_frame(cx);
        window.click("er-check", cx);
    })
    .unwrap();
    // a porta 1 recusa na hora: a falha vira a linha do resultado, sem travar a janela
    esperar_conferencia(cx, &view);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("er-conferencia").is_some());
        let linhas = view.read(cx).check.as_ref().unwrap().lines.clone().unwrap();
        assert!(linhas[0].starts_with("Não conferiu"), "{linhas:?}");
        window.click("er-check-sql", cx);
    })
    .unwrap();
    cx.read(|cx| {
        let check = view.read(cx).check.as_ref().unwrap();
        assert!(check.show_sql);
        assert!(check.sql.contains("LIMIT 1000"), "{}", check.sql);
    });
    // outra ligação não mostra o resultado desta
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| v.relation = Some(0));
        window.render_frame(cx);
        assert!(window.try_find("er-conferencia").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn ligacao_de_confianca_baixa_inicia_a_conferencia(cx: &mut TestAppContext) {
    // varchar contra int dá só confiança baixa: o botão aparece e a conferência começa, e quem
    // recusa, se for o caso, é o servidor (aqui a porta 1 recusa a conexão)
    let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap();
    let tables = vec![
        ErTable { name: "clientes".into(), columns: vec![coluna("id", "int", true)] },
        ErTable {
            name: "pedidos".into(),
            columns: vec![coluna("id", "int", true), coluna("cliente_id", "varchar(10)", false)],
        },
    ];
    let baixa = Relation {
        from: "pedidos".into(),
        from_columns: vec!["cliente_id".into()],
        to: "clientes".into(),
        to_columns: vec!["id".into()],
        origin: Origin::Inferred(Confidence::Low),
    };
    let (handle, view) = abrir(cx, info, "sintetico", Environment::Unspecified, tables, vec![baixa]);
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        view.update(cx, |v, _| v.relation = Some(0));
        window.render_frame(cx);
        assert!(window.try_find("er-check").is_some(), "a confiança baixa tem o botão");
        window.click("er-check", cx);
    })
    .unwrap();
    cx.read(|cx| {
        assert!(view.read(cx).check.is_some(), "a conferência começou");
        assert!(view.read(cx).message.is_empty(), "{}", view.read(cx).message);
    });
    esperar_conferencia(cx, &view);
    let linhas = cx.read(|cx| view.read(cx).check.as_ref().unwrap().lines.clone().unwrap());
    assert!(linhas[0].starts_with("Não conferiu"), "{linhas:?}");
    assert!(!linhas[0].contains("tipos"), "{linhas:?}");
}

#[gpui_kit::test]
fn producao_confirma_antes_de_conferir(cx: &mut TestAppContext) {
    let (handle, view) = com_ligacoes(cx, Environment::Production);
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        view.update(cx, |v, _| v.relation = Some(1));
        window.render_frame(cx);
        window.click("er-check", cx);
        assert!(window.has_active_dialog(cx), "o diálogo de Produção abre no clique");
    })
    .unwrap();
    cx.read(|cx| assert!(view.read(cx).check.is_none(), "nada roda antes da confirmação"));
    cx.update_window(handle, |_, window, cx| window.click("er-check-cancel", cx)).unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(!window.has_active_dialog(cx));
    })
    .unwrap();
    cx.read(|cx| assert!(view.read(cx).check.is_none(), "cancelar não roda"));
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        window.render_frame(cx);
        window.click("er-check", cx);
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("er-check-run", cx);
    })
    .unwrap();
    esperar_conferencia(cx, &view);
    cx.read(|cx| {
        let linhas = view.read(cx).check.as_ref().unwrap().lines.clone().unwrap();
        assert!(linhas[0].starts_with("Não conferiu"), "{linhas:?}");
    });
}

#[gpui_kit::test]
fn resultado_do_servidor_fica_na_ligacao_mesmo_com_foco_e_volta(cx: &mut TestAppContext) {
    // precisa do servidor de teste: sem a DSN, não há dados para conferir
    let Ok(url) = std::env::var("MYGUI_TEST_DSN") else { return };
    let info = ConnInfo::from_url(&url).unwrap();
    let Some(banco) = info.db.clone().filter(|b| !b.is_empty()) else { return };
    let mut s = mygui_db::Session::connect(&info).unwrap();
    s.query("DROP TABLE IF EXISTS _mygui_ui_conf_pedido, _mygui_ui_conf_cliente", 0).unwrap();
    s.query("CREATE TABLE _mygui_ui_conf_cliente (id INT PRIMARY KEY)", 0).unwrap();
    s.query("INSERT INTO _mygui_ui_conf_cliente VALUES (1), (2), (3), (4), (5), (6), (7), (8)", 0).unwrap();
    s.query("CREATE TABLE _mygui_ui_conf_pedido (id INT PRIMARY KEY, cliente_id INT NULL)", 0).unwrap();
    // 8 valores que existem, 2 órfãos e 1 nulo: 10 valores na amostra, 8 no destino
    s.query(
        "INSERT INTO _mygui_ui_conf_pedido VALUES (1,1),(2,2),(3,3),(4,4),(5,5),(6,6),(7,7),(8,8),(9,99),(10,100),(11,NULL)",
        0,
    )
    .unwrap();
    let tables = vec![
        ErTable { name: "_mygui_ui_conf_cliente".into(), columns: vec![coluna("id", "int", true)] },
        ErTable {
            name: "_mygui_ui_conf_pedido".into(),
            columns: vec![coluna("id", "int", true), coluna("cliente_id", "int", false)],
        },
    ];
    let ligacao = Relation {
        from: "_mygui_ui_conf_pedido".into(),
        from_columns: vec!["cliente_id".into()],
        to: "_mygui_ui_conf_cliente".into(),
        to_columns: vec!["id".into()],
        origin: Origin::Inferred(Confidence::High),
    };
    let (handle, view) = abrir(cx, info, &banco, Environment::Unspecified, tables, vec![ligacao]);
    cx.update_window(handle, |_, window, cx| {
        window.activate_window();
        view.update(cx, |v, _| v.relation = Some(0));
        window.render_frame(cx);
        window.click("er-check", cx);
    })
    .unwrap();
    esperar_conferencia(cx, &view);
    let linhas = cx.read(|cx| view.read(cx).check.as_ref().unwrap().lines.clone().unwrap());
    assert_eq!(linhas[0], "80% dos 10 valores conferidos existem em `_mygui_ui_conf_cliente.id`");
    assert_eq!(linhas[1], "2 não existem");

    // foco no pedido e volta ao mapa inteiro: o resultado segue na mesma ligação
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.selected = BTreeSet::from([1]);
            v.focus_on(1, cx);
        })
    });
    esperar_foco(cx, &view);
    cx.update(|cx| view.update(cx, |v, cx| v.back(cx)));
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| v.relation = Some(0));
        window.render_frame(cx);
        assert!(window.try_find("er-conferencia").is_some(), "o resultado segue na ligação");
    })
    .unwrap();
    assert_eq!(cx.read(|cx| view.read(cx).check.as_ref().unwrap().lines.clone().unwrap()), linhas);
    s.query("DROP TABLE IF EXISTS _mygui_ui_conf_pedido, _mygui_ui_conf_cliente", 0).unwrap();
}

#[gpui_kit::test]
fn foco_so_muda_apos_sucesso_e_limpa_recado(cx: &mut TestAppContext) {
    let (handle, view) = preparar(cx);
    let whole = cx.read(|cx| view.read(cx).whole.clone().unwrap());
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| {
            v.selected.insert(0);
            v.message = "recado antigo".into();
            v.focus_on(0, cx);
            assert!(v.message.is_empty());
            assert!(!v.focused);
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let v = view.read(cx);
        assert!(!v.focused);
        assert!(Arc::ptr_eq(v.map.as_ref().unwrap(), &whole));
        assert!(!v.message.is_empty());
    });
    cx.update_window(handle, |_, _, cx| view.update(cx, |v, cx| v.focus_on(1, cx))).unwrap();
    cx.run_until_parked();
    cx.read(|cx| assert!(view.read(cx).focused));
}
