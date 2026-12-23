//! Aba "Índices · tabela" (`SHOW INDEX`, #73): o botão "＋ Novo índice" abre o modal da v1 (nome,
//! colunas com ordem ajustável, `UNIQUE`) e "Excluir índice" apaga o da linha selecionada.
//! O DDL roda em conexão própria (`mygui_db::create_index`), então a transação da aba não muda.
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement as _, Styled, Subscription, Task, WeakEntity, Window, div, px,
};
use mygui_db::{NewIndex, create_index, drop_index};

use super::Tab;
use crate::connection::Connection;
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// A tabela cujos índices a aba mostra, e o SQL (sem `;`) que o mostra.
#[derive(Clone)]
pub(super) struct IndexTarget {
    pub db: String,
    pub table: String,
    pub sql: String,
}

/// O SQL sem o `;` final e sem espaço nas pontas, para comparar com o que a aba executou.
fn normalized(sql: &str) -> &str {
    sql.trim().trim_end_matches(';').trim_end()
}

/// `SHOW INDEX FROM tabela FROM banco;` com os nomes entre crases.
pub fn show_index_sql(db: &str, table: &str) -> String {
    let q = |s: &str| format!("`{}`", s.replace('`', "``"));
    format!("SHOW INDEX FROM {} FROM {};", q(table), q(db))
}

impl Tab {
    /// Marca esta aba como a lista de índices de `db.table` (aberta pela lateral).
    pub fn set_index_target(&mut self, db: String, table: String) {
        let sql = normalized(&show_index_sql(&db, &table)).to_string();
        self.index_target = Some(IndexTarget { db, table, sql });
    }

    /// O alvo, só enquanto o resultado mostrado é mesmo o `SHOW INDEX` dele (se o SQL do editor
    /// mudou e rodou outra coisa, os botões saem).
    pub(super) fn active_index_target(&self) -> Option<&IndexTarget> {
        self.index_target.as_ref().filter(|t| normalized(&self.last_raw) == t.sql)
    }

    /// Os botões "＋ Novo índice" e "Excluir índice" da barra do resultado.
    pub(super) fn index_buttons(&self, target: &IndexTarget, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let key = self.grid().and_then(|g| g.read(cx).delegate().current_row_value("Key_name"));
        let busy = self.is_running();
        let compact = |b: gpui_kit::Stateful<gpui_kit::Div>| b.py(px(3.)).px(px(10.)).text_size(px(13.));
        let new = compact(button("new-index", p))
            .when(busy, |b| b.opacity(0.5).cursor_default())
            .when(!busy, |b| b.on_click(cx.listener(|this, _, window, cx| this.open_index_form(window, cx))))
            .child("＋ Novo índice");
        let drop = compact(button("drop-index", p))
            .when(key.is_none() || busy, |b| b.opacity(0.5).cursor_default())
            .when(key.is_some() && !busy, |b| {
                let name = key.clone().unwrap_or_default();
                let table = target.table.clone();
                b.on_click(cx.listener(move |this, _, window, cx| {
                    this.confirm_drop_index(name.clone(), table.clone(), window, cx)
                }))
            })
            .child("Excluir índice");
        vec![new.into_any_element(), drop.into_any_element()]
    }

