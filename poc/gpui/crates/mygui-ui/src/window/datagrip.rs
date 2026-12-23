//! Diálogo "Importar do DataGrip…" (#237): mostra as conexões MySQL/MariaDB encontradas nas
//! pastas de projetos, deixa marcar quais importar (as que já existem no `~/.myclirc` vêm
//! desmarcadas) e só grava ao clicar em "Importar". A leitura do disco/XML roda em segundo plano.
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement,
    PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _, Styled, Task, WeakEntity, Window, div,
    px,
};
use mygui_db::{SavedConnection, datagrip, saved};

use super::MainWindow;
use crate::theme::Palette;
use crate::widgets::{button, primary};

struct Item {
    name: String,
    conn: SavedConnection,
    selected: bool,
    exists: bool,
}

struct DatagripDialog {
    win: WeakEntity<MainWindow>,
    home: Option<PathBuf>,
    items: Vec<Item>,
    without_tunnel: Vec<String>,
    warnings: Vec<String>,
    loading: bool,
    error: Option<SharedString>,
    focus: FocusHandle,
    task: Task<()>,
}

impl DatagripDialog {
    fn new(win: WeakEntity<MainWindow>, cx: &mut Context<Self>) -> Self {
        let mut dialog = DatagripDialog {
            win,
            home: None,
            items: Vec::new(),
            without_tunnel: Vec::new(),
            warnings: Vec::new(),
            loading: false,
            error: None,
            focus: cx.focus_handle(),
            task: Task::ready(()),
        };
        dialog.load_home(cx);
        dialog
    }

    fn load_home(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        let work = cx.background_spawn(async move {
            let home = saved::user_home();
            let path = saved::myclirc_path();
            let taken = taken_names(path.as_deref());
            let report = match (&home, &path) {
                (Some(home), Some(_)) => datagrip::read_home(home),
                _ => Err("Não achei a pasta pessoal (HOME) para ler o DataGrip e gravar o ~/.myclirc.".to_string()),
            };
            (home, taken, report)
        });
        self.task = cx.spawn(async move |this, cx| {
            let (home, taken, report) = work.await;
            _ = this.update(cx, |dialog, cx| {
                dialog.loading = false;
                dialog.home = home;
                match (report, taken) {
                    (Ok(report), Ok(taken)) => {
                        dialog.set_report(report, &taken);
                        dialog.error = None;
                    }
                    // nomes que não se leem não viram "nenhum nome existente": a lista não aparece
                    (Err(e), _) | (_, Err(e)) => {
                        dialog.clear_report();
                        dialog.error = Some(e.into());
                    }
                }
                cx.notify();
            });
        });
    }

    fn set_report(&mut self, report: datagrip::Report, taken: &HashSet<String>) {
        let datagrip::Report { connections, names, without_tunnel, warnings } = report;
        self.items = build_items(connections, names, taken);
        self.without_tunnel = without_tunnel;
        self.warnings = warnings;
    }

    fn clear_report(&mut self) {
        self.items.clear();
        self.without_tunnel.clear();
        self.warnings.clear();
    }

