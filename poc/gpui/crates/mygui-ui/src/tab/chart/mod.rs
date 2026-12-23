mod data;
mod svg;

use std::sync::Arc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Image, ImageFormat, IntoElement, ObjectFit,
    ParentElement, StatefulInteractiveElement as _, Styled, StyledImage as _, Task, Window, div, img, px,
};
use mygui_db::ResultSet;
use serde::{Deserialize, Serialize};

use self::data::{Aggregate, Column, Config, Kind};
use super::{Tab, TabEvent, downloads_dir, output::Output};
use crate::grid::paging::ChartPages;
use crate::theme::Palette;
use crate::widgets::{MenuTrigger, button};

const FILE_PREFIX: &str = "-- my-gui-chart-v1 ";

#[derive(Clone, Serialize, Deserialize)]
struct Settings {
    result: usize,
    config: Config,
}

#[derive(Serialize, Deserialize)]
pub(super) struct SavedChart {
    sql: String,
    settings: Settings,
}

impl SavedChart {
    fn file(&self) -> Result<String, serde_json::Error> {
        Ok(format!("{FILE_PREFIX}{}\n{}\n", serde_json::to_string(&self.settings)?, self.sql.trim_end()))
    }

    pub(super) fn parse(file: &str) -> (&str, Option<Self>) {
        let file = file.strip_prefix('\u{feff}').unwrap_or(file);
        let Some((header, sql)) = file.split_once('\n') else { return (file, None) };
        let Some(json) = header.strip_prefix(FILE_PREFIX) else { return (file, None) };
        let Ok(settings) = serde_json::from_str(json) else { return (file, None) };
        (sql, Some(Self { sql: sql.to_string(), settings }))
    }

    fn matches(&self, sql: &str, result: usize) -> bool {
        self.settings.result == result && normalized_sql(&self.sql) == normalized_sql(sql)
    }
}

fn normalized_sql(sql: &str) -> &str {
    sql.trim().trim_end_matches(';').trim_end()
}

pub(super) struct Chart {
    data: Arc<ResultSet>,
    config: Option<Config>,
    preview: Option<Result<Preview, String>>,
    _task: Task<()>,
}

struct Preview {
    svg: Arc<String>,
    png: Arc<Image>,
    partial: bool,
}

fn render_chart(
    set: &ResultSet,
    pages: Option<ChartPages>,
    config: Option<Config>,
) -> (Config, Result<Preview, String>) {
    let partial = set.truncated || pages.as_ref().is_some_and(|pages| pages.incomplete);
    let automatic = config.is_none();
    let mut config = config.unwrap_or_else(|| {
        if let Some(pages) = &pages {
            let sample = pages.rows().take(data::SAMPLE_ROWS).filter_map(Result::ok).collect::<Vec<_>>();
            Config::suggest(set, &sample)
        } else {
            let sample = &set.rows[..set.rows.len().min(data::SAMPLE_ROWS)];
            Config::suggest(set, sample)
        }
    });
    let points = match pages {
        Some(pages) => data::points(&config, pages.rows()),
        None => data::points(&config, set.rows.iter().map(Ok)),
    };
    let preview = points.and_then(|points| {
        if automatic
            && !partial
            && config.kind == Kind::Bars
            && (2..=6).contains(&points.len())
            && points.iter().all(|p| p.value >= 0.)
            && points.iter().any(|p| p.value > 0.)
        {
            config.kind = Kind::Pie;
        }
        let svg = svg::document(config.kind, &points, &config.x.label(set), &config.y_label(set), partial);
        let png = Image::from_bytes(ImageFormat::Png, svg::png(&svg)?);
        Ok(Preview { svg: Arc::new(svg), png: Arc::new(png), partial })
    });
    (config, preview)
}

impl Tab {
    /// Recebe o SQL de um arquivo aberto e deixa a sua execução sob controle do usuário.
    pub fn read_query_file(&mut self, file: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (sql, saved) = SavedChart::parse(file);
        self.saved_chart = saved;
        self.set_sql(sql, window, cx);
    }

    pub(crate) fn saved_chart_state(&self) -> Option<serde_json::Value> {
        if let Some(config) = self.chart.as_ref().and_then(|chart| chart.config.clone()) {
            let saved = self.current_chart_settings(config);
            serde_json::to_value(saved).ok()
        } else {
            self.saved_chart.as_ref().and_then(|saved| serde_json::to_value(saved).ok())
        }
    }

