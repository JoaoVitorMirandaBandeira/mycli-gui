//! my-gui v2 (prova de conceito, #43). A conexão vem de `MYGUI_DSN`, nunca da linha de
//! comando: o `ps` mostraria a senha (#21).
mod measure;
mod script;

use std::time::Instant;

use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};
use mygui_db::ConnInfo;
use mygui_ui::connection::Connection;
use mygui_ui::window::MainWindow;

fn main() {
    let started = Instant::now();
    let dsn = std::env::var("MYGUI_DSN").unwrap_or_else(|_| "mysql://root@127.0.0.1:3306/".into());
    let info = match ConnInfo::from_url(&dsn) {
        Ok(info) => info,
        Err(e) => {
            eprintln!("MYGUI_DSN: {e}");
            std::process::exit(2);
        }
    };
    let probe = measure::Probe::from_env(started);
    let script = script::from_env();
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        mygui_ui::init(cx);
        let connection = cx.new(|cx| Connection::new(info, cx));
        let options = WindowOptions {
            app_id: Some("my-gui".into()),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(800.)), cx))),
            ..WindowOptions::default()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let main = cx.new(|cx| MainWindow::new(connection, window, cx));
            probe.attach(&main, window, cx);
            if let Some(steps) = script {
                script::run(steps, main.clone(), window, cx);
            }
            main
        });
        if let Err(e) = opened {
            eprintln!("não foi possível abrir a janela: {e}");
            cx.quit();
        }
    });
}
