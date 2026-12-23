//! Comandos globais da paleta. Cada opção chama a mesma ação usada pelos botões e atalhos.
use gpui_kit::{Context, Window};
use mygui_core::export::Format;

use super::{MainWindow, goto::CommandFn};
use crate::tab::Tab;

macro_rules! key {
    ($suffix:literal) => {
        if cfg!(target_os = "macos") { concat!("⌘", $suffix) } else { concat!("Ctrl+", $suffix) }
    };
}

fn tab(
    w: &mut MainWindow,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
    run: impl FnOnce(&mut Tab, &mut Window, &mut Context<Tab>),
) {
    // com o editor de tabela cobrindo a aba ativa, o comando não age sobre a aba escondida
    if w.editor_na_aba_ativa() {
        return;
    }
    w.revelar_aba(window, cx);
    w.active_tab().clone().update(cx, |t, cx| run(t, window, cx));
}

/// O comando de "Perguntar ao resultado" (#40): a paleta só o lista com a IA ligada e um resultado em grade.
pub(super) const PERGUNTAR_RESULTADO: &str = "Perguntar ao resultado com IA…";

pub(super) const COMMANDS: &[(&str, &str, CommandFn)] = &[
    ("Executar consulta", key!("Enter / F5"), |w, win, cx| w.run_active(win, cx)),
    ("Executar script inteiro", key!("Shift+Enter"), |w, win, cx| w.executar_aba(win, cx, Tab::run_script)),
    ("Explicar plano de execução", key!("E"), |w, win, cx| {
        w.executar_aba(win, cx, |t, win, cx| t.run(true, win, cx))
    }),
    ("Cancelar execução", "Esc", |w, win, cx| w.cancel_active(win, cx)),
    ("Formatar SQL", key!("Shift+F"), |w, win, cx| tab(w, win, cx, Tab::format_sql)),
    ("Comentar ou descomentar linha", key!("/"), |w, win, cx| tab(w, win, cx, Tab::toggle_comment)),
    ("Gerar SQL com IA…", key!("I"), |w, win, cx| tab(w, win, cx, Tab::open_gerar)),
    ("Explicar com IA", "", |w, win, cx| tab(w, win, cx, Tab::explicar_ai)),
    (PERGUNTAR_RESULTADO, "", |w, win, cx| tab(w, win, cx, Tab::open_perguntar)),
    ("Abrir consulta SQL…", "", MainWindow::open_query_file),
    ("Consultas salvas", "", MainWindow::abrir_consultas_salvas),
    ("Salvar consulta em arquivo", key!("Shift+S"), MainWindow::salvar_aba),
    ("Nova aba", key!("T / Alt+N"), |w, win, cx| {
        w.new_tab("", win, cx);
    }),
    ("Fechar aba", key!("W / Alt+W"), |w, win, cx| w.close_ativa(win, cx)),
    ("Reabrir aba fechada", key!("Shift+T"), MainWindow::reopen_tab),
    ("Próxima aba", "Ctrl+Tab", |w, win, cx| w.cycle(1, win, cx)),
    ("Aba anterior", "Ctrl+Shift+Tab", |w, win, cx| w.cycle(-1, win, cx)),
    ("Ir para objeto", key!("P"), MainWindow::open_goto),
    ("Buscar no histórico", key!("R"), MainWindow::open_fuzzy_history),
    ("Abrir painel de histórico", "Alt+H", MainWindow::open_history),
    ("Painel do servidor", "", MainWindow::open_server_panel),
    ("Trocar conexão", "", MainWindow::open_connection_palette),
    ("Trocar banco", "", MainWindow::open_database_palette),
    ("Nova conexão", "", |w, win, cx| w.open_connection_form(None, win, cx)),
    ("Editar conexão atual", "", |w, win, cx| {
        let alias = w.active_connection(cx).read(cx).alias.clone();
        if alias.is_some() {
            w.open_connection_form(alias, win, cx);
        }
    }),
    ("Desconectar", "", MainWindow::disconnect),
    ("Importar conexões do DBeaver", "", |w, _, cx| w.import_dbeaver(cx)),
    ("Importar conexões do Beekeeper Studio", "", |w, _, cx| w.import_beekeeper(cx)),
    ("Importar conexões do DataGrip", "", |w, win, cx| w.import_datagrip(win, cx)),
    ("Mover senhas para o cofre", "", |w, _, cx| w.move_passwords_to_vault(cx)),
    ("Atualizar catálogo de tabelas", "", |w, _, cx| w.reload_schema(cx)),
    ("Mostrar ou ocultar barra lateral", "", |w, _, cx| w.toggle_sidebar(cx)),
    ("Mapa do banco", "", MainWindow::open_er_map),
    ("Comparar schemas…", "", MainWindow::open_compare),
    ("Copiar mapa ER do banco", "", MainWindow::copy_er_map),
    ("Criar tabela…", "", |w, win, cx| w.open_table_editor(None, win, cx)),
    ("Importar CSV para tabela", "", |w, win, cx| tab(w, win, cx, Tab::import_csv)),
    ("Gerar backup SQL do banco", "", |w, win, cx| tab(w, win, cx, Tab::dump_database)),
    ("Restaurar backup SQL no banco", "", |w, win, cx| tab(w, win, cx, Tab::restore_database)),
    ("Exportar resultados em CSV", "", |w, win, cx| tab(w, win, cx, Tab::export_csv)),
    ("Comparar resultado com outra aba…", "", |w, win, cx| w.compare_active(win, cx)),
    ("Copiar resultados como JSON", "", |w, win, cx| tab(w, win, cx, |t, win, cx| t.copy_as(Format::Json, win, cx))),
    ("Copiar resultados como Markdown", "", |w, win, cx| {
        tab(w, win, cx, |t, win, cx| t.copy_as(Format::Markdown, win, cx))
    }),
    ("Adicionar linha na grade", "Alt+Insert", |w, win, cx| tab(w, win, cx, Tab::add_row)),
    ("Salvar alterações da grade", key!("S"), |w, win, cx| tab(w, win, cx, Tab::save_edits)),
    ("Descartar alterações da grade", "", |w, win, cx| tab(w, win, cx, |t, _, cx| t.discard_edits(cx))),
    ("Voltar na navegação de chave estrangeira", "Alt+←", |w, win, cx| tab(w, win, cx, Tab::go_back)),
    ("Alternar visualização vertical dos resultados", "", |w, win, cx| {
        tab(w, win, cx, |t, _, cx| t.toggle_vertical(cx))
    }),
    ("Configurações", "", MainWindow::open_settings),
    ("Ver atalhos de teclado", "F1", MainWindow::open_shortcuts),
    ("Verificar atualizações", "", |w, _, cx| w.check_updates(cx)),
    ("Sobre o my-gui", "", MainWindow::open_about),
];

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use mygui_ai::{AiSettings, ProviderChoice};
    use mygui_db::ConnInfo;

    use super::super::{AiRuntime, Home};
    use super::*;
    use crate::tab::teste_casa;
    use std::time::Duration;

    /// "Gerar SQL com IA…" pela paleta: o campo de pedido fica com o foco, e o que se digita não vai
    /// ao editor. O comando roda como na paleta, depois de o diálogo fechar.
    #[gpui_kit::test]
    fn gerar_sql_pela_paleta_deixa_o_foco_no_campo(cx: &mut TestAppContext) {
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                // com senha na URL (sintética): sem ela a janela abre o pedido de senha, que toma o foco
                let info = ConnInfo::from_url("mysql://test:senha-sintetica@127.0.0.1:1/sintetico").unwrap();
                cx.new(|cx| MainWindow::for_test(Home { alias: None, info }, vec![], false, "SELECT 1", window, cx))
            })
            .unwrap()
        });
        cx.update(|cx| {
            cx.set_global(AiRuntime {
                ui: Some(AiSettings {
                    provider: ProviderChoice::Ollama,
                    model: "modelo-teste".into(),
                    ..Default::default()
                }),
                ui_session_override: true,
                ..Default::default()
            })
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                let run = COMMANDS.iter().find(|c| c.0 == "Gerar SQL com IA…").unwrap().2;
                run(w, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(handle, "x");
        cx.run_until_parked();
        // o "x" tem de ter chegado ao campo (senão o teste passaria sem provar nada) e não ao editor
        let (campo, editor) = cx
            .update_window(handle, |_, _, cx| {
                let tab = view.read(cx).active_tab().read(cx);
                (tab.texto_do_campo(cx), tab.editor.read(cx).value().to_string())
            })
            .unwrap();
        assert_eq!(campo.as_deref(), Some("x"), "o foco ficou no campo de pedido");
        assert!(!editor.contains('x'), "o editor não recebeu o que foi digitado no campo");
    }

    /// Depois de uma pergunta sobre o resultado, a sessão gravada (`state.json`, com o histórico) não traz a
    /// pergunta, a linha nem a resposta. Controle: o SQL executado entra no histórico e a busca o acha.
    #[gpui_kit::test]
    fn historico_e_sessao_nao_gravam_pergunta_linha_nem_resposta(cx: &mut TestAppContext) {
        const SQL: &str = "SELECT 'SQL-SENTINELA-6620'";
        let Some(casa) = teste_casa::em_casa_temporaria(
            "window::commands::tests::historico_e_sessao_nao_gravam_pergunta_linha_nem_resposta",
        ) else {
            return;
        };
        // a casa do teste: o alias "local" (porta 1, sem servidor) com a permissão já dada
        std::fs::write(casa.join(".myclirc"), "[alias_dsn]\nlocal = mysql://root:senha-sintetica@127.0.0.1:1/demo\n")
            .unwrap();
        let state = casa.join(".config").join("my-gui").join("state.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        mygui_db::ai_grant::grant(&state, "local", "root@127.0.0.1:1").unwrap();
        let (url, recebido) = teste_casa::servidor_que_grava(teste_casa::RESPOSTA_SSE);

        let info = ConnInfo::from_url("mysql://root:senha-sintetica@127.0.0.1:1/demo").unwrap();
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let saved = vec![mygui_db::SavedConnection { alias: "local".into(), info: info.clone() }];
                let home = Home { alias: Some("local".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });
        // depois de montar a janela: o teste zera o AiRuntime
        teste_casa::liga_ia_em(cx, &url);

        // a consulta roda (e falha na porta 1): entra no histórico, que vai para o state.json
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, _| win.state_path = Some(state.clone()));
            let tab = view.read(cx).tabs.itens()[0].clone();
            tab.update(cx, |t, cx| t.execute(SQL.into(), false, window, cx));
        })
        .unwrap();
        let tab = cx.read(|cx| view.read(cx).tabs.itens()[0].clone());
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.read(|cx| !tab.read(cx).is_running()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        // a grade com a linha sintética, e a pergunta enviada pelo mesmo caminho do Enter
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                let set = mygui_db::ResultSet {
                    columns: vec!["valor".into()],
                    numeric: vec![false],
                    rows: vec![vec![Some(teste_casa::LINHA_SENTINELA.into())].into_boxed_slice()],
                    ..Default::default()
                };
                t.show_result_for_test(set, window, cx);
                t.pergunta_para_teste(teste_casa::PERGUNTA_SENTINELA, window, cx);
            });
        })
        .unwrap();
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.read(|cx| tab.read(cx).resposta_para_teste().is_some_and(|(concluido, _)| concluido)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let (concluido, texto) = cx.read(|cx| tab.read(cx).resposta_para_teste().expect("a pergunta está na tela"));
        assert!(concluido && texto.contains(teste_casa::RESPOSTA_SENTINELA), "a resposta chegou à tela: {texto:?}");
        // controle de que o envio rodou de verdade: o servidor recebeu a pergunta e a linha
        let enviado = recebido.recv_timeout(Duration::from_secs(5)).expect("o servidor recebeu o envio");
        let enviado = String::from_utf8_lossy(&enviado).into_owned();
        assert!(
            enviado.contains(teste_casa::PERGUNTA_SENTINELA) && enviado.contains(teste_casa::LINHA_SENTINELA),
            "o envio leva a pergunta e a linha"
        );

        // a sessão grava agora, com o histórico
        cx.update_window(handle, |_, _, cx| view.update(cx, |win, cx| win.save_now(cx))).unwrap();
        let doc = mygui_db::state_file::load(&state);
        assert!(doc["hist"].to_string().contains("SQL-SENTINELA-6620"), "o SQL executado entra no histórico gravado");
        assert!(
            !teste_casa::achados_em(&casa, &["SQL-SENTINELA-6620"]).is_empty(),
            "controle: a busca acha o SQL no state.json"
        );
        let vazou = teste_casa::achados_em(
            &casa,
            &[teste_casa::PERGUNTA_SENTINELA, teste_casa::LINHA_SENTINELA, teste_casa::RESPOSTA_SENTINELA],
        );
        assert!(vazou.is_empty(), "pergunta, linha ou resposta gravada na casa: {vazou:?}");
    }
}
