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
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use gpui_kit::component::TitleBar;
use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowDecorations, WindowOptions, px, size};
use mygui::cli::{self, Parsed};
use mygui::logfile;
use mygui_db::{ConnInfo, saved};
use mygui_ui::window::{Home, MainWindow};

/// Com os harnesses ligados por variável de ambiente, cada execução é independente (a captura de
/// tela e as medições não podem cair numa janela que já esteja aberta).
#[cfg(feature = "harness")]
fn harness_active() -> bool {
    std::env::var_os("MYGUI_SCRIPT").is_some() || std::env::var_os("MYGUI_MEASURE").is_some()
}
#[cfg(not(feature = "harness"))]
fn harness_active() -> bool {
    false
}

/// Pedido de uma segunda execução, aplicado na janela que já está aberta: traz a janela para a
/// frente e, com alias, abre uma aba nessa conexão. O `open-sql` abre uma aba com o SQL no editor,
/// sem executá-lo, responde ao socket só depois (ok ou o motivo da recusa) e só traz a janela para
/// a frente se ela abrir (#41).
#[cfg(any(unix, windows))]
fn apply_request(
    delivery: mygui::instance::Delivery,
    main: &gpui_kit::Entity<MainWindow>,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
) {
    use mygui::instance::Request;
    match delivery.request().clone() {
        Request::Focus => window.activate_window(),
        Request::Open(alias) => {
            window.activate_window();
            // a janela relê o ~/.myclirc antes de recusar: uma conexão salva depois de abrir também vale (#46)
            if !main.update(cx, |main, cx| main.open_alias_tab(&alias, window, cx)) {
                logfile::warn(&format!("pedido para abrir a conexão '{alias}', que não está salva"));
            }
        }
        Request::OpenSql { alias, database, sql } => {
            // o teto pode ter estourado enquanto o pedido esperava: aí não abre a aba depois
            if !delivery.begin() {
                return;
            }
            let opened = main.update(cx, |main, cx| main.open_sql_tab(&alias, database.as_deref(), &sql, window, cx));
            match opened {
                Ok(()) => {
                    delivery.accept();
                    window.activate_window();
                }
                Err(e) => {
                    logfile::warn(&format!("pedido para abrir SQL em '{alias}' recusado: {e}"));
                    delivery.reject(e);
                }
            }
        }
    }
}

/// Resultado de tentar ser a instância única.
#[cfg(any(unix, windows))]
enum Single {
    /// Outra janela já estava aberta e recebeu o pedido: esta execução pode sair.
    Forwarded,
    /// Esta é a janela principal; os pedidos das próximas execuções chegam pelo canal.
    Primary(async_channel::Receiver<mygui::instance::Delivery>, mygui::instance::Guard),
    /// Sem instância única (erro no socket): abre a janela normalmente.
    Off,
}

#[cfg(any(unix, windows))]
fn single_instance(args: &cli::Args) -> Single {
    use mygui::instance::{self, Claim, Request};
    let Some(path) = instance::default_socket_path() else { return Single::Off };
    let request = args.alias.as_deref().map_or(Request::Focus, Request::open);
    match instance::claim(&path, &request, args.new_instance, instance::REPLY_TIMEOUT) {
        Ok(Claim::Forwarded) => Single::Forwarded,
        Ok(Claim::Primary(primary)) => {
            let (tx, rx) = async_channel::unbounded();
            Single::Primary(rx, primary.serve_deliveries(tx))
        }
        Err(e) => {
            logfile::warn(&format!("instância única desligada: {e}"));
            Single::Off
        }
    }
}

fn usage_error(message: impl std::fmt::Display) -> ! {
    eprintln!("my-gui: {message}\nUse --help para ver as opções.");
    std::process::exit(cli::EXIT_USAGE);
}

/// `--rollback`: volta ao executável guardado como `.bak` pela última atualização (#46). A troca é feita
/// pelo `mygui-update`; o app em execução continua na versão atual até ser fechado e aberto de novo.
fn run_rollback() {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("my-gui: não foi possível achar o executável: {e}");
            std::process::exit(cli::EXIT_FAILURE);
        }
    };
    match mygui_update::rollback(&exe) {
        Ok(anterior) => {
            let bak = format!("{}.bak", exe.display());
            println!(
                "my-gui: voltou de {} para {anterior}. Feche e abra o my-gui para usar a versão anterior.\n\
                 A versão atual ficou em {bak}. Para desfazer, renomeie esse arquivo para {} ou atualize pela janela.",
                env!("CARGO_PKG_VERSION"),
                exe.display()
            );
        }
        Err(e) => {
            eprintln!("my-gui: {e}");
            std::process::exit(cli::EXIT_FAILURE);
        }
    }
}

