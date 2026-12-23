use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, StatefulInteractiveElement as _, Styled, Task, WeakEntity, Window, div, px,
};
use mygui_core::export::{self, Format, UpdateSpec};
use mygui_db::transfer::{self, Backup, Progress, QueryExport};
use mygui_db::{ConnInfo, DbError, DbResult, Session};

use super::{Output, Tab, downloads_dir};
use crate::theme::Palette;
use crate::widgets::{MenuTrigger, button};

mod import;

pub(super) struct Active {
    label: &'static str,
    unit: &'static str,
    progress: Progress,
    _tick: Task<()>,
}

impl Active {
    pub(super) fn stop(&self) {
        self.progress.stop();
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy)]
enum Scope {
    Grid,
    Selection,
    Query,
}

enum ExportSource {
    Grid(crate::grid::ExportSnapshot),
    Query(Arc<ConnInfo>, QueryExport),
}

impl ExportSource {
    fn table_mut(&mut self) -> &mut String {
        match self {
            Self::Grid(snapshot) => &mut snapshot.params.table,
            Self::Query(_, query) => &mut query.table,
        }
    }

    fn update_mut(&mut self) -> &mut Option<UpdateSpec> {
        match self {
            Self::Grid(snapshot) => &mut snapshot.params.update,
            Self::Query(_, query) => &mut query.update,
        }
    }
}

