//! Histórico de consultas (Alt+H): busca no SQL, na conexão, no banco e no erro; clicar num item
//! põe o SQL no editor da aba ativa (sem executar), como na v1. Cada item mostra a duração, as
//! linhas ou o erro da última execução e, para a mesma consulta (sem literais), um *sparkline* do
//! tempo com a tendência. O histórico em si fica em `mygui-core`.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, Subscription, WeakEntity, Window, div, px,
};
use mygui_core::history::{self, HistEntry, Outcome};

use super::MainWindow;
use crate::theme::Palette;

/// Quanto do SQL aparece em cada item.
const PREVIEW_CHARS: usize = 400;

/// Milissegundos desde 1970, como o campo `t` do histórico.
pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

struct HistoryView {
    win: WeakEntity<MainWindow>,
    items: Vec<HistEntry>,
    query: Entity<InputState>,
    only_errors: bool,
    _sub: Subscription,
}

impl HistoryView {
    fn new(win: WeakEntity<MainWindow>, items: Vec<HistEntry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("buscar no histórico…"));
        let _sub = cx.subscribe(&query, |_, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                cx.notify();
            }
        });
        HistoryView { win, items, query, only_errors: false, _sub }
    }

    fn pick(&self, k: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(k) else { return };
        let sql = item.sql.clone();
        // o diálogo fecha antes: quem fecha pode devolver o foco, e o editor precisa ficar com ele
        window.close_dialog(cx);
        _ = self.win.update(cx, |w, cx| w.insert_history(&sql, window, cx));
    }
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let found = history::search(&self.items, &self.query.read(cx).value(), self.only_errors);
        let now = now_ms();
        let rows: Vec<_> = found
            .into_iter()
            .map(|k| {
                let h = &self.items[k];
                let sql: String = h.sql.chars().take(PREVIEW_CHARS).collect();
                let hover = p.bg3;
                div()
                    .id(("hist", k))
                    .debug_selector(move || format!("hist-item-{k}"))
                    .px(px(16.))
                    .py(px(6.))
                    .border_t_1()
                    .border_color(p.line)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(k, window, cx)))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x(px(6.))
                            .text_size(px(12.5))
                            .text_color(p.mut_)
                            .child(format!("{} · {} · {}", h.alias, h.db, history::age_label(now, h.t)))
                            .children(run_label(h).map(|t| div().child(format!("· {t}"))))
                            .children(timing(&self.items, k).map(|(spark, trend)| {
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .child(div().font_family(Palette::mono(cx)).child(spark))
                                    .children(trend.map(|t| div().text_color(p.warn).child(t)))
                            })),
                    )
                    .children(
                        h.error
                            .as_ref()
                            .map(|e| div().text_size(px(12.5)).text_color(p.err).child(format!("erro: {e}"))),
                    )
                    .child(
                        div()
                            .max_h(px(90.))
                            .overflow_hidden()
                            .font_family(Palette::mono(cx))
                            .text_size(px(12.5))
                            .child(sql),
                    )
            })
            .collect();
        let empty = rows.is_empty();
        let only_errors = Checkbox::new("hist-only-errors").label("Só com erro").checked(self.only_errors).on_click(
            cx.listener(|this, checked: &bool, _, cx| {
                this.only_errors = *checked;
                cx.notify();
            }),
        );
        div().flex().flex_col().gap(px(8.)).child(Input::new(&self.query)).child(only_errors).child(
            div()
                .id("hist-list")
                .max_h(px(420.))
                .overflow_y_scroll()
                .children(rows)
                .children(empty.then(|| div().p(px(16.)).text_color(p.mut_).child("Nada por aqui."))),
        )
    }
}

/// "12 ms · 3 linhas" da última execução bem-sucedida; nada se ainda não terminou ou deu erro.
fn run_label(h: &HistEntry) -> Option<String> {
    if h.error.is_some() {
        return None;
    }
    let ms = history::duration_label(h.last_ms()?);
    Some(match h.rows {
        Some(1) => format!("{ms} · 1 linha"),
        Some(n) => format!("{ms} · {n} linhas"),
        None => ms,
    })
}

/// *Sparkline* do tempo da mesma consulta (sem literais) e a tendência, com duas execuções ou mais.
fn timing(items: &[HistEntry], k: usize) -> Option<(String, Option<String>)> {
    let ms = history::timings(items, k);
    let spark = history::sparkline(&ms);
    (!spark.is_empty()).then(|| (spark, history::trend(&ms)))
}

impl MainWindow {
    /// Alt+H e o botão "Histórico".
    pub fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let win = cx.entity().downgrade();
        let items = self.hist.clone();
        let view = cx.new(|cx| HistoryView::new(win, items, window, cx));
        let input = view.read(cx).query.read(cx).focus_handle(cx);
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title("Histórico de consultas").w(px(640.)).child(view.clone())
        });
        window.focus(&input, cx);
    }

    /// Escolheu um item: o SQL vai para o editor da aba ativa.
    pub(super) fn insert_history(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.revelar_aba(window, cx);
        let tab = self.active_tab().clone();
        tab.update(cx, |t, cx| t.set_sql(sql, window, cx));
        let editor = tab.read(cx).editor.clone();
        window.focus(&editor.focus_handle(cx), cx);
    }

    /// Uma instrução saiu da aba `emitter`: entra no topo do histórico.
    pub(super) fn record_history(&mut self, sql: String, alias: String, db: String, cx: &mut Context<Self>) {
        if history::push(&mut self.hist, HistEntry { sql, alias, db, t: now_ms(), ..Default::default() }) {
            self.schedule_save(cx);
        }
    }

    /// A instrução terminou: duração e linhas (ou o erro) vão para o item dela.
    pub(super) fn finish_history(&mut self, sql: &str, outcome: Outcome, cx: &mut Context<Self>) {
        if history::finish(&mut self.hist, sql, outcome) {
            self.schedule_save(cx);
        }
    }
}
