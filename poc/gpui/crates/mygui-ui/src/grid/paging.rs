use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use gpui_kit::component::table::TableState;
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Task, div,
    px,
};
use mygui_db::Row;
use mygui_db::paging::{CountQuery, OpenedPage, Page, PagedQuery, RowFile};

use super::ResultGrid;
use crate::{theme::Palette, widgets::button};

pub(crate) struct PagedGrid {
    cursor: Option<PagedQuery>,
    file: Arc<Mutex<RowFile>>,
    offsets: Vec<u64>,
    cache: RefCell<Option<(usize, Row)>>,
    more: bool,
    loading: bool,
    read_error: Option<SharedString>,
    count: Option<CountQuery>,
    count_label: Option<SharedString>,
    page_task: Task<()>,
    count_task: Task<()>,
}

impl PagedGrid {
    pub(crate) fn new(cursor: PagedQuery, opened: OpenedPage) -> (Self, mygui_db::ResultSet) {
        (
            Self {
                cursor: Some(cursor),
                file: Arc::new(Mutex::new(opened.rows)),
                offsets: opened.first.offsets,
                cache: RefCell::new(None),
                more: opened.first.more,
                loading: false,
                read_error: None,
                count: None,
                count_label: None,
                page_task: Task::ready(()),
                count_task: Task::ready(()),
            },
            opened.set,
        )
    }

    pub(super) fn len(&self) -> usize {
        self.offsets.len()
    }

    pub(super) fn has_more(&self) -> bool {
        self.more
    }

    pub(super) fn cell<T>(&self, row: usize, col: usize, render: impl FnOnce(&str) -> T) -> Option<T> {
        let mut cache = self.cache.borrow_mut();
        if cache.as_ref().is_none_or(|(index, _)| *index != row) {
            *cache = Some((row, self.file.lock().ok()?.read(*self.offsets.get(row)?).ok()?));
        }
        cache.as_ref()?.1.get(col)?.as_deref().map(render)
    }

    fn append(&mut self, page: Page) {
        self.offsets.extend(page.offsets);
        self.more = page.more;
    }
}

pub(crate) struct ChartPages {
    file: Arc<Mutex<RowFile>>,
    offsets: Vec<u64>,
    pub incomplete: bool,
}

impl ChartPages {
    pub fn rows(&self) -> impl Iterator<Item = Result<Row, String>> + '_ {
        self.offsets
            .iter()
            .copied()
            .map(|offset| self.file.lock().map_err(|e| e.to_string())?.read(offset).map_err(|e| e.to_string()))
    }
}

impl ResultGrid {
    pub(crate) fn chart_pages(&self) -> Option<ChartPages> {
        let page = self.paged.as_ref()?;
        Some(ChartPages {
            file: page.file.clone(),
            offsets: page.offsets.clone(),
            incomplete: page.more || page.read_error.is_some(),
        })
    }

    pub(crate) fn set_paged(&mut self, paged: PagedGrid) {
        self.paged = Some(paged);
        self.index_w = 6. * super::CHAR_W + 26.;
        self.columns[0].width = px(self.index_w);
        let available = self.fitted;
        self.fitted = -1.;
        self.fit(available);
    }

    pub(crate) fn stop_paging(&mut self) {
        let Some(paged) = &mut self.paged else { return };
        if paged.more {
            paged.cursor = None;
            paged.more = false;
            paged.loading = false;
            paged.page_task = Task::ready(());
            paged.read_error = Some("Carregamento interrompido".into());
        }
        if paged.count.take().is_some() {
            paged.count_task = Task::ready(());
            paged.count_label = Some("Contagem cancelada".into());
        }
    }

    pub(super) fn can_fetch(&self) -> bool {
        self.paged.as_ref().is_some_and(|page| page.more && !page.loading)
    }

