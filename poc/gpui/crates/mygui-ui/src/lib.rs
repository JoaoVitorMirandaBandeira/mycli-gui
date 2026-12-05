//! Interface nativa do my-gui (GPUI + gpui-component), no visual da v1.
pub mod connection;
pub mod editor;
pub mod grid;
pub mod plan_view;
pub mod state;
pub mod tab;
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
    window::bind_keys(cx);
}
