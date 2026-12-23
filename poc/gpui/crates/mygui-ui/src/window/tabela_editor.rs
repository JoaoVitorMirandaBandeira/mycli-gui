//! Editor de tabela (#35) na janela. A tela ocupa a aba de onde foi aberta, como o mapa do banco
//! (`er_map`), e só aparece enquanto essa aba é a ativa: em outra aba, a aba normal fica visível e
//! o rascunho fica guardado. Aqui fica o que a janela precisa saber: abrir, fechar, gravar no
//! histórico o que rodou, abrir SQL numa aba nova, e não deixar a aba de origem fechar com a tela.
use std::rc::Rc;

use gpui_kit::{App, AppContext as _, Context, Entity, EntityId, Focusable as _, Subscription, Window};

use super::MainWindow;
use crate::connection::Connection;
use crate::table_editor::{Bloqueio, EditorEvent, TabelaEditor};

pub(super) struct OpenTableEditor {
    pub view: Entity<TabelaEditor>,
    /// A aba em que a tela foi aberta.
    pub(super) tab: EntityId,
    pub(super) connection: Entity<Connection>,
    _subs: Vec<Subscription>,
}

impl MainWindow {
    /// Abre o editor de `tabela` no banco da conexão ativa; `None` cria uma tabela nova.
    pub fn open_table_editor(&mut self, tabela: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        // um editor por janela; com o mapa aberto, a tela ficaria escondida atrás dele
        if self.editor_tabela.is_some() {
            self.active_tab().update(cx, |t, cx| {
                t.toast("Já há um editor de tabela aberto: feche-o antes de abrir outro.", window, cx)
            });
            return;
        }
        if self.map.is_some() {
            self.active_tab()
                .update(cx, |t, cx| t.toast("Feche o mapa do banco antes de abrir o editor de tabela.", window, cx));
            return;
        }
        let connection = self.active_connection(cx);
        let info = connection.read(cx).info.clone();
        let Some(db) = info.db.clone().filter(|db| !db.is_empty()) else {
            self.active_tab().update(cx, |t, cx| t.toast("Escolha um banco para editar a tabela", window, cx));
            return;
        };
        let tab = self.active_tab().clone();
        let tab_id = tab.entity_id();
        let weak = tab.downgrade();
        // a aplicação não roda com consulta ou transação aberta na aba de origem
        let bloqueio: Bloqueio = Rc::new(move |cx: &App| {
            let ocupada = weak.upgrade().is_some_and(|t| t.read(cx).has_managed_work());
            ocupada.then_some("A aba tem consulta ou transação em andamento: resolva-a antes de aplicar.")
        });
        let view =
            cx.new(|cx| TabelaEditor::new((*info).clone(), connection.clone(), db, tabela, bloqueio, window, cx));
        let events = cx.subscribe_in(&view, window, |w, _, event: &EditorEvent, window, cx| match event {
            EditorEvent::Fechar => {
                w.editor_tabela = None;
                window.focus(&w.active_tab().read(cx).editor.focus_handle(cx), cx);
                cx.notify();
            }
            EditorEvent::Sql(sql) => {
                if let Some(connection) = w.editor_tabela.as_ref().map(|e| e.connection.clone()) {
                    w.open_tab(sql, connection, window, cx);
                }
            }
            EditorEvent::Executou { sql, outcome, alias, db } => {
                w.record_history(sql.clone(), alias.clone(), db.clone(), cx);
                w.finish_history(sql, outcome.clone(), cx);
            }
        });
        let foco = view.read(cx).foco();
        window.focus(&foco, cx);
        self.editor_tabela = Some(OpenTableEditor { view, tab: tab_id, connection, _subs: vec![events] });
        cx.notify();
    }

    /// A tela está aberta e a aba de origem é a ativa: só então ela cobre a aba e segura o teclado.
    pub(super) fn editor_na_aba_ativa(&self) -> bool {
        self.editor_tabela.as_ref().is_some_and(|e| e.tab == self.active_tab().entity_id())
    }

    /// Pede o fechamento da tela (com confirmação se houver rascunho). Usado por Ctrl+W, pelo
    /// fechamento da aba de origem e pelo X da janela.
    pub(super) fn pedir_fechar_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.editor_tabela.as_ref().map(|e| e.view.clone()) {
            view.update(cx, |v, cx| v.pedir_fechar(window, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, WindowOptions};
    use mygui_db::{ConnInfo, LeituraTabela};

    use crate::table_editor::testes::{coluna, tabela};

    /// Janela de teste numa conexão sem senha, no banco `sintetico` (`127.0.0.1:1` recusa na hora).
    fn janela(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap();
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

    /// Tabela `pedido` com as colunas dadas, como `ler_tabela` devolveria.
    fn pedido(colunas: &[(&str, &str)]) -> LeituraTabela {
        let cols = colunas.iter().map(|(n, t)| coluna(n, t)).collect();
        LeituraTabela { tabela: tabela("pedido", cols), avisos: vec![], gatilhos: vec![] }
    }

    /// Abre o editor da aba ativa e devolve a tela.
    fn abrir(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        view: &Entity<MainWindow>,
        tabela: Option<String>,
    ) -> Entity<TabelaEditor> {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_table_editor(tabela, window, cx));
        })
        .unwrap();
        cx.read(|cx| view.read(cx).editor_tabela.as_ref().unwrap().view.clone())
    }

