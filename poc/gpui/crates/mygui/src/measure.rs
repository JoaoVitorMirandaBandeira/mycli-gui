//! Medições da #43, ligadas por `MYGUI_MEASURE` (o app imprime uma linha JSON e sai):
//! - `startup`: do início do processo ao primeiro quadro desenhado;
//! - `idle`: memória (RSS/PSS) com 3 abas e a conexão pronta, depois de 5 s parado;
//! - `grid`: rolagem contínua de uma grade de 100 mil × 50, intervalo entre quadros;
//! - `editor`: carga de 300 mil caracteres e latência de digitação (tecla → quadro na tela).
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{App, Entity, Window};
use mygui_ui::connection::Status;
use mygui_ui::window::MainWindow;

#[derive(Clone, Copy)]
pub enum Probe {
    Off,
    Startup(Instant),
    Idle,
    Grid,
    DatabaseGrid { paged: bool, rows: usize },
    Editor,
}

impl Probe {
    pub fn from_env(started: Instant) -> Self {
        match std::env::var("MYGUI_MEASURE").as_deref() {
            Ok("startup") => Probe::Startup(started),
            Ok("idle") => Probe::Idle,
            Ok("grid") => Probe::Grid,
            Ok("grid-db") => Probe::DatabaseGrid { paged: true, rows: 100_000 },
            Ok("grid-db-small") => Probe::DatabaseGrid { paged: true, rows: 200 },
            Ok("grid-db-small-baseline") => Probe::DatabaseGrid { paged: false, rows: 200 },
            Ok("editor") => Probe::Editor,
            Ok(other) => {
                eprintln!(
                    "MYGUI_MEASURE desconhecido: {other} (startup, idle, grid, grid-db, grid-db-small, grid-db-small-baseline, editor)"
                );
                Probe::Off
            }
            Err(_) => Probe::Off,
        }
    }

    pub fn attach(self, main: &Entity<MainWindow>, window: &mut Window, _: &mut App) {
        let main = main.clone();
        match self {
            Probe::Off => {}
            // O callback do quadro seguinte roda quando o primeiro já foi desenhado.
            Probe::Startup(started) => window.on_next_frame(move |window, _| {
                window.on_next_frame(move |_, _| {
                    let ms = started.elapsed().as_secs_f64() * 1000.0;
                    report(&format!(
                        r#"{{"medida":"startup","main_ms":{ms:.1},"exec_ms":{}}}"#,
                        since_exec_ms().map_or("null".into(), |v| format!("{v:.0}"))
                    ));
                })
            }),
            Probe::Idle => window.on_next_frame(move |window, cx| idle(main, window, cx)),
            Probe::Grid => window.on_next_frame(move |window, cx| grid(main, window, cx)),
            Probe::DatabaseGrid { paged, rows } => {
                window.on_next_frame(move |window, cx| database_grid(main, window, cx, paged, rows));
            }
            Probe::Editor => window.on_next_frame(move |window, cx| editor(main, window, cx)),
        }
    }
}

fn report(line: &str) -> ! {
    println!("{line}");
    std::process::exit(0);
}

fn parse_start_ticks(stat: &str) -> Option<f64> {
    let after = stat.rsplit_once(')')?.1.strip_prefix(' ')?;
    after.split(' ').nth(19)?.parse().ok()
}

/// Milissegundos desde o `exec` do processo (inclui carregar as bibliotecas), pelo `/proc`.
fn since_exec_ms() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let start_ticks = parse_start_ticks(&stat)?;
    let uptime: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split(' ').next()?.parse().ok()?;
    Some((uptime - start_ticks / 100.0) * 1000.0)
}

/// (RSS, PSS) em MiB, pelo `/proc/self/smaps_rollup`.
fn memory_mib() -> (f64, f64) {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let field = |name: &str| {
        text.lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<f64>().ok())
            .map_or(0.0, |kb| kb / 1024.0)
    };
    (field("Rss:"), field("Pss:"))
}

fn percentiles(mut v: Vec<f64>) -> String {
    if v.is_empty() {
        return r#""n":0,"p50_ms":0.0,"p95_ms":0.0,"max_ms":0.0,"acima_33ms":0"#.into();
    }
    v.sort_by(f64::total_cmp);
    let last = v.len() - 1;
    let at = |q: f64| v[((last as f64 * q).round() as usize).min(last)];
    format!(
        r#""n":{},"p50_ms":{:.1},"p95_ms":{:.1},"max_ms":{:.1},"acima_33ms":{}"#,
        v.len(),
        at(0.5),
        at(0.95),
        v[last],
        v.iter().filter(|&&x| x > 33.4).count()
    )
}