    /// Escolhe a pasta de um projeto (o `.idea` dela ou a raiz do projeto) e relê em segundo plano.
    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(home) = self.home.clone() else {
            self.error = Some("Não achei a pasta pessoal (HOME) para ler o DataGrip.".into());
            cx.notify();
            return;
        };
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Escolher pasta do projeto".into()),
        });
        self.loading = true;
        self.error = None;
        cx.notify();
        self.task = cx.spawn_in(window, async move |this, cx| {
            let chosen = match paths.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(e)) => {
                    _ = this.update(cx, |dialog, cx| {
                        dialog.loading = false;
                        dialog.error = Some(format!("Falha ao escolher a pasta: {e}").into());
                        cx.notify();
                    });
                    return;
                }
            };
            let Some(chosen) = chosen else {
                _ = this.update(cx, |dialog, cx| {
                    dialog.loading = false;
                    cx.notify();
                });
                return;
            };
            let label = chosen.display().to_string();
            let work = cx.background_spawn(async move { read_project(&chosen, &home) });
            let result = work.await;
            _ = this.update(cx, |dialog, cx| {
                dialog.loading = false;
                match result {
                    Ok((report, taken)) => {
                        dialog.set_report(report, &taken);
                        dialog.error = dialog
                            .items
                            .is_empty()
                            .then(|| format!("Nenhuma conexão MySQL/MariaDB em {label}.").into());
                    }
                    Err(e) => {
                        dialog.clear_report();
                        dialog.error = Some(e.into());
                    }
                }
                cx.notify();
            });
        });
    }

    /// "Importar": grava só as conexões marcadas e mostra o resumo.
    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if self.items.is_empty() {
            self.error = Some("Nenhuma conexão para importar. Escolha a pasta de um projeto do DataGrip.".into());
            cx.notify();
            return;
        }
        let chosen: Vec<bool> = self.items.iter().map(|item| item.selected).collect();
        let found: Vec<SavedConnection> = self.items.iter().map(|item| item.conn.clone()).collect();
        let selected = datagrip::select(&found, &chosen);
        if selected.is_empty() {
            self.error = Some("Marque ao menos uma conexão para importar.".into());
            cx.notify();
            return;
        }
        // o aviso das conexões sem túnel vai no fim do resumo, que sai depois que o cofre responde (#22)
        let without_tunnel: Vec<&str> = self
            .items
            .iter()
            .filter(|item| item.selected && !item.exists && self.without_tunnel.contains(&item.conn.alias))
            .map(|item| item.conn.alias.as_str())
            .collect();
        let sufixo = if without_tunnel.is_empty() {
            String::new()
        } else {
            format!(
                " {} conexão(ões) com SSH no DataGrip ficaram sem túnel (os arquivos não bastam para montar o túnel): {}.",
                without_tunnel.len(),
                without_tunnel.join(", ")
            )
        };
        // o diálogo fecha só quando a importação começa: um erro (arquivo ilegível, outra operação de senhas
        // em andamento) fica na própria janela, com a seleção. O resumo sai depois de fechar, para o alerta
        // não ser aberto sobre este diálogo
        let win = self.win.clone();
        match win.update(cx, |w, cx| w.importar_de("DataGrip", Ok(selected), sufixo, cx)) {
            Ok(Ok(resumo)) => {
                window.close_dialog(cx);
                if let Some(texto) = resumo {
                    _ = win.update(cx, |w, cx| w.show_connection_error(&texto, cx));
                }
            }
            Ok(Err(e)) => {
                self.error = Some(e.into());
                cx.notify();
            }
            // a janela principal já fechou: nada a importar
            Err(_) => window.close_dialog(cx),
        }
    }
}

/// Aceita a pasta `.idea` ou a raiz do projeto (procura `dataSources.xml` ou `.idea/dataSources.xml`).
fn idea_dir_for(chosen: &Path) -> Result<PathBuf, String> {
    if chosen.join("dataSources.xml").is_file() {
        return Ok(chosen.to_path_buf());
    }
    let idea = chosen.join(".idea");
    if idea.join("dataSources.xml").is_file() {
        return Ok(idea);
    }
    Err(format!("Não achei dataSources.xml em {} nem em {}.", chosen.display(), idea.display()))
}

/// Lê a pasta escolhida e os nomes já ocupados no `~/.myclirc` (em segundo plano).
fn read_project(chosen: &Path, home: &Path) -> Result<(datagrip::Report, HashSet<String>), String> {
    let idea = idea_dir_for(chosen)?;
    let report = datagrip::read_report_in(&idea, home)?;
    Ok((report, taken_names(saved::myclirc_path().as_deref())?))
}

/// Nomes ocupados no `~/.myclirc`, legíveis ou não. Sem caminho, nenhum; arquivo ilegível é erro.
fn taken_names(path: Option<&Path>) -> Result<HashSet<String>, String> {
    match path {
        Some(path) => saved::read_taken_aliases(path).map_err(|e| format!("{}: {e}", path.display())),
        None => Ok(HashSet::new()),
    }
}

/// Um item por conexão do relatório, com o nome exibido. Quem já existe no `~/.myclirc` (legível ou
/// não) vem marcado como "já existe" e desmarcado.
fn build_items(connections: Vec<SavedConnection>, names: Vec<String>, taken: &HashSet<String>) -> Vec<Item> {
    let mut names = names.into_iter();
    connections
        .into_iter()
        .map(|conn| {
            let name = names.next().unwrap_or_else(|| conn.alias.clone());
            let exists = taken.contains(&conn.alias);
            Item { name, conn, selected: !exists, exists }
        })
        .collect()
}