    pub(crate) fn set_saved_chart_state(&mut self, state: Option<&serde_json::Value>) {
        self.saved_chart = state.and_then(|state| SavedChart::deserialize(state).ok());
    }

    /// Texto do arquivo de uma aba ligada (#34): o SQL dado, com a linha do gráfico na frente se a
    /// aba tem um. É o mesmo formato de "Salvar consulta…", então o arquivo abre nos dois.
    pub(crate) fn texto_do_arquivo(&self, sql: &str) -> Result<String, serde_json::Error> {
        let Some(state) = self.saved_chart_state() else { return Ok(sql.to_string()) };
        let settings = SavedChart::deserialize(&state)?.settings;
        SavedChart { sql: sql.to_string(), settings }.file()
    }

    fn current_chart_settings(&self, config: Config) -> SavedChart {
        SavedChart { sql: self.last_source.clone(), settings: Settings { result: self.chart_result_index(), config } }
    }

    fn chart_result_index(&self) -> usize {
        match &self.output {
            Output::Grid(grid) => grid.statement_result,
            _ => 0,
        }
    }

    pub(super) fn restore_saved_chart(&mut self, cx: &mut Context<Self>) {
        self.chart = None;
        if self.saved_chart.as_ref().is_some_and(|saved| saved.matches(&self.last_source, self.chart_result_index())) {
            self.show_chart(cx);
        }
    }

    pub(super) fn show_chart(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.grid() else { return };
        let grid = table.read(cx).delegate();
        let edit = grid.edit();
        if edit.drafts.is_some() || edit.new_row.is_some() || edit.saving {
            return;
        }
        let Some(set) = grid.chart_result().filter(|set| !set.columns.is_empty()).cloned() else { return };
        let pages = grid.chart_pages();
        let config = self
            .saved_chart
            .as_ref()
            .filter(|saved| saved.matches(&self.last_source, self.chart_result_index()))
            .and_then(|saved| saved.settings.config.clone().resolve(&set));
        self.show_query_map = false;
        self.inspector = None;
        self.record = None;
        self.start_chart(set, pages, config, cx);
    }

    fn start_chart(
        &mut self,
        set: Arc<ResultSet>,
        pages: Option<ChartPages>,
        config: Option<Config>,
        cx: &mut Context<Self>,
    ) {
        let source = set.clone();
        let requested = config.clone();
        let task = cx.background_spawn(async move { render_chart(&source, pages, requested) });
        let task = cx.spawn(async move |this, cx| {
            let (config, preview) = task.await;
            _ = this.update(cx, |tab, cx| {
                if let Some(chart) = &mut tab.chart {
                    chart.config = Some(config);
                    chart.preview = Some(preview);
                    cx.emit(TabEvent::Changed);
                    cx.notify();
                }
            });
        });
        self.chart = Some(Chart { data: set, config, preview: None, _task: task });
        cx.notify();
    }

    fn edit_chart(&mut self, change: Choice, cx: &mut Context<Self>) {
        let Some(chart) = &self.chart else { return };
        let Some(mut config) = chart.config.clone() else { return };
        let set = chart.data.clone();
        match change {
            Choice::Kind(kind) => config.kind = kind,
            Choice::X(index) => config.x = Column::new(index, &set),
            Choice::Y(index) => {
                config.y = index.map(|i| Column::new(i, &set));
                if index.is_none() {
                    config.aggregate = Aggregate::Count;
                }
            }
            Choice::Aggregate(aggregate) => config.aggregate = aggregate,
        }
        let pages = self.grid().and_then(|table| table.read(cx).delegate().chart_pages());
        self.start_chart(set, pages, Some(config), cx);
    }