fn idle(main: Entity<MainWindow>, window: &mut Window, cx: &mut App) {
    main.update(cx, |m, cx| {
        m.new_tab("SELECT 1;", window, cx);
        m.new_tab("SELECT 2;", window, cx);
    });
    let connection = main.read(cx).active_connection(cx);
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let ready = connection.read_with(cx, |c, _| !matches!(c.status, Status::Connecting));
            if ready {
                break;
            }
        }
        cx.background_executor().timer(Duration::from_secs(5)).await;
        let (rss, pss) = memory_mib();
        let tables = connection.read_with(cx, |c, _| c.schema.tables.len());
        report(&format!(r#"{{"medida":"idle","abas":3,"tabelas":{tables},"rss_mib":{rss:.1},"pss_mib":{pss:.1}}}"#));
    })
    .detach();
}

/// Rola 40 linhas por quadro, por 600 quadros, e mede o intervalo entre quadros.
fn grid(main: Entity<MainWindow>, window: &mut Window, cx: &mut App) {
    let tab = main.read(cx).active_tab().clone();
    let table = tab.update(cx, |t, cx| t.show_synthetic(100_000, 50, window, cx));
    let hz = window.refresh_interval(cx).map(|d| 1.0 / d.as_secs_f64());
    let times = Rc::new(RefCell::new(Vec::<f64>::with_capacity(600)));
    fn step(
        table: Entity<gpui_kit::component::table::TableState<mygui_ui::grid::ResultGrid>>,
        times: Rc<RefCell<Vec<f64>>>,
        last: Instant,
        k: usize,
        hz: Option<f64>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let now = Instant::now();
        if k > 5 {
            times.borrow_mut().push((now - last).as_secs_f64() * 1000.0); // os primeiros aquecem
        }
        if k == 605 {
            let (rss, pss) = memory_mib();
            let hz = hz.map_or("null".into(), |h| format!("{h:.0}"));
            let p = percentiles(times.take());
            report(&format!(
                r#"{{"medida":"grid","linhas":100000,"colunas":50,"monitor_hz":{hz},{p},"rss_mib":{rss:.1},"pss_mib":{pss:.1}}}"#
            ));
        }
        table.update(cx, |t, cx| t.scroll_to_row((k * 40) % 100_000, cx));
        window.on_next_frame(move |window, cx| step(table, times, now, k + 1, hz, window, cx));
    }
    step(table, times, Instant::now(), 0, hz, window, cx);
}

/// Exercita o fluxo normal da grade com um banco local e o fixture documentado.
fn database_grid(main: Entity<MainWindow>, window: &mut Window, cx: &mut App, paged: bool, rows: usize) {
    let started = Instant::now();
    let tab = main.read(cx).active_tab().clone();
    let columns = (1..50).map(|n| format!("CONCAT('coluna {n} ', id) AS c{n}")).collect::<Vec<_>>().join(", ");
    let sql = format!("SELECT id, {columns} FROM mygui_grid_bench ORDER BY id LIMIT {rows}");
    tab.update(cx, |t, cx| {
        t.limit = if paged { mygui_ui::connection::PAGED } else { 1000 };
        t.set_sql_and_run(&sql, window, cx);
    });
    let sample = DatabaseSample {
        tab,
        started,
        paged,
        rows,
        first_ms: None,
        loaded_ms: None,
        last_loaded: 0,
        frames: vec![],
        previous: started,
    };
    window.on_next_frame(move |window, cx| sample.step(window, cx));
}

struct DatabaseSample {
    tab: Entity<mygui_ui::tab::Tab>,
    started: Instant,
    paged: bool,
    rows: usize,
    first_ms: Option<f64>,
    loaded_ms: Option<f64>,
    last_loaded: usize,
    frames: Vec<f64>,
    previous: Instant,
}

