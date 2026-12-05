//! my-gui v2 (prova de conceito, #43). A conexão vem de `MYGUI_DSN`, nunca da linha de
//! comando: o `ps` mostraria a senha (#21).
mod measure;
mod script;

use std::time::Instant;

use gpui_kit::component::TitleBar;
use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowDecorations, WindowOptions, px, size};
use mygui_db::{ConnInfo, saved};
use mygui_ui::connection::Connection;
use mygui_ui::window::MainWindow;

fn main() {
    let started = Instant::now();
    // Lê e limpa MYGUI_DSN imediatamente, enquanto o processo ainda tem uma única thread,
    // para que processos filhos (portais XDG / diálogos nativos de arquivo) não herdem a senha.
    #[allow(unsafe_code)]
    let env_dsn = unsafe { mygui::dsn::take_env() };
    let use_stdin = std::env::args().skip(1).any(|a| a == "--dsn-stdin");
    let explicit_dsn = if use_stdin {
        match mygui::dsn::read_from(std::io::stdin().lock()) {
            Ok(line) if !line.is_empty() => Some(("stdin", line)),
            Ok(_) => {
                eprintln!("--dsn-stdin: nenhuma URL recebida na entrada padrão");
                std::process::exit(2);
            }
            Err(e) => {
                eprintln!("--dsn-stdin: erro ao ler entrada padrão: {e}");
                std::process::exit(2);
            }
        }
    } else {
        env_dsn.map(|dsn| ("MYGUI_DSN", dsn))
    };

    // Atualizar a v2 reabre o app com os mesmos argumentos e, se a conexão veio de MYGUI_DSN ou da
    // entrada padrão, com a mesma URL (entregue pela entrada padrão do processo novo).
    let relaunch = mygui_update::Relaunch {
        args: std::env::args_os().skip(1).collect(),
        dsn: explicit_dsn.as_ref().map(|(_, dsn)| dsn.clone()),
    };

    // DSN explícita (--dsn-stdin / MYGUI_DSN) manda; sem ela, a primeira conexão salva do ~/.myclirc;
    // sem nenhuma, o MySQL local.
    let saved = saved::myclirc_path().map(|p| saved::load(&p)).unwrap_or_default();
    let (info, alias) = match explicit_dsn {
        Some((source, dsn)) => match ConnInfo::from_url(&dsn) {
            Ok(info) => (info, None),
            Err(e) => {
                eprintln!("{source}: {e}");
                std::process::exit(2);
            }
        },
        None => match saved.first() {
            Some(s) => (s.info.clone(), Some(s.alias.clone())),
            None => (ConnInfo::from_url("mysql://root@127.0.0.1:3306/").expect("URL fixa"), None),
        },
    };
    // as abas da última vez (lidas antes da janela; ausente ou ilegível dá uma aba vazia)
    let session = mygui_ui::state::load();
    let probe = measure::Probe::from_env(started);
    let script = script::from_env();
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        mygui_ui::init(cx);
        let connection = cx.new(|cx| Connection::new(info, alias, saved, cx));
        let options = WindowOptions {
            app_id: Some("my-gui".into()),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(800.)), cx))),
            window_min_size: Some(size(px(640.), px(400.))),
            // o cabeçalho da v1 é a barra de título (com os botões do sistema) em todo lugar
            window_decorations: Some(WindowDecorations::Client),
            ..TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let main = cx.new(|cx| MainWindow::new(connection, relaunch, session, window, cx));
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