    fn save_chart_file(&mut self, file: FileKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chart) = &self.chart else { return };
        let payload = match file {
            FileKind::Query => {
                let Some(config) = chart.config.clone() else { return };
                let saved = self.current_chart_settings(config);
                match saved.file() {
                    Ok(text) => Payload::Text(Arc::new(text)),
                    Err(e) => return self.toast(format!("Não foi possível preparar a consulta: {e}"), window, cx),
                }
            }
            FileKind::Svg | FileKind::Png => {
                let Some(Ok(preview)) = &chart.preview else { return };
                if file == FileKind::Svg {
                    Payload::Text(preview.svg.clone())
                } else {
                    Payload::Image(preview.png.clone())
                }
            }
        };
        let answer = cx.prompt_for_new_path(&downloads_dir(), Some(file.name()));
        cx.spawn_in(window, async move |tab, cx| {
            let message = match answer.await {
                Ok(Ok(Some(path))) => {
                    let work = cx.background_spawn(async move {
                        let bytes = match &payload {
                            Payload::Image(img) => img.bytes.as_slice(),
                            Payload::Text(text) => text.as_bytes(),
                        };
                        std::fs::write(&path, bytes).map(|()| path)
                    });
                    match work.await {
                        Ok(path) => format!("Salvo em {}", path.display()),
                        Err(e) => format!("Não foi possível salvar o arquivo: {e}"),
                    }
                }
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(e)) => format!("Não foi possível abrir o seletor de arquivos: {e}"),
            };
            _ = tab.update_in(cx, |tab, window, cx| tab.toast(message, window, cx));
        })
        .detach();
    }

    fn hide_chart(&mut self, cx: &mut Context<Self>) {
        self.remember_chart();
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    pub(super) fn remember_chart(&mut self) {
        if let Some(chart) = self.chart.take()
            && let Some(config) = chart.config
        {
            self.saved_chart = Some(self.current_chart_settings(config));
        }
    }

    pub(super) fn render_chart(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let chart = self.chart.as_ref()?;
        let mut controls =
            div().flex().flex_wrap().items_center().gap_2().p_2().bg(p.bg2).border_b_1().border_color(p.line).child(
                button("chart-grid", p).child("← Grade").on_click(cx.listener(|tab, _, _, cx| tab.hide_chart(cx))),
            );
        if let Some(config) = &chart.config {
            let set = &chart.data;
            controls = controls
                .child(self.chart_menu(
                    "chart-kind",
                    config.kind.label().into(),
                    [Kind::Bars, Kind::Line, Kind::Pie].map(|kind| (kind.label().into(), Choice::Kind(kind))).to_vec(),
                    p,
                    cx,
                ))
                .child(
                    self.chart_menu(
                        "chart-x",
                        format!("X · {}", config.x.label(set)),
                        set.columns
                            .iter()
                            .enumerate()
                            .map(|(i, _)| (Column::new(i, set).label(set), Choice::X(i)))
                            .collect(),
                        p,
                        cx,
                    ),
                )
                .child(
                    self.chart_menu(
                        "chart-y",
                        config.y.as_ref().map_or_else(|| "Y · Linhas".into(), |y| format!("Y · {}", y.label(set))),
                        std::iter::once(("Linhas".into(), Choice::Y(None)))
                            .chain(
                                set.columns
                                    .iter()
                                    .enumerate()
                                    .filter(|&(i, _)| config.aggregate == Aggregate::Count || data::numeric(set, i))
                                    .map(|(i, _)| (Column::new(i, set).label(set), Choice::Y(Some(i)))),
                            )
                            .collect(),
                        p,
                        cx,
                    ),
                )
                .child(
                    self.chart_menu(
                        "chart-aggregate",
                        config.aggregate.label().into(),
                        [Aggregate::Sum, Aggregate::Count, Aggregate::Average]
                            .into_iter()
                            .filter(|&a| a == Aggregate::Count || config.y.as_ref().is_some_and(|y| y.is_numeric(set)))
                            .map(|a| (a.label().into(), Choice::Aggregate(a)))
                            .collect(),
                        p,
                        cx,
                    ),
                )
                .child(
                    button("chart-query-save", p)
                        .child("Salvar consulta…")
                        .on_click(cx.listener(|tab, _, window, cx| tab.save_chart_file(FileKind::Query, window, cx)))
                        .test_support(),
                );
        }
        let ready = matches!(chart.preview, Some(Ok(_)));
        for (id, label, file) in
            [("chart-svg", "Exportar SVG", FileKind::Svg), ("chart-png", "Exportar PNG", FileKind::Png)]
        {
            controls = controls.child(
                button(id, p)
                    .when(!ready, |b| b.opacity(0.5).cursor_default())
                    .child(label)
                    .when(ready, |b| {
                        b.on_click(cx.listener(move |tab, _, window, cx| tab.save_chart_file(file, window, cx)))
                    })
                    .test_support(),
            );
        }
        controls = controls.child(
            button("chart-copy", p)
                .when(!ready, |b| b.opacity(0.5).cursor_default())
                .child("Copiar imagem")
                .when(ready, |b| {
                    b.on_click(cx.listener(|tab, _, window, cx| {
                        if let Some(Ok(preview)) = tab.chart.as_ref().and_then(|c| c.preview.as_ref()) {
                            cx.write_to_clipboard(ClipboardItem::new_image(&preview.png));
                            tab.toast("Gráfico copiado como imagem", window, cx);
                        }
                    }))
                })
                .test_support(),
        );
        let body = match &chart.preview {
            Some(Ok(preview)) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .p_2()
                        .child(img(preview.png.clone()).size_full().object_fit(ObjectFit::Contain)),
                )
                .child(div().p_2().text_xs().text_color(p.mut_).child(if preview.partial {
                    "Apenas as linhas carregadas da consulta. Resultado parcial."
                } else {
                    "Dados retornados pela consulta, antes dos filtros da grade."
                }))
                .into_any_element(),
            Some(Err(error)) => div().p_3().text_color(p.warn).child(error.clone()).into_any_element(),
            None => div().p_3().text_color(p.mut_).child("Gerando gráfico…").into_any_element(),
        };
        Some(div().size_full().flex().flex_col().child(controls).child(body).into_any_element())
    }

    fn chart_menu(
        &self,
        id: &'static str,
        title: String,
        choices: Vec<(String, Choice)>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab = cx.entity().downgrade();
        MenuTrigger::new(button(id, p).max_w(px(220.)).truncate().child(format!("{title} ▾"))).dropdown_menu(
            move |menu, _, _| {
                choices.iter().fold(menu, |menu, (label, choice)| {
                    let tab = tab.clone();
                    let choice = *choice;
                    menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx: &mut App| {
                        _ = tab.update(cx, |tab, cx| tab.edit_chart(choice, cx));
                    }))
                })
            },
        )
    }
}