/// `--mcp`: atende o cliente MCP pela entrada/saída padrão até ela fechar, sem abrir janela (#41). O
/// servidor roda numa thread própria e é ela que sai do processo. A thread principal só espera o primeiro
/// pedido de senha do cofre e, então, roda o GPUI sem janela para ler (`mcp_cofre`).
fn run_mcp() {
    // o servidor relê o ~/.myclirc e o state.json a cada chamada (#41): aqui só os caminhos
    let myclirc = saved::myclirc_path();
    let count = myclirc.as_deref().map_or(0, |p| saved::load(p).len());
    logfile::info(&format!("my-gui {} em modo MCP ({count} conexão(ões) salvas)", env!("CARGO_PKG_VERSION")));
    // `open_in_my` entrega o pedido à janela pelo socket da instância única; o servidor só o usa para
    // entregar, nunca o cria nem assume (#41)
    #[cfg(any(unix, windows))]
    let socket = mygui::instance::default_socket_path();
    #[cfg(not(any(unix, windows)))]
    let socket = None;
    let state = mygui_db::state_file::path();
    // a entrada é lida numa thread própria: quando ela acaba, a espera pelo cofre também acaba (#41)
    let fechada = Arc::new(AtomicBool::new(false));
    let linhas = mygui::mcp::ler_entrada_em_thread(fechada.clone());
    let (pedidos, recebidos) = async_channel::unbounded();
    let servidor = std::thread::spawn(move || {
        // o canal de pedidos fica aberto até o processo sair: se esta thread cair, a principal vê o fim
        let _aberto = pedidos.clone();
        let cofre = mygui::mcp_cofre::Canal::new(pedidos, fechada);
        let mut server =
            mygui::mcp::Server::new(myclirc, state, logfile::info).with_socket(socket).with_vault(Box::new(cofre));
        let code = match mygui::mcp::serve(&mut server, linhas.into_iter(), std::io::stdout().lock()) {
            Ok(()) => {
                logfile::info("modo MCP: entrada fechada, encerrando");
                0
            }
            Err(e) => {
                logfile::warn(&format!("modo MCP encerrado por erro de E/S: {e}"));
                cli::EXIT_FAILURE
            }
        };
        // as sessões e os túneis `ssh` saem antes do processo; `exit` não roda os destrutores do resto
        drop(server);
        mygui_db::tunnel::close_all();
        std::process::exit(code);
    });
    mygui::mcp_cofre::atender_no_gpui(recebidos);
    // o GPUI só volta se o servidor já caiu: a thread tem de ter terminado com pânico
    let code = if servidor.join().is_ok() { 0 } else { cli::EXIT_FAILURE };
    mygui_db::tunnel::close_all();
    std::process::exit(code);
}

