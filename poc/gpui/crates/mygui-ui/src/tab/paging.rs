use std::time::Instant;

use gpui_kit::{Context, Window};
use mygui_core::history::Outcome;
use mygui_db::{DbError, paging::PagedQuery};

use super::output::Output;
use super::params::Prepared;
use super::results::{Built, Executed, Health};
use super::{Editable, Tab, TabEvent, history_error};
use crate::connection::PAGED;
use crate::grid::paging::PagedGrid;

impl Tab {
    pub(super) fn query_limit(&self) -> usize {
        if self.limit == PAGED { 20_000 } else { self.limit }
    }

    pub(super) fn start_paged(&mut self, prepared: Prepared, window: &mut Window, cx: &mut Context<Self>) {
        let sql = prepared.sql.clone();
        let source = prepared.source.clone();
        let holds_values = sql != source;
        let cursor = PagedQuery::open(self.runner.info().clone(), sql.clone());
        self.begin_execution(&prepared, cx);
        let (cursor, ready) = match cursor {
            Ok(opening) => opening,
            Err(error) => {
                self.avisa_senha_expirada(&error, cx);
                self.output = Output::Error(error.to_string().into());
                cx.notify();
                return;
            }
        };
        cx.emit(TabEvent::Ran { sql: source.clone() });
        self.opening_page = Some(cursor);
        let started = Instant::now();
        self.output = Output::Running { started, cancelling: false, step: None };
        cx.notify();
        self.spawn_tick(cx);
        self.task = cx.spawn_in(window, async move |this, cx| {
            let opened = ready.recv().await.unwrap_or_else(|_| Err(DbError::Edit("O cursor foi fechado".into())));
            _ = this.update_in(cx, |tab, window, cx| {
                let Some(cursor) = tab.opening_page.take() else { return };
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                match opened {
                    Ok(opened) => {
                        let (paged, set) = PagedGrid::new(cursor, opened);
                        let done = Executed::new(sql.clone(), ms).with_source(source.clone());
                        let mut built = Built::default();
                        let editable = Editable {
                            reason: Some("Use o editor SQL para gravar em resultados paginados".into()),
                            ..Editable::default()
                        };
                        let output = tab.grid_output(set, editable, &done, &mut built, window, cx);
                        if let Output::Grid(grid) = &output {
                            grid.table.update(cx, |table, cx| {
                                table.delegate_mut().set_paged(paged);
                                table.refresh(cx);
                            });
                        }
                        cx.emit(TabEvent::Finished {
                            sql: source.clone(),
                            outcome: Outcome::Ok { ms: ms.round() as u64, rows: None },
                        });
                        built.push_output(sql, source, done.sql, Health::Ok, output);
                        tab.set_results(built, cx);
                    }
                    Err(error) => {
                        tab.avisa_senha_expirada(&error, cx);
                        let message = error.to_string();
                        let outcome = history_error(Outcome::Error(message.clone()), holds_values);
                        cx.emit(TabEvent::Finished { sql: source, outcome });
                        tab.output = Output::Error(message.into());
                        cx.notify();
                    }
                }
            });
        });
    }

    pub(super) fn stop_grid_paging(&self, cx: &mut Context<Self>) {
        if let Some(table) = self.grid() {
            table.update(cx, |table, cx| {
                table.delegate_mut().stop_paging();
                table.refresh(cx);
            });
        }
    }
}
