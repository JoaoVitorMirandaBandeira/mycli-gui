use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, Task, WeakEntity, Window, div, px,
};
use mygui_db::ConnInfo;
use mygui_db::transfer::{self, CsvOptions, CsvPreview};

use super::Tab;
use crate::theme::Palette;
use crate::widgets::{MenuTrigger, button};

struct ImportForm {
    tab: WeakEntity<Tab>,
    info: Arc<ConnInfo>,
    db: String,
    path: PathBuf,
    table: Entity<InputState>,
    options: CsvOptions,
    preview: Option<Arc<CsvPreview>>,
    mapping: Vec<Option<String>>,
    error: Option<String>,
    loading: bool,
    _task: Task<()>,
}

impl Tab {
    pub(crate) fn import_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((info, db)) = self.transfer_target(true, window, cx) else { return };
        let table = self
            .grid()
            .and_then(|grid| {
                let grid = grid.read(cx).delegate();
                grid.edit().editable.insert.as_ref().filter(|(schema, _)| schema == &db).map(|(_, table)| table.clone())
            })
            .unwrap_or_default();
        self.with_input_file(window, cx, move |_, path, window, cx| {
            let tab = cx.entity().downgrade();
            let table = cx.new(|cx| InputState::new(window, cx).default_value(table).placeholder("Tabela de destino"));
            let view = cx.new(|_| ImportForm {
                tab,
                info,
                db,
                path,
                table,
                options: CsvOptions { delimiter: b';', header: true },
                preview: None,
                mapping: Vec::new(),
                error: None,
                loading: false,
                _task: Task::ready(()),
            });
            window.open_alert_dialog(cx, move |dialog, _, _| {
                let view = view.clone();
                dialog
                    .title("Importar CSV")
                    .w(px(760.))
                    .child(view.clone())
                    .ok_text("Importar")
                    .cancel_text("Cancelar")
                    .show_cancel(true)
                    .on_ok(move |_, window, cx| view.update(cx, |form, cx| form.import(window, cx)))
            });
        });
    }
}

impl ImportForm {
    fn load(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let table = self.table.read(cx).value().trim().to_string();
        if table.is_empty() {
            self.error = Some("Informe a tabela de destino.".into());
            cx.notify();
            return;
        }
        self.error = None;
        self.loading = true;
        cx.notify();
        let info = self.info.clone();
        let db = self.db.clone();
        let path = self.path.clone();
        let options = self.options;
        self._task = cx.spawn(async move |form, cx| {
            let preview = cx
                .background_executor()
                .spawn(async move { transfer::preview_csv(&info, db, table, &path, options) })
                .await;
            _ = form.update(cx, |form, cx| {
                form.loading = false;
                match preview {
                    Ok(preview) => {
                        form.mapping = preview
                            .columns
                            .iter()
                            .map(|name| {
                                if !options.header {
                                    return None;
                                }
                                preview
                                    .fields
                                    .iter()
                                    .find(|field| field.name.eq_ignore_ascii_case(name))
                                    .map(|field| field.name.clone())
                            })
                            .collect();
                        form.preview = Some(Arc::new(preview));
                    }
                    Err(error) => form.error = Some(error.to_string()),
                }
                cx.notify();
            });
        });
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(preview) = self.preview.clone() else {
            self.load(cx);
            return false;
        };
        let assigned = self.mapping.iter().flatten().collect::<std::collections::HashSet<_>>();
        if self.mapping.iter().flatten().count() != assigned.len() || assigned.is_empty() {
            self.error = Some("Associe pelo menos uma coluna, sem repetir o destino.".into());
            cx.notify();
            return false;
        }
        if let Some(missing) = preview.fields.iter().find(|field| field.required && !assigned.contains(&field.name)) {
            self.error = Some(format!("Associe a coluna obrigatória {}.", missing.name));
            cx.notify();
            return false;
        }

        let (info, path, options, mapping) = (self.info.clone(), self.path.clone(), self.options, self.mapping.clone());
        self.tab
            .update(cx, |tab, cx| {
                if !tab.still_writable(&info, window, cx) || tab.transfer.is_some() || tab.export_task.is_some() {
                    return false;
                }
                tab.start_transfer(info.clone(), "Importando CSV", "linhas lidas", window, cx, move |progress| {
                    let count = transfer::import_csv(&info, &preview, &path, options, &mapping, &progress)?;
                    Ok(format!("{count} linha(s) importadas em {}.{}", preview.db, preview.table))
                });
                true
            })
            .unwrap_or(false)
    }