#[derive(Clone, Copy)]
enum Choice {
    Kind(Kind),
    X(usize),
    Y(Option<usize>),
    Aggregate(Aggregate),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Svg,
    Png,
    Query,
}

impl FileKind {
    fn name(self) -> &'static str {
        match self {
            Self::Svg => "grafico.svg",
            Self::Png => "grafico.png",
            Self::Query => "consulta.sql",
        }
    }
}

enum Payload {
    Text(Arc<String>),
    Image(Arc<Image>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_file_restores_configuration_without_changing_sql() {
        let sql = "SELECT 'groups', 42;";
        let set = data::tests::result(&[]);
        let mut config = Config::suggest(&set, &[]);
        config.kind = Kind::Line;
        config.aggregate = Aggregate::Average;
        let saved = SavedChart { sql: sql.into(), settings: Settings { result: 1, config: config.clone() } };
        let file = saved.file().unwrap();
        assert!(file.starts_with("-- "));
        let (opened, saved) = SavedChart::parse(&file);
        let saved = saved.unwrap();
        assert_eq!(opened.trim(), sql);
        assert_eq!(saved.settings.config, config);
        assert!(saved.matches("SELECT 'groups', 42", 1));
        assert!(!saved.matches(sql, 0));
        assert_eq!(SavedChart::parse(sql).0, sql);
    }

    #[gpui_kit::test]
    fn texto_do_arquivo_com_grafico_volta_do_disco_com_escopo_e_configuracao(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::WindowOptions;
        use mygui_db::saved_queries::ConsultasSalvas;
        use std::path::Path;

        let mut config = Config::suggest(&data::tests::result(&[]), &[]);
        config.kind = Kind::Line;
        let state = serde_json::to_value(SavedChart {
            sql: "select 1".into(),
            settings: Settings { result: 1, config: config.clone() },
        })
        .unwrap();
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@localhost").unwrap();
                let connection = cx.new(|cx| crate::connection::Connection::new(info, None, cx));
                cx.new(|cx| Tab::new("select 1", &connection, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, _, cx| {
            tab.update(cx, |t, _| t.set_saved_chart_state(Some(&state)));
        })
        .unwrap();

        let texto = tab.read_with(cx, |t, _| t.texto_do_arquivo("select 1")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let consultas = ConsultasSalvas::abrir(dir.path()).unwrap();
        consultas.criar(Path::new("grafico.sql"), &texto, Some("loja"), None).unwrap();
        let lido = consultas.ler(Path::new("grafico.sql")).unwrap();
        assert_eq!(lido.conexao.as_deref(), Some("loja"));
        let (sql, saved) = SavedChart::parse(&lido.sql);
        assert_eq!(sql.trim(), "select 1");
        assert_eq!(saved.expect("o cabeçalho do gráfico sobrevive ao disco").settings.config, config);
    }

    #[test]
    fn suggests_pie_from_all_categories_even_with_many_rows() {
        let mut set = data::tests::result(&[(Some("A"), Some("2")), (Some("B"), Some("3"))]);
        set.rows = set.rows.iter().cloned().cycle().take(200).collect();
        let (config, _) = render_chart(&set, None, None);
        assert_eq!(config.kind, Kind::Pie);
        set.truncated = true;
        let (config, _) = render_chart(&set, None, None);
        assert_eq!(config.kind, Kind::Bars);
    }

    #[gpui_kit::test]
    fn grid_chart_exports_and_copies_from_toolbar(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{ClipboardEntry, size};

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
        });
        let handle = cx.open_window(size(px(1200.), px(700.)), |window, cx| {
            let info = mygui_db::ConnInfo::from_url("mysql://test@127.0.0.1:1").unwrap();
            let connection = cx.new(|cx| crate::connection::Connection::new(info, None, cx));
            let sql = "SELECT 'A' AS grupo, 2 AS valor";
            let mut tab = Tab::new(sql, &connection, window, cx);
            tab.begin_execution(&super::super::params::Prepared::plain(sql.to_string()), cx);
            let set = data::tests::result(&[(Some("A"), Some("2")), (Some("B"), Some("3"))]);
            tab.show_with(Ok(super::super::Answer::Sets(vec![set], Default::default())), 0., window, cx);
            tab
        });
        let click = |cx: &mut gpui_kit::TestAppContext, id: &'static str| {
            cx.update_window(*handle, |_, window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        click(cx, "chart");
        click(cx, "chart-copy");
        let clipboard = cx.read_from_clipboard().unwrap();
        let [ClipboardEntry::Image(image)] = clipboard.entries() else { panic!("esperava uma imagem copiada") };
        assert_eq!(image.format, ImageFormat::Png);

        let dir = std::env::temp_dir().join(format!("mygui-chart-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (button, name) in
            [("chart-svg", "grafico.svg"), ("chart-png", "grafico.png"), ("chart-query-save", "consulta.sql")]
        {
            click(cx, button);
            assert!(cx.did_prompt_for_new_path());
            cx.simulate_new_path_selection(|_| Some(dir.join(name)));
            cx.run_until_parked();
        }
        assert!(std::fs::read_to_string(dir.join("grafico.svg")).unwrap().starts_with("<svg "));
        assert_eq!(std::fs::read(dir.join("grafico.png")).unwrap(), image.bytes);
        let file = std::fs::read_to_string(dir.join("consulta.sql")).unwrap();
        let (sql, saved) = SavedChart::parse(&file);
        assert_eq!(sql.trim(), "SELECT 'A' AS grupo, 2 AS valor");
        assert_eq!(saved.unwrap().settings.config.kind, Kind::Pie);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn renders_each_chart_into_the_same_svg_and_png_pipeline() {
        let set = data::tests::result(&[(Some("A & <B>"), Some("2")), (Some("C"), Some("3"))]);
        for kind in [Kind::Bars, Kind::Line, Kind::Pie] {
            let mut config = Config::suggest(&set, &set.rows);
            config.kind = kind;
            let (_, preview) = render_chart(&set, None, Some(config));
            let preview = preview.unwrap_or_else(|e| panic!("{}: {e}", kind.label()));
            assert!(preview.svg.contains("A &amp; &lt;B&gt;"));
            assert!(preview.png.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
            assert_eq!(&preview.png.bytes[16..24], &[0, 0, 7, 8, 0, 0, 3, 152]);
        }
    }
}
