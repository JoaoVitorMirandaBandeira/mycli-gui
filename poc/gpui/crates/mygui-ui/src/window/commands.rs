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