    pub fn fetch(&mut self, all: bool, cx: &mut Context<TableState<Self>>) {
        if !self.can_fetch() {
            return;
        }
        let paged = self.paged.as_mut().expect("resultado paginado");
        let Some(cursor) = &paged.cursor else { return };
        let mut reply = cursor.next();
        paged.loading = true;
        paged.page_task = cx.spawn(async move |weak, cx| {
            loop {
                let answer = reply.recv().await;
                let next = weak.update(cx, |table, cx| {
                    let grid = table.delegate_mut();
                    let paged = grid.paged.as_mut().expect("resultado paginado");
                    match answer {
                        Ok(Ok(page)) => paged.append(page),
                        Ok(Err(error)) => {
                            paged.read_error = Some(error.to_string().into());
                            paged.more = false;
                        }
                        Err(_) => {
                            paged.read_error = Some("O cursor foi fechado antes do fim do resultado".into());
                            paged.more = false;
                        }
                    }
                    let next = if all && paged.more { paged.cursor.as_ref().map(PagedQuery::next) } else { None };
                    paged.loading = next.is_some();
                    grid.refresh_paged_view();
                    table.refresh(cx);
                    cx.notify();
                    next
                });
                match next {
                    Ok(Some(receiver)) => reply = receiver,
                    _ => break,
                }
            }
        });
        cx.notify();
    }

    fn start_count(&mut self, cx: &mut Context<TableState<Self>>) {
        let Some(paged) = &mut self.paged else { return };
        let Some(cursor) = &paged.cursor else { return };
        if paged.count.take().is_some() {
            paged.count_task = Task::ready(());
            paged.count_label = Some("Contagem cancelada".into());
            cx.notify();
            return;
        }
        match cursor.count() {
            Ok((query, result)) => {
                paged.count = Some(query);
                paged.count_label = Some("Contando…".into());
                paged.count_task = cx.spawn(async move |table, cx| {
                    let answer = result.recv().await;
                    _ = table.update(cx, |table, cx| {
                        let paged = table.delegate_mut().paged.as_mut().expect("resultado paginado");
                        paged.count.take();
                        paged.count_label = Some(match answer {
                            Ok(Ok(total)) => format!("Total no servidor · {total}").into(),
                            Ok(Err(error)) => format!("Contagem indisponível · {error}").into(),
                            Err(_) => "Contagem indisponível".into(),
                        });
                        cx.notify();
                    });
                });
            }
            Err(error) => paged.count_label = Some(format!("Contagem indisponível · {error}").into()),
        }
        cx.notify();
    }

    pub(crate) fn paging_controls(
        &self,
        table: &gpui_kit::Entity<TableState<Self>>,
        p: &Palette,
    ) -> Option<AnyElement> {
        let paged = self.paged.as_ref()?;
        let next = table.clone();
        let all = table.clone();
        let stop = table.clone();
        let count = table.clone();
        let loading = paged.loading;
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .text_size(px(12.5))
                .children((paged.more && !loading).then(|| {
                    button("next-result-page", p).child("Carregar mais").on_click(move |_, _, cx| {
                        next.update(cx, |t, cx| t.delegate_mut().fetch(false, cx));
                    })
                }))
                .children((paged.more && !loading).then(|| {
                    button("all-result-pages", p).child("Carregar tudo").on_click(move |_, _, cx| {
                        all.update(cx, |t, cx| t.delegate_mut().fetch(true, cx));
                    })
                }))
                .children(paged.more.then(|| {
                    button("stop-result-pages", p).child("Parar carregamento").on_click(move |_, _, cx| {
                        stop.update(cx, |t, cx| {
                            t.delegate_mut().stop_paging();
                            t.refresh(cx);
                            cx.notify();
                        });
                    })
                }))
                .children(paged.cursor.is_some().then(|| {
                    button("count-result", p)
                        .child(if paged.count.is_some() { "Cancelar contagem" } else { "Contar no servidor" })
                        .on_click(move |_, _, cx| {
                            count.update(cx, |t, cx| t.delegate_mut().start_count(cx));
                        })
                }))
                .children(paged.count_label.clone())
                .children(paged.read_error.clone().map(|error| div().text_color(p.warn).child(error)))
                .into_any_element(),
        )
    }

    pub(super) fn paging_status(&self) -> Option<&'static str> {
        let page = self.paged.as_ref()?;
        Some(if page.loading {
            "Carregando linhas…"
        } else if page.more {
            "Role para carregar mais"
        } else {
            ""
        })
    }
}