    /// Roda `f` na tela, na janela. Cada passo é uma chamada própria: as observações dos campos
    /// só rodam quando a chamada de janela termina.
    fn na_tela(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        tela: &Entity<TabelaEditor>,
        f: impl FnOnce(&mut TabelaEditor, &mut Window, &mut Context<TabelaEditor>),
    ) {
        cx.update_window(handle, |_, window, cx| tela.update(cx, |t, cx| f(t, window, cx))).unwrap();
    }

    fn sql(cx: &mut TestAppContext, tela: &Entity<TabelaEditor>) -> String {
        cx.read(|cx| tela.read(cx).teste_sql())
    }

    fn motivo(cx: &mut TestAppContext, tela: &Entity<TabelaEditor>) -> Option<String> {
        cx.read(|cx| tela.read(cx).teste_motivo(cx))
    }

    /// Com a tela aberta, F5 (o caminho de `run_active`) não fecha a tela nem roda a consulta de baixo.
    #[gpui_kit::test]
    fn f5_com_a_tela_aberta_nao_executa_a_aba_de_baixo(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.open_table_editor(None, window, cx);
                assert!(w.editor_tabela.is_some());
                w.run_active(window, cx);
                assert!(w.editor_tabela.is_some(), "F5 não deve fechar a tela");
                assert!(!w.active_tab().read(cx).is_running(), "F5 não deve executar a aba de baixo");
            })
        })
        .unwrap();
    }

    /// Ctrl+W com a tela aberta fecha a tela (sem rascunho), e a aba de origem continua.
    #[gpui_kit::test]
    fn ctrl_w_com_a_tela_aberta_fecha_a_tela_e_nao_a_aba(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        abrir(cx, handle, &view, None);
        let aba = cx.read(|cx| view.read(cx).active_tab().entity_id());
        cx.update_window(handle, |_, window, cx| view.update(cx, |w, cx| w.close_ativa(window, cx))).unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(w.editor_tabela.is_none());
            assert_eq!(w.active_tab().entity_id(), aba);
            assert_eq!(w.tabs.itens().len(), 1);
        });
    }

    /// Criar: digitar o nome e uma coluna válida gera o `CREATE TABLE` com o nome digitado.
    #[gpui_kit::test]
    fn criar_tabela_gera_create_com_o_nome_digitado(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, None);
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(None, window, cx);
            t.teste_adicionar_coluna(window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_digitar_nome("clientes", window, cx);
            t.teste_digitar_coluna_nome("id", window, cx);
            t.teste_digitar_coluna_tipo("int", window, cx);
        });
        let sql_criar = sql(cx, &tela);
        assert!(sql_criar.contains("CREATE TABLE `clientes`"), "sql: {sql_criar}");
        assert!(sql_criar.contains("`id`"), "sql: {sql_criar}");
    }

    /// Renomear uma coluna pelo campo de texto aparece no SQL.
    #[gpui_kit::test]
    fn renomear_coluna_pelo_campo_aparece_no_sql(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        let texto = sql(cx, &tela);
        assert!(texto.contains("`valor`") && texto.contains("`total`"), "sql: {texto}");
    }

    /// Nome de coluna vazio bloqueia a aplicação e o motivo aparece.
    #[gpui_kit::test]
    fn validacao_bloqueia_a_aplicacao(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("", window, cx));
        let m = motivo(cx, &tela);
        assert!(m.as_deref().is_some_and(|t| t.contains("corrija")), "motivo: {m:?}");
    }

    /// Conexão somente leitura recusa a aplicação; o SQL continua disponível para copiar.
    #[gpui_kit::test]
    fn somente_leitura_recusa_aplicar_e_mantem_o_sql(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
            t.teste_somente_leitura(true, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        let m = motivo(cx, &tela);
        assert!(m.as_deref().is_some_and(|t| t.contains("somente leitura")), "motivo: {m:?}");
        assert!(sql(cx, &tela).contains("`valor`"));
    }

    /// Remover uma coluna que apaga dados: "Aplicar…" abre a confirmação de perda, e só o clique
    /// seguinte abre o SQL; nada começa a rodar em nenhum dos dois passos.
    #[gpui_kit::test]
    fn remover_coluna_pede_confirmacao_de_perda_antes_do_sql(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int"), ("cliente", "int")])), window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_remover_coluna(1, window, cx));
        assert!(cx.read(|cx| tela.read(cx).teste_perde_dados()), "remover coluna tem que marcar perda");

        cx.update_window(handle, |_, window, cx| {
            tela.update(cx, |t, cx| t.teste_pedir_aplicacao(window, cx));
            assert!(window.has_active_dialog(cx), "a perda precisa de confirmação própria");
        })
        .unwrap();
        assert!(!cx.read(|cx| tela.read(cx).aplicando()), "nada aplicado antes da confirmação de perda");

        cx.update_window(handle, |_, window, cx| {
            tela.update(cx, |t, cx| t.teste_confirmar_sql(window, cx));
            assert!(window.has_active_dialog(cx), "o SQL precisa ser confirmado");
        })
        .unwrap();
        assert!(!cx.read(|cx| tela.read(cx).aplicando()), "abrir o SQL não aplica");
        assert!(sql(cx, &tela).contains("DROP COLUMN"), "sql: {}", sql(cx, &tela));
    }

    /// Tabela mudada por fora: nada roda, o rascunho fica na tela, Recarregar é oferecido e,
    /// ao ser pedido, pede confirmação antes de descartar o rascunho.
    #[gpui_kit::test]
    fn tabela_mudada_por_fora_mantem_rascunho_e_recarregar_pede_confirmacao(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        assert!(cx.read(|cx| tela.read(cx).sujo()), "o rascunho precisa estar sujo antes");

        let atual = Some(pedido(&[("total", "int"), ("extra", "int")]));
        cx.update_window(handle, |_, window, cx| {
            tela.update(cx, |t, cx| t.teste_concluir_mudou(atual, window, cx));
        })
        .unwrap();
        cx.read(|cx| {
            let t = tela.read(cx);
            assert!(t.sujo(), "o rascunho continua na tela");
            assert!(t.teste_recarregar_oferecido(), "Recarregar tem que ser oferecido");
            assert!(!t.aplicando());
        });
        assert!(sql(cx, &tela).contains("`valor`"), "o rascunho não foi descartado sozinho");

        cx.update_window(handle, |_, window, cx| {
            tela.update(cx, |t, cx| t.teste_recarregar(window, cx));
            assert!(window.has_active_dialog(cx), "Recarregar com rascunho pede confirmação");
        })
        .unwrap();
        assert!(cx.read(|cx| tela.read(cx).sujo()), "sem confirmar, o rascunho continua");
    }

    /// Controle: com o foco no editor SQL da aba, F5 e Ctrl+Enter mandam a consulta ao servidor.
    /// Sem ele, o teste seguinte passaria só porque a tecla não chegou a lugar nenhum.
    #[gpui_kit::test]
    fn f5_e_ctrl_enter_sem_a_tela_executam_a_aba(cx: &mut TestAppContext) {
        for tecla in [secondary!("enter"), "f5"] {
            let (handle, view) = janela(cx);
            cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                view.update(cx, |w, cx| w.active_tab().read(cx).editor.focus_handle(cx).focus(window, cx));
                window.render_frame(cx);
                window.press(tecla, cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.read(|cx| assert_eq!(view.read(cx).hist.len(), 1, "o controle precisa executar: {tecla}"));
        }
    }

    /// F5 e Ctrl+Enter digitados com a tela aberta e focada não executam a aba de baixo.
    #[gpui_kit::test]
    fn f5_e_ctrl_enter_com_a_tela_aberta_nao_executam_a_aba(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, None);
        for tecla in [secondary!("enter"), "f5"] {
            cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                // a pessoa clica na tela: o foco vai para ela, não para o editor SQL da aba de baixo
                tela.read(cx).foco().focus(window, cx);
                assert!(tela.read(cx).foco().is_focused(window), "a tela precisa estar focada");
                window.render_frame(cx);
                window.press(tecla, cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
        cx.read(|cx| {
            assert_eq!(view.read(cx).hist.len(), 0, "a aba de baixo não pode executar");
            assert!(view.read(cx).editor_tabela.is_some(), "as teclas não fecham a tela");
        });
    }

    /// Esc sem rascunho fecha a tela.
    #[gpui_kit::test]
    fn esc_sem_rascunho_fecha_a_tela(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        abrir(cx, handle, &view, None);
        cx.simulate_keystrokes(handle, "escape");
        assert!(cx.read(|cx| view.read(cx).editor_tabela.is_none()));
    }

    /// Esc com rascunho não fecha a tela: pede confirmação antes.
    #[gpui_kit::test]
    fn esc_com_rascunho_pede_confirmacao_e_nao_fecha(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        cx.simulate_keystrokes(handle, "escape");
        assert!(cx.read(|cx| view.read(cx).editor_tabela.is_some()), "Esc com rascunho não pode fechar direto");
        cx.update_window(handle, |_, window, cx| {
            assert!(window.has_active_dialog(cx), "Esc com rascunho pede confirmação");
        })
        .unwrap();
    }
}
