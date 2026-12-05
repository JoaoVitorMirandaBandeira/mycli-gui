//! my-gui v2. A conexão vem de um alias salvo (argumento), de `MYGUI_DSN` ou da entrada padrão
//! (`--dsn-stdin`), nunca de uma URL na linha de comando: o `ps` mostraria a senha (#21).
#[cfg(not(feature = "harness"))]
mod harness_off;
#[cfg(feature = "harness")]
mod measure;
#[cfg(feature = "harness")]
mod script;
#[cfg(not(feature = "harness"))]
use harness_off::{measure, script};

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::component::TitleBar;
use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowDecorations, WindowOptions, px, size};
use mygui::cli::{self, Parsed};
use mygui_db::{ConnInfo, saved};
use mygui_ui::window::{Home, MainWindow};

fn usage_error(message: impl std::fmt::Display) -> ! {
    eprintln!("my-gui: {message}\nUse --help para ver as opções.");
    std::process::exit(cli::EXIT_USAGE);
}

fn main() {
    let started = Instant::now();
    // Argumentos antes de tudo: --help/--version não precisam de display, banco nem ambiente.
    let mut raw = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(a) => raw.push(a),
            Err(_) => usage_error("argumento com bytes que não são UTF-8"),
        }
    }
    let args = match cli::parse(&raw) {
        Ok(Parsed::Run(args)) => args,
        Ok(Parsed::Help) => {
            print!("{}", cli::HELP);
            return;
        }
        Ok(Parsed::Version) => {
            println!("{}", cli::version_line());
            return;
        }
        Err(e) => usage_error(e),
    };
    // Lê e limpa MYGUI_DSN imediatamente, enquanto o processo ainda tem uma única thread,
    // para que processos filhos (portais XDG / diálogos nativos de arquivo) não herdem a senha.
    #[allow(unsafe_code)]
    let env_dsn = unsafe { mygui::dsn::take_env() };
    // Um alias pedido de propósito vale mais que um MYGUI_DSN esquecido no ambiente.
    let env_dsn = if args.alias.is_some() { None } else { env_dsn };
    let explicit_dsn = if args.dsn_stdin {
        match mygui::dsn::read_from(std::io::stdin().lock()) {
            Ok(line) if !line.is_empty() => Some(("stdin", line)),
            Ok(_) => {
                eprintln!("--dsn-stdin: nenhuma URL recebida na entrada padrão");
                std::process::exit(cli::EXIT_USAGE);
            }
            Err(e) => {
                eprintln!("--dsn-stdin: erro ao ler entrada padrão: {e}");
                std::process::exit(cli::EXIT_USAGE);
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
                std::process::exit(cli::EXIT_USAGE);
            }
        },
        None => match &args.alias {
            Some(name) => match saved.iter().find(|s| &s.alias == name) {
                Some(s) => (s.info.clone(), Some(s.alias.clone())),
                None => {
                    let names: Vec<&str> = saved.iter().map(|s| s.alias.as_str()).collect();
                    let known = if names.is_empty() { "nenhuma".to_string() } else { names.join(", ") };
                    let shown = cli::shown(name);
                    usage_error(format!("conexão '{shown}' não encontrada em ~/.myclirc (salvas: {known})"))
                }
            },
            None => match saved.first() {
                Some(s) => (s.info.clone(), Some(s.alias.clone())),
                None => (ConnInfo::from_url("mysql://root@127.0.0.1:3306/").expect("URL fixa"), None),
            },
        },
    };
    let probe = measure::Probe::from_env(started);
    let script = script::from_env();
    let opened_ok = Rc::new(Cell::new(true));
    let opened_flag = opened_ok.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        mygui_ui::init(cx);
        let options = WindowOptions {
            app_id: Some("my-gui".into()),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(800.)), cx))),
            window_min_size: Some(size(px(640.), px(400.))),
            // o cabeçalho da v1 é a barra de título (com os botões do sistema) em todo lugar
            window_decorations: Some(WindowDecorations::Client),
            ..TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let main = cx.new(|cx| MainWindow::new(Home { alias, info }, saved, relaunch, window, cx));
            probe.attach(&main, window, cx);
            if let Some(steps) = script {
                script::run(steps, main.clone(), window, cx);
            }
            main
        });
        if let Err(e) = opened {
            eprintln!("não foi possível abrir a janela: {e}");
            opened_flag.set(false);
            cx.quit();
        }
    });
    let code = cli::exit_code(opened_ok.get());
    if code != 0 {
        std::process::exit(code);
    }
}