    /// Roda o `SHOW INDEX` de novo, depois de criar ou excluir um índice.
    fn refresh_indexes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.index_target.clone() {
            self.start(super::params::Prepared::plain(show_index_sql(&t.db, &t.table)), false, window, cx);
        }
    }

    fn confirm_drop_index(&mut self, name: String, table: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid_protection(cx).is_some() {
            self.toast("Alteração de índice indisponível em somente leitura ou no modo manual", window, cx);
            return;
        }
        let Some(db) = self.index_target.as_ref().map(|t| t.db.clone()) else { return };
        let tab = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (tab, name, table, db) = (tab.clone(), name.clone(), table.clone(), db.clone());
            let what =
                if name == "PRIMARY" { "a chave primária".to_string() } else { format!("o índice “{name}”") };
            alert
                .title(format!("Excluir {what}?"))
                .description(format!(
                    "ALTER TABLE em {db}.{table}. Em tabelas grandes isso pode demorar e bloquear escritas."
                ))
                .ok_text("Excluir")
                .cancel_text("Voltar")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    _ = tab.update(cx, |t, cx| t.drop_index_now(&db, &table, &name, window, cx));
                    true
                })
        });
    }

    fn drop_index_now(&mut self, db: &str, table: &str, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid_protection(cx).is_some() {
            return;
        }
        let info = self.runner.info().clone();
        let (db, table, name) = (db.to_string(), table.to_string(), name.to_string());
        let work = cx.background_spawn(async move { drop_index(&info, &db, &table, &name) });
        self._index_task = cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            _ = this.update_in(cx, |this, window, cx| match r {
                Ok(()) => {
                    this.toast("Índice excluído", window, cx);
                    this.refresh_indexes(window, cx);
                }
                Err(e) => {
                    this.avisa_senha_expirada(&e, cx);
                    this.toast(format!("Não excluiu: {e}"), window, cx);
                }
            });
        });
    }

    fn open_index_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.grid_protection(cx).is_some() {
            self.toast("Alteração de índice indisponível em somente leitura ou no modo manual", window, cx);
            return;
        }
        let Some(target) = self.index_target.clone() else { return };
        let tab = cx.entity().downgrade();
        let info = self.runner.info().clone();
        let connection = self.connection.clone();
        let form = cx.new(|cx| IndexForm::new(tab, info, connection, target, window, cx));
        let first = form.read(cx).name.read(cx).focus_handle(cx);
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (save, enter) = (form.clone(), form.clone());
            // Enter cria; o formulário fecha o diálogo sozinho quando dá certo
            dialog
                .title("Novo índice")
                .w(px(480.))
                .on_ok(move |_, window, cx| {
                    enter.update(cx, |f, cx| f.submit(window, cx));
                    false
                })
                .child(form.clone())
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("index-cancel", &p).child("Cancelar").on_click({
                            let form = form.clone();
                            move |_, window, cx| {
                                // com a criação em andamento o diálogo fica (a v1 também)
                                if !form.read(cx).saving {
                                    window.close_dialog(cx);
                                }
                            }
                        }))
                        .child(
                            primary("index-save", &p)
                                .child("Criar índice")
                                .on_click(move |_, window, cx| save.update(cx, |f, cx| f.submit(window, cx))),
                        ),
                )
        });
        window.focus(&first, cx);
    }
}

/// O formulário do modal: nome, `UNIQUE` e as colunas escolhidas, em ordem.
struct IndexForm {
    tab: WeakEntity<Tab>,
    info: std::sync::Arc<mygui_db::ConnInfo>,
    connection: Entity<Connection>,
    target: IndexTarget,
    name: Entity<InputState>,
    unique: bool,
    selected: Vec<String>,
    saving: bool,
    message: Option<(bool, SharedString)>,
    _task: Task<()>,
    _observe: Subscription,
}

impl IndexForm {
    fn new(
        tab: WeakEntity<Tab>,
        info: std::sync::Arc<mygui_db::ConnInfo>,
        connection: Entity<Connection>,
        target: IndexTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("ex.: ix_cliente_data"));
        // as colunas da tabela chegam sob demanda: pede e redesenha quando chegarem
        connection.update(cx, |c, cx| c.ensure_columns([target.table.as_str()], cx));
        let observe = cx.observe(&connection, |_, _, cx| cx.notify());
        IndexForm {
            tab,
            info,
            connection,
            target,
            name,
            unique: false,
            selected: vec![],
            saving: false,
            message: None,
            _task: Task::ready(()),
            _observe: observe,
        }
    }

    /// Colunas da tabela ainda fora do índice; `None` enquanto não foram lidas.
    fn available(&self, cx: &App) -> Option<Vec<String>> {
        let c = self.connection.read(cx);
        let table = c.schema.table(&self.target.table)?;
        table
            .loaded
            .then(|| table.columns.iter().map(|c| c.name.clone()).filter(|n| !self.selected.contains(n)).collect())
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let current = self.tab.upgrade().is_some_and(|tab| {
            let tab = tab.read(cx);
            tab.grid_protection(cx).is_none() && tab.runner.uses(&self.info)
        });
        if !current {
            self.message = Some((true, "O destino ou a proteção da aba mudou. Abra o formulário novamente.".into()));
            cx.notify();
            return;
        }
        let index = NewIndex {
            db: self.target.db.clone(),
            table: self.target.table.clone(),
            name: self.name.read(cx).value().to_string(),
            columns: self.selected.clone(),
            unique: self.unique,
        };
        // as mesmas regras do servidor, antes de abrir conexão
        if let Err(e) = index.sql() {
            self.message = Some((true, e.to_string().into()));
            cx.notify();
            return;
        }
        self.saving = true;
        self.message = Some((false, "Criando índice…".into()));
        cx.notify();
        let info = self.info.clone();
        let work = cx.background_spawn(async move { create_index(&info, &index) });
        self._task = cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match r {
                    Ok(()) => {
                        window.close_dialog(cx);
                        _ = this.tab.update(cx, |t, cx| {
                            t.toast("Índice criado", window, cx);
                            t.refresh_indexes(window, cx);
                        });
                    }
                    Err(e) => {
                        _ = this.tab.update(cx, |t, cx| t.avisa_senha_expirada(&e, cx));
                        this.message = Some((true, e.to_string().into()));
                    }
                }
                cx.notify();
            });
        });
    }

    fn move_column(&mut self, i: usize, step: isize, cx: &mut Context<Self>) {
        let j = i as isize + step;
        if j >= 0 && (j as usize) < self.selected.len() {
            self.selected.swap(i, j as usize);
            cx.notify();
        }
    }
}

