//! Histórico de consultas (Alt+H): busca no SQL e na conexão; clicar num item põe o SQL no
//! editor da aba ativa (sem executar), como na v1. O histórico em si fica em `mygui-core`.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, Subscription, WeakEntity, Window, div, px,
};
use mygui_core::history::{self, HistEntry};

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
        HistoryView { win, items, query, _sub }
    }

    fn pick(&self, k: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(k) else { return };
        let sql = item.sql.clone();
        _ = self.win.update(cx, |w, cx| w.insert_history(&sql, window, cx));
        window.close_dialog(cx);
    }
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let found = history::search(&self.items, &self.query.read(cx).value());
        let now = now_ms();
        let rows: Vec<_> = found
            .into_iter()
            .map(|k| {
                let h = &self.items[k];
                let sql: String = h.sql.chars().take(PREVIEW_CHARS).collect();
                let hover = p.bg3;
                div()
                    .id(("hist", k))
                    .px(px(16.))
                    .py(px(6.))
                    .border_t_1()
                    .border_color(p.line)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick(k, window, cx)))
                    .child(div().text_size(px(12.5)).text_color(p.mut_).child(format!(
                        "{} · {} · {}",
                        h.alias,
                        h.db,
                        history::age_label(now, h.t)
                    )))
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
        div().flex().flex_col().gap(px(8.)).child(Input::new(&self.query)).child(
            div()
                .id("hist-list")
                .max_h(px(420.))
                .overflow_y_scroll()
                .children(rows)
                .children(empty.then(|| div().p(px(16.)).text_color(p.mut_).child("Nada por aqui."))),
        )
    }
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
        let tab = self.active_tab().clone();
        tab.update(cx, |t, cx| t.set_sql(sql, window, cx));
        let editor = tab.read(cx).editor.clone();
        window.focus(&editor.focus_handle(cx), cx);
    }

    /// Uma instrução saiu da aba `emitter`: entra no topo do histórico.
    pub(super) fn record_history(&mut self, sql: String, alias: String, db: String, cx: &mut Context<Self>) {
        if history::push(&mut self.hist, HistEntry { sql, alias, db, t: now_ms() }) {
            self.schedule_save(cx);
        }
    }
}