impl Render for DatagripDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let rows: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let info = &item.conn.info;
                let db = info.db.as_ref().map(|d| format!("/{d}")).unwrap_or_default();
                let exists = if item.exists { " · já existe" } else { "" };
                let name = if item.name == item.conn.alias {
                    item.conn.alias.clone()
                } else {
                    format!("{} ({})", item.name, item.conn.alias)
                };
                let label = format!("{name} — {}:{}{}{}", info.host, info.port, db, exists);
                Checkbox::new(("datagrip-item", i)).label(label).checked(item.selected).on_click(cx.listener(
                    move |dialog, checked: &bool, _, cx| {
                        if let Some(item) = dialog.items.get_mut(i) {
                            item.selected = *checked;
                            dialog.error = None;
                        }
                        cx.notify();
                    },
                ))
            })
            .collect();
        let empty = !self.loading && self.items.is_empty() && self.error.is_none();
        div()
            .key_context("DatagripImport")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(px(8.))
            .on_key_down(cx.listener(|dialog, e: &KeyDownEvent, window, cx| {
                let m = e.keystroke.modifiers;
                if (m.control || m.platform) && !m.alt && e.keystroke.key.eq_ignore_ascii_case("o") {
                    cx.stop_propagation();
                    dialog.pick_folder(window, cx);
                }
            }))
            .child(div().text_size(px(12.5)).text_color(p.mut_).child(
                "As senhas não são importadas: o app pergunta ao conectar. Conexões com SSH no DataGrip \
                         entram sem túnel. Ctrl+O escolhe a pasta de um projeto.",
            ))
            .when(self.loading, |d| {
                d.child(div().text_size(px(13.)).text_color(p.mut_).child("Procurando conexões do DataGrip…"))
            })
            .when(!self.loading && !self.items.is_empty(), |d| {
                d.child(
                    div()
                        .id("datagrip-list")
                        .max_h(px(360.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(rows),
                )
            })
            .when(empty, |d| {
                d.child(div().text_size(px(13.)).text_color(p.mut_).child(
                    "Nenhuma conexão MySQL/MariaDB encontrada nas pastas padrão do DataGrip. \
                             Escolha a pasta de um projeto.",
                ))
            })
            .when(!self.warnings.is_empty(), |d| {
                let warn = p.warn;
                let rows: Vec<_> = self
                    .warnings
                    .iter()
                    .map(|warning| div().text_size(px(12.5)).text_color(warn).child(warning.clone()))
                    .collect();
                d.child(div().id("datagrip-warnings").flex().flex_col().gap(px(4.)).children(rows))
            })
            .children(self.error.clone().map(|e| div().text_size(px(13.)).text_color(p.err).child(e)))
    }
}

impl MainWindow {
    /// Abre o diálogo de importação do DataGrip; a leitura do disco/testes começa em segundo plano.
    pub fn import_datagrip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let win = cx.entity().downgrade();
        let view = cx.new(|cx| DatagripDialog::new(win, cx));
        let focus = view.read(cx).focus.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (pick, import, enter) = (view.clone(), view.clone(), view.clone());
            dialog
                .title("Importar conexões do DataGrip")
                .w(px(620.))
                .on_ok(move |_, window, cx| {
                    enter.update(cx, |dialog, cx| dialog.import(window, cx));
                    false
                })
                .child(view.clone())
                .footer(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .w_full()
                        .child(button("datagrip-pick-folder", &p).child("Escolher pasta do projeto…").on_click(
                            move |_, window, cx| {
                                pick.update(cx, |dialog, cx| dialog.pick_folder(window, cx));
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    button("datagrip-cancel", &p)
                                        .child("Cancelar")
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .child(primary("datagrip-import", &p).child("Importar").on_click(
                                    move |_, window, cx| {
                                        import.update(cx, |dialog, cx| dialog.import(window, cx));
                                    },
                                )),
                        ),
                )
        });
        window.focus(&focus, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_db::ConnInfo;

    fn conn(alias: &str) -> SavedConnection {
        SavedConnection { alias: alias.into(), info: ConnInfo::from_url("mysql://u@h/").unwrap() }
    }

    #[test]
    fn nome_ilegivel_ja_existe_e_vem_desmarcado() {
        // `ruim` está no arquivo com uma URL que o app não lê: conta como existente, desmarcado
        let taken = saved::taken_aliases("[alias_dsn]\nruim = http://x\nlocal = mysql://u@h/\n");
        let items = build_items(
            vec![conn("ruim"), conn("nova"), conn("local")],
            vec!["Ruim".into(), "nova".into(), "Local".into()],
            &taken,
        );
        let state: Vec<(&str, bool, bool)> = items.iter().map(|i| (i.name.as_str(), i.exists, i.selected)).collect();
        assert_eq!(state, [("Ruim", true, false), ("nova", false, true), ("Local", true, false)]);
    }
}