impl Render for IndexForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let busy = self.saving;
        let label = |text: &'static str| div().text_size(px(12.5)).text_color(p.mut_).child(text);
        let unique = Checkbox::new("index-unique").label("Índice único").checked(self.unique).on_click(cx.listener(
            |this, checked: &bool, _, cx| {
                if !this.saving {
                    this.unique = *checked;
                    cx.notify();
                }
            },
        ));
        let picks = match self.available(cx) {
            None => div().text_color(p.mut_).child("carregando colunas…").into_any_element(),
            Some(cols) if cols.is_empty() => {
                div().text_color(p.mut_).child("todas as colunas já estão no índice").into_any_element()
            }
            Some(cols) => div()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .children(cols.into_iter().enumerate().map(|(i, col)| {
                    let add = col.clone();
                    button(("index-pick", i), &p)
                        .py(px(2.))
                        .px(px(8.))
                        .text_size(px(12.5))
                        .when(busy, |b| b.opacity(0.5).cursor_default())
                        .when(!busy, |b| {
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.selected.push(add.clone());
                                cx.notify();
                            }))
                        })
                        .child(format!("＋ {col}"))
                }))
                .into_any_element(),
        };
        let last = self.selected.len().saturating_sub(1);
        let chosen = div().flex().flex_col().gap(px(3.)).children(self.selected.iter().enumerate().map(|(i, col)| {
            let step = |id: &'static str, text: &'static str, delta: isize, off: bool, cx: &mut Context<Self>| {
                button((id, i), &p)
                    .px(px(7.))
                    .py(px(1.))
                    .when(off || busy, |b| b.opacity(0.4).cursor_default())
                    .when(!off && !busy, |b| {
                        b.on_click(cx.listener(move |this, _, _, cx| this.move_column(i, delta, cx)))
                    })
                    .child(text)
            };
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(div().w(px(22.)).text_color(p.mut_).child(format!("{}.", i + 1)))
                .child(div().flex_1().truncate().font_family(Palette::mono(cx)).child(col.clone()))
                .child(step("index-up", "↑", -1, i == 0, cx))
                .child(step("index-down", "↓", 1, i == last, cx))
                .child(
                    button(("index-remove", i), &p)
                        .px(px(7.))
                        .py(px(1.))
                        .when(busy, |b| b.opacity(0.4).cursor_default())
                        .when(!busy, |b| {
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.selected.remove(i);
                                cx.notify();
                            }))
                        })
                        .child("✕"),
                )
        }));
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .font_family(Palette::mono(cx))
                    .text_size(px(12.5))
                    .text_color(p.mut_)
                    .child(format!("{}.{}", self.target.db, self.target.table)),
            )
            .child(div().flex().flex_col().gap(px(3.)).child(label("Nome")).child(Input::new(&self.name)))
            .child(unique)
            .child(div().flex().flex_col().gap(px(3.)).child(label("Adicionar coluna")).child(picks))
            .child(div().flex().flex_col().gap(px(3.)).child(label("Ordem no índice")).child(chosen))
            .children(self.message.clone().map(|(error, text)| {
                div().text_size(px(13.)).text_color(if error { p.err } else { p.mut_ }).child(text)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_de_indices_com_crases_escapadas() {
        assert_eq!(show_index_sql("app", "pe`dido"), "SHOW INDEX FROM `pe``dido` FROM `app`;");
    }

    #[test]
    fn compara_o_sql_sem_ponto_e_virgula_nem_espaco() {
        assert_eq!(normalized("  SHOW INDEX FROM `t` FROM `d` ;\n"), "SHOW INDEX FROM `t` FROM `d`");
        assert_eq!(normalized("SHOW INDEX FROM `t` FROM `d`"), "SHOW INDEX FROM `t` FROM `d`");
    }
}
