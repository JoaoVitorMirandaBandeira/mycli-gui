use gpui_kit::{App, AppContext as _, Context, Entity, EntityId, Focusable as _, Subscription, Window};
use mygui_db::ConnInfo;

use super::{MainWindow, password::identity};
use crate::{
    connection::Connection,
    er_view::{ErEvent, ErView},
};

/// Servidor, túnel e banco de um mapa. A senha fica de fora: digitá-la não fecha o mapa.
#[derive(PartialEq, Eq)]
struct Alvo {
    servidor: String,
    tunel: Option<String>,
    banco: Option<String>,
}

impl Alvo {
    fn de(info: &ConnInfo) -> Self {
        Self { servidor: identity(info), tunel: info.ssh_host.clone(), banco: info.db.clone() }
    }
}

pub(super) struct OpenMap {
    pub view: Entity<ErView>,
    pub(super) tab: EntityId,
    connection: Entity<Connection>,
    /// O alvo na abertura: se a conexão passar a apontar para outro, o mapa fecha (as tabelas são
    /// do servidor antigo, e o SQL gerado iria para o novo).
    alvo: Alvo,
    _subs: Vec<Subscription>,
}

impl MainWindow {
    /// Mostra o editor da aba ativa: fecha o mapa, o painel do servidor e "Comparar schemas", que cobrem
    /// a aba, e devolve o foco ao editor. Informa se este acionamento apenas fechou algum deles (a ação
    /// não segue).
    pub(crate) fn revelar_aba(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let painel = self.server_panel.is_some();
        self.close_server_panel(cx);
        let comparacao = self.fechar_comparacao(cx);
        if self.map.take().is_none() && !painel && !comparacao {
            return false;
        }
        self.focar_aba_ativa(window, cx);
        cx.notify();
        true
    }

    pub(super) fn executar_aba(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        executar: impl FnOnce(&mut crate::tab::Tab, &mut Window, &mut Context<crate::tab::Tab>),
    ) {
        // com o editor de tabela cobrindo a aba ativa, nenhuma consulta dela roda (F5, Ctrl+Enter...)
        if self.editor_na_aba_ativa() {
            return;
        }
        if !self.revelar_aba(window, cx) {
            self.active_tab().update(cx, |t, cx| executar(t, window, cx));
        }
    }

    fn map_matches(&self, cx: &App) -> bool {
        self.map.as_ref().is_some_and(|m| {
            self.active_tab().entity_id() == m.tab
                && self.active_connection(cx) == m.connection
                && Alvo::de(&m.connection.read(cx).info) == m.alvo
        })
    }

    pub(super) fn check_map(&mut self, cx: &App) {
        if !self.map_matches(cx) {
            self.map = None;
        }
    }

    pub fn open_er_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // a tela do editor de tabela cobre a aba: o mapa não abre por baixo dela (nem a tira do rascunho)
        if self.editor_na_aba_ativa() {
            self.avisar_editor("Feche o editor de tabela antes de abrir o mapa do banco.", cx);
            return;
        }
        // a comparação cobre o editor como o mapa: não ficam as duas telas juntas
        self.fechar_comparacao(cx);
        let connection = self.active_connection(cx);
        let info = connection.read(cx).info.clone();
        let Some(db) = info.db.clone().filter(|db| !db.is_empty()) else {
            self.active_tab().update(cx, |t, cx| t.toast("Escolha um banco para abrir o mapa", window, cx));
            return;
        };
        // o mapa cobre a aba como o painel: não os deixa abertos um sobre o outro
        self.close_server_panel(cx);
        let view = cx.new(|cx| ErView::new(connection.clone(), db, window, cx));
        view.update(cx, |v, cx| v.carregar(cx));
        view.focus_handle(cx).focus(window, cx);
        let observe = cx.observe(&view, |_, _, cx| cx.notify());
        let events = cx.subscribe_in(&view, window, |w, _, event, window, cx| {
            if !w.map_matches(cx) {
                w.revelar_aba(window, cx);
                cx.notify();
                return;
            }
            match event {
                ErEvent::Close => {
                    w.revelar_aba(window, cx);
                }
                ErEvent::Sql(sql) => {
                    if let Some(map) = w.map.take() {
                        w.open_tab(sql, map.connection, window, cx);
                    }
                }
            }
            cx.notify();
        });
        // a conexão trocou de servidor, túnel ou banco (edição da conexão salva): o mapa sai já
        let watch = cx.observe_in(&connection, window, |w, _, window, cx| {
            if !w.map_matches(cx) {
                w.revelar_aba(window, cx);
            }
        });
        self.map = Some(OpenMap {
            view,
            tab: self.active_tab().entity_id(),
            alvo: Alvo::de(&info),
            connection,
            _subs: vec![observe, events, watch],
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, WindowOptions};
    use std::sync::Arc;

    /// Janela de teste com uma conexão sem senha, no banco `sintetico` (`127.0.0.1:1` recusa na hora).
    fn janela(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        janela_com(cx, "mysql://test@127.0.0.1:1/sintetico")
    }

    /// Espera a leitura do mapa terminar. Ela roda em thread real, que o `run_until_parked` não espera.
    fn esperar_leitura(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle, view: &Entity<MainWindow>) {
        for _ in 0..500 {
            cx.run_until_parked();
            let lendo = cx
                .update_window(handle, |_, _, cx| view.read(cx).map.as_ref().is_some_and(|m| m.view.read(cx).lendo()))
                .unwrap();
            if !lendo {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("a leitura do mapa não terminou a tempo");
    }

    /// Como `janela`, com a conexão da `url`. Sem senha, a janela abre o pedido de senha, que toma o foco.
    fn janela_com(cx: &mut TestAppContext, url: &str) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = ConnInfo::from_url(url).unwrap();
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
        })
    }

