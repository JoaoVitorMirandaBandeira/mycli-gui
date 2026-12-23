use gpui_kit::{App, AppContext as _, Context, Entity, EntityId, Focusable as _, Subscription, Window};

use super::MainWindow;
use crate::{
    connection::Connection,
    er_view::{ErEvent, ErView},
};

pub(super) struct OpenMap {
    pub view: Entity<ErView>,
    tab: EntityId,
    connection: Entity<Connection>,
    db: String,
    _subs: Vec<Subscription>,
}

impl MainWindow {
    /// Revela o editor e informa se este acionamento apenas fechou o mapa.
    pub(super) fn revelar_aba(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.map.take().is_none() {
            return false;
        }
        window.focus(&self.active_tab().read(cx).editor.focus_handle(cx), cx);
        cx.notify();
        true
    }

    pub(super) fn executar_aba(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        executar: impl FnOnce(&mut crate::tab::Tab, &mut Window, &mut Context<crate::tab::Tab>),
    ) {
        if !self.revelar_aba(window, cx) {
            self.active_tab().update(cx, |t, cx| executar(t, window, cx));
        }
    }

    fn map_matches(&self, cx: &App) -> bool {
        self.map.as_ref().is_some_and(|m| {
            self.active_tab().entity_id() == m.tab
                && self.active_connection(cx) == m.connection
                && m.connection.read(cx).info.db.as_deref() == Some(m.db.as_str())
        })
    }

    pub(super) fn check_map(&mut self, cx: &App) {
        if !self.map_matches(cx) {
            self.map = None;
        }
    }

    pub fn open_er_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connection = self.active_connection(cx);
        let info = connection.read(cx).info.clone();
        let Some(db) = info.db.clone().filter(|db| !db.is_empty()) else {
            self.active_tab().update(cx, |t, cx| t.toast("Escolha um banco para abrir o mapa", window, cx));
            return;
        };
        let view = cx.new(|cx| ErView::new(info, db.clone(), window, cx));
        view.update(cx, |v, cx| v.carregar(cx));
        view.focus_handle(cx).focus(window, cx);
        let observe = cx.observe(&view, |_, _, cx| cx.notify());
        let events = cx.subscribe_in(&view, window, |w, _, event, window, cx| {
            if !w.map_matches(cx) {
                w.map = None;
                cx.notify();
                return;
            }
            match event {
                ErEvent::Close => {
                    w.map = None;
                    window.focus(&w.active_tab().read(cx).editor.focus_handle(cx), cx);
                }
                ErEvent::Sql(sql) => {
                    if let Some(map) = w.map.take() {
                        w.open_tab(sql, map.connection, window, cx);
                    }
                }
            }
            cx.notify();
        });
        self.map =
            Some(OpenMap { view, tab: self.active_tab().entity_id(), connection, db, _subs: vec![observe, events] });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, WindowOptions};

    #[gpui_kit::test]
    fn paleta_revela_aba_antes_de_altera_la_e_preserva_mapa_em_comando_global(cx: &mut TestAppContext) {
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap();
                cx.new(|cx| {
                    MainWindow::for_test(
                        super::super::Home { alias: None, info },
                        vec![],
                        false,
                        "select 1",
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                let connection = w.active_connection(cx);
                let info = connection.read(cx).info.clone();
                let map = cx.new(|cx| ErView::new(info, "sintetico".into(), window, cx));
                w.map = Some(OpenMap {
                    view: map,
                    tab: w.active_tab().entity_id(),
                    connection,
                    db: "sintetico".into(),
                    _subs: vec![],
                });
                let run = |name: &str| super::super::commands::COMMANDS.iter().find(|c| c.0 == name).unwrap().2;
                run("Mostrar ou ocultar barra lateral")(w, window, cx);
                assert!(w.map.is_some());
                run("Formatar SQL")(w, window, cx);
                assert!(w.map.is_none());
                assert!(w.active_tab().read(cx).editor.read(cx).value().contains("SELECT"));
            })
        })
        .unwrap();
    }
    #[gpui_kit::test]
    fn executar_revela_aba_no_primeiro_acionamento(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        for (tecla, busca) in [
            (None, false),
            (Some(secondary!("enter")), false),
            (Some("f5"), false),
            (Some(secondary!("e")), false),
            (Some(secondary!("shift-enter")), false),
            (Some("Executar consulta"), false),
            (Some("Explicar plano de execução"), false),
            (Some("Executar script inteiro"), false),
            (Some(secondary!("enter")), true),
            (Some("f5"), true),
            (Some(secondary!("e")), true),
            (Some(secondary!("shift-enter")), true),
        ] {
            let (handle, view) = cx.update(|cx| {
                gpui_kit::init(cx);
                crate::init(cx);
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let info = mygui_db::ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap();
                    cx.new(|cx| {
                        MainWindow::for_test(
                            super::super::Home { alias: None, info },
                            vec![],
                            false,
                            "select 1",
                            window,
                            cx,
                        )
                    })
                })
                .unwrap()
            });
            cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                view.update(cx, |w, cx| {
                    let connection = w.active_connection(cx);
                    let info = connection.read(cx).info.clone();
                    let map = cx.new(|cx| ErView::new(info, "sintetico".into(), window, cx));
                    map.focus_handle(cx).focus(window, cx);
                    w.map = Some(OpenMap {
                        view: map,
                        tab: w.active_tab().entity_id(),
                        connection,
                        db: "sintetico".into(),
                        _subs: vec![],
                    });
                    cx.notify();
                });
                window.render_frame(cx);
                if busca {
                    window.click("input-state", cx);
                }
                for executou in [false, true] {
                    if let Some(tecla) = tecla {
                        if let Some(comando) = super::super::commands::COMMANDS.iter().find(|c| c.0 == tecla) {
                            view.update(cx, |w, cx| comando.2(w, window, cx));
                        } else {
                            window.press(tecla, cx);
                        }
                    } else {
                        window.click("run", cx);
                    }
                    let w = view.read(cx);
                    assert!(w.map.is_none(), "{tecla:?}");
                    assert_eq!(w.active_tab().read(cx).is_running(), executou, "{tecla:?}");
                    assert!(w.active_tab().read(cx).editor.focus_handle(cx).is_focused(window));
                }
            })
            .unwrap();
        }
    }
}
