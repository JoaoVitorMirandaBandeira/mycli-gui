//! Interface nativa do my-gui (GPUI + gpui-component), no visual da v1.
/// Tecla com o modificador "secundário" da plataforma: `Cmd` no macOS, `Ctrl` no resto (o gpui
/// desta versão não entende `secondary-` ao montar um atalho).
macro_rules! secondary {
    ($key:literal) => {
        if cfg!(target_os = "macos") { concat!("cmd-", $key) } else { concat!("ctrl-", $key) }
    };
}

pub mod connection;
pub mod editor;
mod er_view;
pub mod grid;
pub mod plan_view;
pub mod result_diff_view;
mod server_view;
pub mod tab;
mod table_editor;
pub mod theme;
pub mod update;
pub mod widgets;
pub mod window;

use gpui_kit::App;

/// Tema e atalhos de teclado. Chamar uma vez, antes de abrir a janela.
pub fn init(cx: &mut App) {
    theme::init(cx);
    tab::bind_keys(cx);
    plan_view::bind_keys(cx);
    result_diff_view::bind_keys(cx);
    er_view::bind_keys(cx);
    window::bind_keys(cx);
    server_view::bind_keys(cx);
}