fn main() {
    // o `ssh` chama este executável como askpass para a frase da chave (#29): antes de qualquer outra
    // coisa, porque o pedido chega como argumento e não é uma linha de comando
    if let Some(code) = mygui_db::tunnel::askpass_se_chamado() {
        std::process::exit(code);
    }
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
    // `--rollback` só troca o executável: sem log, sem janela, sem instância única e sem rede (#46)
    if args.rollback {
        run_rollback();
        return;
    }
    logfile::init();
    // Lê e limpa MYGUI_DSN imediatamente, enquanto o processo ainda tem uma única thread,
    // para que processos filhos (portais XDG / diálogos nativos de arquivo) não herdem a senha.
    #[allow(unsafe_code)]
    let env_dsn = unsafe { mygui::dsn::take_env() };
    if args.mcp {
        run_mcp();
        return;
    }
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

    // Atualizar a v2 reabre o app com os mesmos argumentos (sem o alias pedido, quando a sessão o substitui: a
    // janela tira esse alias, #293) e, se a conexão veio de MYGUI_DSN ou da entrada padrão, com a mesma URL
    // (entregue pela entrada padrão do processo novo).
    let relaunch = mygui_update::Relaunch {
        // quem reabre depois de atualizar assume o lugar de instância principal em vez de
        // entregar o pedido à janela antiga (que ainda está de pé durante a checagem)
        args: raw.iter().map(Into::into).chain((!args.new_instance).then(|| "--new-instance".into())).collect(),
        dsn: explicit_dsn.as_ref().map(|(_, dsn)| dsn.clone()),
    };

    let has_explicit_dsn = explicit_dsn.is_some();

    // DSN explícita (--dsn-stdin / MYGUI_DSN) manda; sem ela, a primeira conexão salva do ~/.myclirc;
    // sem nenhuma, o MySQL local.
    let saved = saved::myclirc_path().map(|p| saved::load(&p)).unwrap_or_default();
    // `alias_pedido`: o alias veio da linha de comando (`my-gui <conexão>`). A primeira conexão salva,
    // usada sem argumento, não conta: só o pedido muda a aba em que a janela abre (#293).
    let (info, alias, alias_pedido) = match explicit_dsn {
        Some((source, dsn)) => match ConnInfo::from_url(&dsn) {
            Ok(info) => (info, None, false),
            Err(e) => {
                eprintln!("{source}: {e}");
                std::process::exit(cli::EXIT_USAGE);
            }
        },
        None => match &args.alias {
            Some(name) => match saved.iter().find(|s| &s.alias == name) {
                Some(s) => (s.info.clone(), Some(s.alias.clone()), true),
                None => {
                    let names: Vec<&str> = saved.iter().map(|s| s.alias.as_str()).collect();
                    let known = if names.is_empty() { "nenhuma".to_string() } else { names.join(", ") };
                    let shown = cli::shown(name);
                    usage_error(format!("conexão '{shown}' não encontrada em ~/.myclirc (salvas: {known})"))
                }
            },
            None => match saved.first() {
                Some(s) => (s.info.clone(), Some(s.alias.clone()), false),
                None => (ConnInfo::from_url("mysql://root:@127.0.0.1:3306/").expect("URL fixa"), None, false),
            },
        },
    };
    logfile::info(&format!(
        "my-gui {} iniciando (conexão: {})",
        env!("CARGO_PKG_VERSION"),
        alias.as_deref().unwrap_or(if has_explicit_dsn { "URL explícita" } else { "padrão" })
    ));

    // Segunda execução: entrega o pedido à janela aberta e sai. Quem veio com URL explícita
    // (a senha não pode trafegar) ou com harness ligado não participa.
    #[cfg(any(unix, windows))]
    let (requests, _instance_guard) = if has_explicit_dsn || harness_active() {
        (None, None)
    } else {
        match single_instance(&args) {
            Single::Forwarded => {
                logfile::info("já havia uma janela aberta: pedido entregue a ela");
                return;
            }
            Single::Primary(rx, guard) => (Some(rx), Some(guard)),
            Single::Off => (None, None),
        }
    };

    // Pós-migração da v1 (#47): sete dias depois, apaga o perfil do Chrome e a v1 guardada. Só a
    // instância principal, sem URL explícita nem harness, e em segundo plano (é um `stat`).
    #[cfg(unix)]
    if !has_explicit_dsn && !harness_active() {
        std::thread::spawn(|| match mygui_db::migrated::cleanup_at_startup() {
            Ok(removed) if !removed.is_empty() => {
                logfile::info(&format!("limpeza pós-migração: {} pasta(s) da v1 removida(s)", removed.len()));
            }
            Ok(_) => {}
            Err(e) => logfile::warn(&format!("limpeza pós-migração falhou: {e}")),
        });
    }

    let probe = measure::Probe::from_env(started);
    let script = script::from_env();
    let opened_ok = Rc::new(Cell::new(true));
    let opened_flag = opened_ok.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        // no macOS o padrão do GPUI é não encerrar ao fechar a última janela (o app ficaria no
        // Dock sem janela); aqui fechar a janela encerra o processo em todo sistema (#76)
        .with_quit_mode(gpui_kit::QuitMode::LastWindowClosed)
        .run(move |cx| {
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
            // o cabeçalho é mais alto que o `TitleBar` padrão: o semáforo do macOS fica no meio dele
            let (x, y) = mygui_ui::window::MACOS_TRAFFIC_LIGHTS;
            let options = WindowOptions {
                titlebar: options.titlebar.map(|t| gpui_kit::TitlebarOptions {
                    traffic_light_position: Some(gpui_kit::point(px(x), px(y))),
                    ..t
                }),
                ..options
            };
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                let main =
                    cx.new(|cx| MainWindow::new(Home { alias, info }, saved, relaunch, alias_pedido, window, cx));
                probe.attach(&main, window, cx);
                if let Some(steps) = script {
                    script::run(steps, main.clone(), window, cx);
                }
                main
            });
            match opened {
                Ok((handle, main)) => {
                    #[cfg(any(unix, windows))]
                    if let Some(requests) = requests {
                        cx.spawn(async move |cx| {
                            while let Ok(delivery) = requests.recv().await {
                                cx.update(|cx| {
                                    _ = handle.update(cx, |_, window, cx| apply_request(delivery, &main, window, cx));
                                });
                            }
                        })
                        .detach();
                    }
                    #[cfg(not(any(unix, windows)))]
                    let _ = (handle, main);
                }
                Err(e) => {
                    eprintln!("não foi possível abrir a janela: {e}");
                    logfile::error(&format!("não foi possível abrir a janela: {e}"));
                    opened_flag.set(false);
                    cx.quit();
                }
            }
        });
    // nenhum `ssh` de túnel ou CLI de IA sobrevive ao app (#29, #209)
    mygui_ai::close_all();
    mygui_db::tunnel::close_all();
    let code = cli::exit_code(opened_ok.get());
    logfile::info(&format!("encerrando (código {code})"));
    if code != 0 {
        std::process::exit(code);
    }
}