    fn preview_element(&self, preview: &CsvPreview, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity().downgrade();
        let cell = |value: &str| div().w(px(128.)).flex_none().px_2().py_1().truncate().child(value.to_owned());
        let header = preview
            .columns
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let chosen = self.mapping.get(index).and_then(Option::as_deref).unwrap_or("Ignorar");
                let entity = entity.clone();
                let choices = preview.fields.iter().map(|f| Some(f.name.clone())).chain([None]).collect::<Vec<_>>();
                div().w(px(128.)).flex_none().child(cell(name).text_color(p.mut_)).child(
                    MenuTrigger::new(button(("csv-dest", index), p).mx_1().child(format!("{chosen} ▾"))).dropdown_menu(
                        move |menu, _, _| {
                            choices.iter().fold(menu, |menu, choice| {
                                let (entity, choice) = (entity.clone(), choice.clone());
                                menu.item(
                                    PopupMenuItem::new(choice.as_deref().unwrap_or("Ignorar").to_owned()).on_click(
                                        move |_, _, cx: &mut App| {
                                            _ = entity.update(cx, |form, cx| {
                                                form.mapping[index] = choice.clone();
                                                form.error = None;
                                                cx.notify();
                                            });
                                        },
                                    ),
                                )
                            })
                        },
                    ),
                )
            })
            .collect::<Vec<_>>();
        div()
            .id("csv-preview")
            .max_h(px(300.))
            .overflow_scroll()
            .border_1()
            .border_color(p.line)
            .child(div().flex().bg(p.bg2).children(header))
            .children(preview.rows.iter().map(|row| div().flex().children(row.iter().map(|value| cell(value)))))
            .into_any_element()
    }
}

impl Render for ImportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let mut form = div().flex().flex_col().gap_2().child(div().text_color(p.mut_).child(format!(
            "{} · {}:{}/{}",
            self.path.display(),
            self.info.host,
            self.info.port,
            self.db
        )));
        if let Some(preview) = &self.preview {
            form = form
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(format!("Destino · {}.{}", preview.db, preview.table))
                        .child(button("csv-back", &p).child("Alterar origem ou tabela").on_click(cx.listener(
                            |form, _, _, cx| {
                                form.preview = None;
                                form.error = None;
                                cx.notify();
                            },
                        ))),
                )
                .child(format!("Prévia de {} linha(s). Escolha a coluna de destino em cada menu.", preview.rows.len()))
                .child(self.preview_element(preview, &p, cx))
                .child(
                    div()
                        .text_color(p.mut_)
                        .child(r"Campos vazios serão importados como texto vazio. \N representa NULL."),
                );
        } else {
            let csv_settings = div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().child("Separador"))
                .children([(b';', "Ponto e vírgula"), (b',', "Vírgula"), (b'\t', "Tabulação")].into_iter().map(
                    |(delimiter, label)| {
                        let selected = self.options.delimiter == delimiter;
                        let mut option = button(("csv-delimiter", delimiter as usize), &p).child(label);
                        if selected {
                            option = option.bg(p.acc).text_color(p.accfg);
                        }
                        option.on_click(cx.listener(move |form, _, _, cx| {
                            if !form.loading {
                                form.options.delimiter = delimiter;
                                cx.notify();
                            }
                        }))
                    },
                ))
                .child(
                    button("csv-header", &p)
                        .child(if self.options.header { "✓ Com cabeçalho" } else { "Sem cabeçalho" })
                        .on_click(cx.listener(|form, _, _, cx| {
                            if !form.loading {
                                form.options.header = !form.options.header;
                                cx.notify();
                            }
                        })),
                );
            form = form.child(Input::new(&self.table)).child(csv_settings).child(
                button("csv-load", &p)
                    .child(if self.loading { "Carregando…" } else { "Ver prévia" })
                    .on_click(cx.listener(|form, _, _, cx| form.load(cx))),
            );
        }
        form.children(self.error.as_ref().map(|e| div().text_color(p.err).child(e.clone())))
    }
}