impl Tab {
    pub fn export_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.export_as(Format::Csv, false, window, cx);
    }

    pub(super) fn export_as(&mut self, format: Format, selection: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.transfer_format(format, if selection { Scope::Selection } else { Scope::Grid }, true, window, cx);
    }

    pub fn copy_as(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        self.transfer_format(format, Scope::Grid, false, window, cx);
    }

    pub(super) fn format_menu(
        &self,
        base: gpui_kit::Stateful<gpui_kit::Div>,
        file: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab = cx.entity().downgrade();
        let has_selection = self.grid().is_some_and(|grid| grid.read(cx).delegate().selection_range().is_some());
        let can_query = matches!(&self.output, Output::Grid(grid) if mygui_db::paging::can_page(&grid.raw));
        MenuTrigger::new(base).dropdown_menu(move |menu, window, cx| {
            let formats = |tab: WeakEntity<Tab>, scope| {
                move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                    Format::ALL.into_iter().fold(menu, |menu, format| {
                        let tab = tab.clone();
                        menu.item(PopupMenuItem::new(format.label()).on_click(move |_, window, cx| {
                            _ = tab.update(cx, |tab, cx| tab.transfer_format(format, scope, file, window, cx));
                        }))
                    })
                }
            };
            let mut menu = menu.submenu("Resultado da grade", window, cx, formats(tab.clone(), Scope::Grid));
            if has_selection {
                menu = menu.submenu("Linhas selecionadas", window, cx, formats(tab.clone(), Scope::Selection));
            }
            if file && can_query {
                menu = menu.submenu("Consulta inteira", window, cx, formats(tab.clone(), Scope::Query));
            }
            menu
        })
    }

    fn transfer_format(
        &mut self,
        format: Format,
        scope: Scope,
        file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if (file || format == Format::Update) && !self.transfer_available(window, cx) {
            return;
        }
        let Output::Grid(grid) = &self.output else { return };
        let delegate = grid.table.read(cx).delegate();
        if matches!(scope, Scope::Selection) && delegate.selection_range().is_none() {
            self.toast("Selecione linhas com Shift+clique na grade.", window, cx);
            return;
        }
        let params = delegate.export_params();
        let origin = grid.origin.clone();
        let raw = grid.raw.clone();
        let update_target = if format == Format::Update && params.update.is_none() {
            let target =
                mygui_core::sql::explain_target(&raw).ok().and_then(|sql| mygui_core::sql::select_target_parts(&sql));
            let source_table = params.source_table.clone();
            match source_table.zip(target) {
                Some(((db, table), (sql_db, sql_table, _)))
                    if table == sql_table && sql_db.as_deref().or(origin.db.as_deref()) == Some(db.as_str()) =>
                {
                    Some((db, table, params.columns.clone()))
                }
                _ => {
                    self.toast("O UPDATE exige colunas de uma única tabela com a chave primária.", window, cx);
                    return;
                }
            }
        } else {
            None
        };
        let mut source = match scope {
            Scope::Grid | Scope::Selection => {
                ExportSource::Grid(delegate.export_snapshot(matches!(scope, Scope::Selection)))
            }
            Scope::Query => {
                if self.runner.transaction().is_some() {
                    self.toast("Encerre a transação antes de repetir a consulta para exportar.", window, cx);
                    return;
                }
                ExportSource::Query(
                    origin.clone(),
                    QueryExport {
                        sql: raw,
                        format,
                        table: params.table,
                        column: params.column,
                        update: params.update,
                        expected_columns: params.columns,
                    },
                )
            }
        };
        if let Some((db, table, cols)) = update_target {
            self.export_task = Some(cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        let table = Session::connect(&origin)?.table_edit(&db, &table, &cols)?;
                        DbResult::Ok(UpdateSpec {
                            db,
                            table: table.table,
                            keys: table.keys.into_iter().map(|(col, _)| col).collect(),
                            columns: table.editable,
                        })
                    })
                    .await;
                _ = this.update_in(cx, |tab, window, cx| {
                    tab.export_task = None;
                    match result {
                        Ok(spec) => {
                            *source.update_mut() = Some(spec);
                            tab.deliver_export(source, format, file, window, cx);
                        }
                        Err(error) => {
                            tab.avisa_senha_expirada(&error, cx);
                            show_error("UPDATE indisponível", error.to_string(), window, cx);
                        }
                    }
                });
            }));
            return;
        }
        if format == Format::Insert {
            let name = std::mem::take(source.table_mut());
            self.choose_insert_target(name, source, file, window, cx);
        } else {
            self.deliver_export(source, format, file, window, cx);
        }
    }

    fn choose_insert_target(
        &self,
        name: String,
        source: ExportSource,
        file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = cx.entity().downgrade();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name).placeholder("banco.tabela"));
        let source = std::rc::Rc::new(std::cell::RefCell::new(Some(source)));
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (input, source, tab) = (input.clone(), source.clone(), tab.clone());
            dialog
                .title("Tabela de destino do INSERT")
                .child(Input::new(&input))
                .ok_text(if file { "Escolher arquivo" } else { "Copiar" })
                .cancel_text("Cancelar")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let name = input.read(cx).value();
                    let name = name.trim();
                    let Ok(name) = export::insert_target(name) else { return false };
                    if let Some(mut source) = source.borrow_mut().take() {
                        *source.table_mut() = name;
                        _ = tab.update(cx, |tab, cx| tab.deliver_export(source, Format::Insert, file, window, cx));
                    }
                    true
                })
        });
    }

    fn deliver_export(
        &mut self,
        source: ExportSource,
        format: Format,
        file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !file {
            if let ExportSource::Grid(snapshot) = source {
                match snapshot.render(format) {
                    Ok(text) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        self.toast(format!("Copiado como {}", format.label()), window, cx);
                    }
                    Err(error) => self.toast(error.to_string(), window, cx),
                }
            }
            return;
        }
        if !self.transfer_available(window, cx) {
            return;
        }
        let filename = format!("resultado.{}", format.extension());
        let path = cx.prompt_for_new_path(&downloads_dir(), Some(&filename));
        self.after_file_dialog(path, window, cx, move |tab, path, window, cx| match source {
            ExportSource::Grid(snapshot) => {
                tab.export_task = Some(cx.spawn_in(window, async move |this, cx| {
                    let result = cx
                        .background_spawn(async move {
                            let mut file = transfer::output_file(&path)?;
                            snapshot.write(std::io::BufWriter::new(file.as_file_mut()), format)?;
                            file.persist(&path)?;
                            std::io::Result::Ok(path)
                        })
                        .await;
                    _ = this.update_in(cx, |tab, window, cx| {
                        tab.export_task = None;
                        match result {
                            Ok(path) => tab.toast(format!("Resultado salvo em {}", path.display()), window, cx),
                            Err(error) => show_error("Falha ao salvar o resultado", error.to_string(), window, cx),
                        }
                    });
                }));
            }
            ExportSource::Query(info, request) => {
                let label = "Exportando consulta";
                tab.start_transfer(info.clone(), label, "linhas", window, cx, move |progress| {
                    let count = transfer::export_query(&info, &request, &path, &progress)?;
                    Ok(format!("{count} linha(s) salvas em {}", path.display()))
                });
            }
        });
    }

    fn transfer_available(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.export_task.is_some() || self.transfer.is_some() {
            self.toast("Aguarde a transferência terminar.", window, cx);
            false
        } else {
            true
        }
    }

    fn after_file_dialog<F>(
        &mut self,
        path: impl Future<Output = Result<anyhow::Result<Option<PathBuf>>, F>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, PathBuf, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.export_task = Some(cx.spawn_in(window, async move |this, cx| {
            let path = path.await;
            _ = this.update_in(cx, |tab, window, cx| {
                tab.export_task = None;
                match path {
                    Ok(Ok(Some(path))) => then(tab, path, window, cx),
                    Ok(Err(error)) => show_error("Falha ao escolher arquivo", error.to_string(), window, cx),
                    _ => {}
                }
            });
        }));
    }

    fn with_input_file(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, PathBuf, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let paths =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        self.after_file_dialog(
            async move { paths.await.map(|r| r.map(|paths| paths.and_then(|paths| paths.into_iter().next()))) },
            window,
            cx,
            then,
        );
    }

    fn start_transfer(
        &mut self,
        info: Arc<ConnInfo>,
        label: &'static str,
        unit: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(Progress) -> DbResult<String> + Send + 'static,
    ) {
        if self.transfer.is_some() || self.export_task.is_some() {
            self.toast("Aguarde a transferência terminar.", window, cx);
            return;
        }
        let progress = Progress::new(info);
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        self.transfer = Some(Active { label, unit, progress: progress.clone(), _tick: tick });
        cx.notify();
        self.transfer_task = cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { run(progress) }).await;
            _ = this.update_in(cx, |tab, window, cx| {
                tab.transfer = None;
                cx.notify();
                match result {
                    Ok(message) => tab.toast(message, window, cx),
                    Err(DbError::Cancelled) => tab.toast("Transferência cancelada", window, cx),
                    Err(error) => {
                        tab.avisa_senha_expirada(&error, cx);
                        show_error("Falha na transferência", error.to_string(), window, cx);
                    }
                }
            });
        });
    }

    pub(super) fn transfer_status(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let active = self.transfer.as_ref()?;
        let status = if active.progress.cancelled() {
            "Cancelando…".into()
        } else {
            format!("{} · {} {}", active.label, active.progress.count(), active.unit)
        };
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_1()
                .bg(p.bg2)
                .child(status)
                .when(!active.progress.cancelled(), |row| {
                    row.child(button("cancel-transfer", p).child("Cancelar").on_click(cx.listener(|tab, _, _, cx| {
                        if let Some(active) = &tab.transfer {
                            active.stop();
                        }
                        cx.notify();
                    })))
                })
                .into_any_element(),
        )
    }

    fn transfer_target(
        &mut self,
        write: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Arc<ConnInfo>, String)> {
        if write && let Some(reason) = self.grid_protection(cx) {
            self.toast(reason, window, cx);
            return None;
        }
        let info = self.connection.read(cx).info.clone();
        match &info.db {
            Some(db) => Some((info.clone(), db.clone())),
            None => {
                self.toast("Selecione o banco de dados primeiro.", window, cx);
                None
            }
        }
    }

    pub(crate) fn dump_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((info, db)) = self.transfer_target(false, window, cx) else { return };
        if !self.transfer_available(window, cx) {
            return;
        }
        let path = cx.prompt_for_new_path(&downloads_dir(), Some("backup.sql"));
        self.after_file_dialog(path, window, cx, move |tab, path, window, cx| {
            tab.run_backup(info, db, path, Backup::Dump, window, cx);
        });
    }

    pub(crate) fn restore_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((info, db)) = self.transfer_target(true, window, cx) else { return };
        self.with_input_file(window, cx, move |_, path, window, cx| {
            let target = format!("{}:{} / {db}", info.host, info.port);
            let message = format!("Executar {} em {target}? Restaure apenas arquivos de confiança. O SQL pode substituir dados e objetos, inclusive em outros bancos citados no arquivo. O cancelamento não desfaz comandos já aplicados.", path.display());
            let tab = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let (tab, info, db, path) = (tab.clone(), info.clone(), db.clone(), path.clone());
                dialog.title("Restaurar backup SQL?")
                    .description(message.clone()).ok_text("Restaurar").cancel_text("Cancelar").show_cancel(true)
                    .on_ok(move |_, window, cx| {
                        _ = tab.update(cx, |tab, cx| {
                            if tab.still_writable(&info, window, cx) {
                                tab.run_backup(info.clone(), db.clone(), path.clone(), Backup::Restore, window, cx);
                            }
                        });
                        true
                    })
            });
        });
    }

    fn still_writable(&mut self, info: &ConnInfo, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.connection.read(cx).info.as_ref() != info {
            self.toast("O destino da aba mudou. Abra a operação novamente.", window, cx);
            false
        } else {
            self.transfer_target(true, window, cx).is_some()
        }
    }

    fn run_backup(
        &mut self,
        info: Arc<ConnInfo>,
        db: String,
        path: PathBuf,
        kind: Backup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = if kind == Backup::Dump { "Gerando backup" } else { "Restaurando backup" };
        self.start_transfer(info.clone(), label, "bytes", window, cx, move |progress| {
            transfer::backup(&info, &db, &path, kind, &progress)?;
            Ok(if kind == Backup::Dump {
                format!("Backup salvo em {}", path.display())
            } else {
                "Restauração concluída".into()
            })
        });
    }
}

fn show_error(title: &'static str, message: String, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let p = Palette::of(cx);
        let to_copy = message.clone();
        let preview = message.lines().take(40).collect::<Vec<_>>().join("\n");
        dialog.title(title).w(px(560.)).child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().id("transfer-errors").max_h(px(300.)).overflow_y_scroll().child(preview))
                .child(button("copy-transfer-error", &p).child("Copiar relatório").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(to_copy.clone()));
                })),
        )
    });
}
