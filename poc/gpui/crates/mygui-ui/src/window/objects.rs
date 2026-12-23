//! Objetos do banco na lateral (#35): a definição (`SHOW CREATE`) numa aba nova, sem executar.
//! O texto vai para o editor como `editor_text` o monta; quem executa é o usuário.
use gpui_kit::{AppContext as _, Context, Entity, Window};
use mygui_db::objects::{ObjectKind, editor_text};
use mygui_db::{ConnInfo, DbResult, Session};

use super::MainWindow;
use super::sidebar::Group;
use crate::connection::Connection;

/// `SHOW CREATE` do objeto, numa conexão própria, já no formato do editor.
fn ler_definicao(info: &ConnInfo, db: &str, kind: ObjectKind, name: &str) -> DbResult<String> {
    let definicao = Session::connect(info)?.object_definition(db, kind, name)?;
    Ok(editor_text(kind, &definicao))
}

/// A definição lida ainda cabe na conexão atual? Não, se ela caiu, ou trocou de servidor ou de
/// banco desde o clique. Um ⟳ não conta: a conexão e o banco continuam os mesmos.
fn ainda_cabe(lida: &ConnInfo, db: &str, atual: &ConnInfo, db_atual: &str, desconectada: bool) -> bool {
    !desconectada && lida == atual && db == db_atual
}

impl MainWindow {
    /// Clique num objeto ou em "Ver DDL": lê a definição em segundo plano e, ao terminar, abre uma
    /// aba nova na mesma conexão e banco, com o texto no editor. Não executa nada. Um clique novo
    /// substitui a leitura pendente.
    pub(super) fn open_definition(
        &mut self,
        conn: &Entity<Connection>,
        kind: ObjectKind,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (info, db) = {
            let c = conn.read(cx);
            (c.info.clone(), c.schema.db.clone())
        };
        if db.is_empty() {
            let tab = self.active_tab().clone();
            tab.update(cx, |t, cx| t.toast("Escolha um banco para ver a definição", window, cx));
            return;
        }
        let name = name.to_string();
        let (conn, read_db) = (conn.clone(), db.clone());
        let read_info = info.clone();
        let work = cx.background_spawn(async move { ler_definicao(&read_info, &db, kind, &name) });
        self._definition = cx.spawn_in(window, async move |this, cx| {
            let lido = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                this.concluir_definicao(&conn, &info, &read_db, lido, window, cx);
            });
        });
    }

    /// Conclui a leitura de uma definição. Abre a aba na conexão do clique, se ela ainda é a mesma
    /// (`info` e `db` do clique). Se a leitura falhou, ou a conexão mudou, a aba ativa recebe o
    /// motivo como recado e nada abre.
    pub(super) fn concluir_definicao(
        &mut self,
        conn: &Entity<Connection>,
        info: &ConnInfo,
        db: &str,
        lido: DbResult<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.active_tab().clone();
        let texto = match lido {
            Ok(texto) => texto,
            Err(e) => {
                tab.update(cx, |t, cx| t.toast(format!("Não abriu a definição: {e}"), window, cx));
                return;
            }
        };
        let c = conn.read(cx);
        if !ainda_cabe(info, db, &c.info, &c.schema.db, c.is_disconnected()) {
            tab.update(cx, |t, cx| {
                t.toast("A conexão mudou enquanto a definição era lida. Clique de novo.", window, cx)
            });
            return;
        }
        _ = self.open_tab(&texto, conn.clone(), window, cx);
    }

    /// Recolhe ou abre um grupo de objetos da lateral.
    pub(super) fn toggle_group(&mut self, group: Group, cx: &mut Context<Self>) {
        if !self.collapsed_groups.remove(&group) {
            self.collapsed_groups.insert(group);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{Bounds, TestAppContext, WindowBounds, WindowOptions, point, px, size};
    use mygui_db::{DbError, SavedConnection};

    use super::super::Home;
    use super::*;

    fn info(db: &str) -> ConnInfo {
        ConnInfo::from_url(&format!("mysql://test@127.0.0.1:1/{db}")).unwrap()
    }

    #[test]
    fn definicao_so_cabe_na_mesma_conexao_e_banco() {
        let a = info("app");
        let b = info("outro");
        assert!(ainda_cabe(&a, "app", &a, "app", false));
        // troca de banco ou de servidor no meio da leitura invalida a definição
        assert!(!ainda_cabe(&a, "app", &a, "outro", false));
        assert!(!ainda_cabe(&a, "app", &b, "app", false));
        assert!(!ainda_cabe(&a, "app", &a, "app", true));
    }

    /// A definição abre numa aba nova da conexão do clique, com o texto de `editor_text` e sem
    /// executar. Com a conexão mudada, ou com a leitura falhada, nada abre.
    #[gpui_kit::test]
    fn definicao_abre_na_conexao_do_clique_e_so_quando_ela_ainda_e_a_mesma(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info_a = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_a").unwrap();
                let info_b = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_b").unwrap();
                let saved = vec![
                    SavedConnection { alias: "a".into(), info: info_a.clone() },
                    SavedConnection { alias: "b".into(), info: info_b },
                ];
                let home = Home { alias: Some("a".into()), info: info_a };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "SELECT 1", window, cx))
            })
            .unwrap()
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |win, cx| {
                // a aba ativa passa a ser a de "b"; a aba 0 é a de "a", que recebe a definição
                win.choose_alias("b", window, cx);
                assert_eq!(win.tabs.itens().len(), 2);
                let conn_a = win.tabs.itens()[0].read(cx).connection().clone();
                conn_a.update(cx, |c, _| Arc::make_mut(&mut c.schema).db = "db_a".into());
                let info_a = (*conn_a.read(cx).info).clone();
                let texto = editor_text(ObjectKind::Table, "CREATE TABLE `t` (`id` int)");

                // leitura concluída com a conexão e o banco do clique: a aba nova está em "a"
                win.concluir_definicao(&conn_a, &info_a, "db_a", Ok(texto.clone()), window, cx);
                assert_eq!(win.tabs.itens().len(), 3);
                let nova = win.tabs.itens()[2].read(cx);
                assert_eq!(nova.connection().read(cx).alias.as_deref(), Some("a"));
                assert_eq!(nova.editor.read(cx).value(), texto.as_str());
                assert!(!nova.is_running());

                // banco trocado no meio da leitura: nada abre
                win.concluir_definicao(&conn_a, &info_a, "db_outro", Ok(texto.clone()), window, cx);
                assert_eq!(win.tabs.itens().len(), 3);

                // dados de conexão trocados no meio da leitura: nada abre
                let outra = ConnInfo::from_url("mysql://test@127.0.0.1:1/db_c").unwrap();
                win.concluir_definicao(&conn_a, &outra, "db_a", Ok(texto), window, cx);
                assert_eq!(win.tabs.itens().len(), 3);

                // leitura que falhou (ex.: sem permissão): só o recado, nenhuma aba
                let sem_permissao = DbError::Edit("Sem permissão para ver a definição da procedure p.".into());
                win.concluir_definicao(&conn_a, &info_a, "db_a", Err(sem_permissao), window, cx);
                assert_eq!(win.tabs.itens().len(), 3);
            });
        })
        .unwrap();
    }
}