    #[gpui_kit::test]
    fn paleta_revela_aba_antes_de_altera_la_e_preserva_mapa_em_comando_global(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.open_er_map(window, cx);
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
            let (handle, view) = janela(cx);
            cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                view.update(cx, |w, cx| w.open_er_map(window, cx));
                window.render_frame(cx);
                if busca {
                    window.click("input-state", cx);
                }
            })
            .unwrap();
            for executou in [false, true] {
                cx.update_window(handle, |_, window, cx| {
                    if let Some(tecla) = tecla {
                        if let Some(comando) = super::super::commands::COMMANDS.iter().find(|c| c.0 == tecla) {
                            view.update(cx, |w, cx| comando.2(w, window, cx));
                        } else {
                            window.press(tecla, cx);
                        }
                    } else {
                        window.click("run", cx);
                    }
                })
                .unwrap();
                // o revela do mapa e o Ctrl+Enter do editor (PressEnter) são eventos: entregues ao
                // terminar a janela, então confere-se aqui, depois dela
                cx.update_window(handle, |_, window, cx| {
                    let w = view.read(cx);
                    assert!(w.map.is_none(), "{tecla:?}");
                    assert!(w.active_tab().read(cx).editor.focus_handle(cx).is_focused(window));
                    assert_eq!(w.active_tab().read(cx).is_running(), executou, "{tecla:?}");
                })
                .unwrap();
            }
        }
    }

    /// Quantas instruções a janela já mandou ao servidor: o histórico cresce a cada execução.
    fn execucoes(view: &Entity<MainWindow>, cx: &App) -> usize {
        view.read(cx).hist.len()
    }

    #[gpui_kit::test]
    fn atalhos_de_execucao_no_filtro_da_lateral_nao_executam(cx: &mut TestAppContext) {
        for com_mapa in [false, true] {
            let (handle, view) = janela(cx);
            cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                view.update(cx, |w, cx| {
                    if com_mapa {
                        w.open_er_map(window, cx);
                    }
                    w.filter.focus_handle(cx).focus(window, cx);
                });
                window.render_frame(cx);
                for tecla in ["f5", secondary!("e"), secondary!("enter"), secondary!("shift-enter")] {
                    window.press(tecla, cx);
                }
            })
            .unwrap();
            cx.run_until_parked();
            cx.read(|cx| {
                assert_eq!(view.read(cx).map.is_some(), com_mapa, "com_mapa={com_mapa}");
                assert_eq!(execucoes(&view, cx), 0, "com_mapa={com_mapa}");
            });
            // controle: com o editor focado, F5 executa; assim o teste acima não passa por falta de tecla
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |w, cx| {
                    w.revelar_aba(window, cx);
                    w.active_tab().read(cx).editor.focus_handle(cx).focus(window, cx);
                });
                window.press("f5", cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.read(|cx| assert_eq!(execucoes(&view, cx), 1, "com_mapa={com_mapa}"));
        }
    }

    #[gpui_kit::test]
    fn ctrl_enter_na_busca_com_texto_revela_sem_executar(cx: &mut TestAppContext) {
        // com senha na URL, a janela não abre o pedido de senha (que tomaria o foco da busca)
        let (handle, view) = janela_com(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| w.open_er_map(window, cx));
            window.render_frame(cx);
            window.click("input-state", cx);
            for letra in ["o", "u", "t", "r", "a"] {
                window.press(letra, cx);
            }
        })
        .unwrap();
        esperar_leitura(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let mapa = view.read(cx).map.as_ref().unwrap().view.clone();
            assert_eq!(mapa.read(cx).texto_da_busca(cx), "outra");
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press(secondary!("enter"), cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            let w = view.read(cx);
            assert!(w.map.is_none());
            assert_eq!(execucoes(&view, cx), 0);
            assert!(w.active_tab().read(cx).editor.focus_handle(cx).is_focused(window));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn tentar_de_novo_le_a_conexao_atual_com_a_senha(cx: &mut TestAppContext) {
        // com senha na URL, o pedido de senha não cobre o mapa: a senha nova entra depois, pelo mesmo caminho
        let (handle, view) = janela_com(cx, "mysql://test:senha-antiga@127.0.0.1:1/sintetico");
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| w.open_er_map(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        // a leitura falha (a porta 1 recusa) e o mapa mostra "Tentar de novo"
        esperar_leitura(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            let conn = view.read(cx).active_connection(cx);
            let info = conn.read(cx).info.clone();
            let com_senha = ConnInfo { password: Some("senha-sintetica".into()), ..(*info).clone() };
            conn.update(cx, |c, cx| c.set_info(com_senha, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("er-retry", cx);
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            let mapa = w.map.as_ref().unwrap().view.clone();
            let atual = w.active_connection(cx).read(cx).info.clone();
            let usado = mapa.read(cx).ultimo_info().unwrap();
            assert!(Arc::ptr_eq(&usado, &atual));
            assert_eq!(usado.password.as_deref(), Some("senha-sintetica"));
        });
    }

    #[gpui_kit::test]
    fn ctrl_w_com_mapa_fecha_so_o_mapa(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| {
                w.new_tab("", window, cx);
                w.open_er_map(window, cx);
            });
            window.render_frame(cx);
            window.press(secondary!("w"), cx);
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(w.map.is_none());
            assert_eq!(w.tabs.itens().len(), 2);
        });
        cx.update_window(handle, |_, window, cx| window.press(secondary!("w"), cx)).unwrap();
        cx.read(|cx| assert_eq!(view.read(cx).tabs.itens().len(), 1));
    }

    #[gpui_kit::test]
    fn x_de_outra_aba_nao_fecha_o_mapa(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.new_tab("", window, cx);
                w.open_er_map(window, cx);
                w.close(0, window, cx);
            });
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(w.map.is_some());
            assert_eq!(w.tabs.itens().len(), 1);
        });
    }

    #[gpui_kit::test]
    fn x_da_unica_aba_com_mapa_fecha_tudo_sem_panico(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.open_er_map(window, cx);
                w.close(0, window, cx);
            });
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(w.map.is_none());
            assert_eq!(w.tabs.itens().len(), 1);
        });
    }

    #[gpui_kit::test]
    fn senha_mantem_o_mapa_e_outro_servidor_fecha(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| w.open_er_map(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        // digitar a senha: a identidade (servidor, túnel, banco) é a mesma, então o mapa segue
        cx.update_window(handle, |_, _, cx| {
            let conn = view.read(cx).active_connection(cx);
            let info = conn.read(cx).info.clone();
            let com_senha = ConnInfo { password: Some("senha-sintetica".into()), ..(*info).clone() };
            conn.update(cx, |c, cx| c.set_info(com_senha, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| assert!(view.read(cx).map.is_some()));
        // outro servidor: o mapa sai antes de qualquer SQL ir para ele
        cx.update_window(handle, |_, _, cx| {
            let conn = view.read(cx).active_connection(cx);
            let info = conn.read(cx).info.clone();
            let outro = ConnInfo { host: "127.0.0.2".into(), ..(*info).clone() };
            conn.update(cx, |c, cx| c.set_info(outro, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| assert!(view.read(cx).map.is_none()));
    }
}
