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
}