impl DatabaseSample {
    fn step(mut self, window: &mut Window, cx: &mut App) {
        let now = Instant::now();
        let elapsed = (now - self.started).as_secs_f64() * 1000.0;
        if elapsed > 90_000.0 {
            eprintln!("grade SQL chegou a {} de {} linhas", self.last_loaded, self.rows);
            std::process::exit(1);
        }
        if let Some(table) = self.tab.read(cx).grid().cloned() {
            self.first_ms.get_or_insert(elapsed);
            let loaded = table.read(cx).delegate().total_rows();
            if loaded >= self.rows {
                if self.loaded_ms.replace(elapsed).is_some() {
                    self.frames.push((now - self.previous).as_secs_f64() * 1000.0);
                }
                if self.frames.len() == 240 || self.rows <= 200 {
                    let first = self.first_ms.unwrap_or_default();
                    let (rss, pss) = memory_mib();
                    let paged = self.paged;
                    let frame_stats = percentiles(self.frames);
                    let rows = self.rows;
                    report(&format!(
                        r#"{{"medida":"grid-db","paginado":{paged},"linhas":{rows},"colunas":50,"primeiro_quadro_ms":{first:.1},"rss_mib":{rss:.1},"pss_mib":{pss:.1},"quadros":{{{frame_stats}}}}}"#
                    ));
                }
                let pos = (self.frames.len() * 403) % loaded;
                table.update(cx, |t, cx| t.scroll_to_row(pos, cx));
            } else {
                if self.last_loaded == 0 {
                    table.update(cx, |t, cx| t.delegate_mut().fetch(true, cx));
                }
                self.last_loaded = loaded;
            }
        }
        self.previous = now;
        window.on_next_frame(move |window, cx| self.step(window, cx));
    }
}

/// Carrega 300 mil caracteres de SQL e digita 60 teclas, uma por quadro.
fn editor(main: Entity<MainWindow>, window: &mut Window, cx: &mut App) {
    let unit = "SELECT c.id, c.nome, SUM(p.total) AS total\n  FROM clientes c\n  JOIN pedidos p ON p.cliente_id = c.id\n WHERE p.criado_em >= '2026-01-01'\n GROUP BY c.id, c.nome;\n";
    let text: String = unit.repeat(300_000 / unit.len() + 1).chars().take(300_000).collect();
    let tab = main.read(cx).active_tab().clone();
    let editor = tab.read(cx).editor.clone();
    let start = Instant::now();
    editor.update(cx, |e, cx| e.set_value(text, window, cx));
    let set_ms = start.elapsed().as_secs_f64() * 1000.0;
    // dois quadros: o callback do segundo roda depois que o primeiro foi desenhado
    window.on_next_frame(move |window, _| {
        window.on_next_frame(move |window, cx| {
            let load_ms = start.elapsed().as_secs_f64() * 1000.0;
            let lat = Rc::new(RefCell::new(Vec::<f64>::new()));
            type_key(editor, lat, 0, set_ms, load_ms, window, cx);
        })
    });
}

fn type_key(
    editor: Entity<gpui_kit::component::input::EditorState>,
    lat: Rc<RefCell<Vec<f64>>>,
    k: usize,
    set_ms: f64,
    load_ms: f64,
    window: &mut Window,
    cx: &mut App,
) {
    if k == 60 {
        let (rss, pss) = memory_mib();
        let len = editor.read(cx).value().len();
        let p = percentiles(lat.take());
        report(&format!(
            r#"{{"medida":"editor","caracteres":{len},"set_value_ms":{set_ms:.1},"carga_ate_quadro_ms":{load_ms:.1},"digitacao":{{{p}}},"rss_mib":{rss:.1},"pss_mib":{pss:.1}}}"#
        ));
    }
    let t = Instant::now();
    editor.update(cx, |e, cx| e.insert(if k % 10 == 9 { "\n" } else { "x" }, window, cx));
    window.on_next_frame(move |window, _| {
        window.on_next_frame(move |window, cx| {
            lat.borrow_mut().push(t.elapsed().as_secs_f64() * 1000.0);
            type_key(editor, lat, k + 1, set_ms, load_ms, window, cx);
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_handles_empty_input() {
        assert_eq!(percentiles(vec![]), r#""n":0,"p50_ms":0.0,"p95_ms":0.0,"max_ms":0.0,"acima_33ms":0"#);
        assert_eq!(percentiles(vec![10.0, 40.0]), r#""n":2,"p50_ms":40.0,"p95_ms":40.0,"max_ms":40.0,"acima_33ms":1"#);
    }

    #[test]
    fn parse_start_ticks_handles_truncated_or_multibyte_stat() {
        assert_eq!(parse_start_ticks("123 (comm)"), None);
        assert_eq!(parse_start_ticks("123 (comm) "), None);
        assert_eq!(parse_start_ticks("123 (comm)é"), None);
        let valid = format!("123 (my-gui) S {}", (1..=20).map(|i| i.to_string()).collect::<Vec<_>>().join(" "));
        assert_eq!(parse_start_ticks(&valid), Some(19.0));
    }
}
