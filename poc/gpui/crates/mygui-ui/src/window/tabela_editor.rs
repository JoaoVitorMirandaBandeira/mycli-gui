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
        // a comparação cobre a aba ativa: o aviso vai para o topo dela, que é o que a pessoa vê
        if self.comparacao_aberta() {
            self.avisar_comparacao("Feche a comparação de schemas antes de abrir o editor de tabela.", cx);
            return;
        }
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
        // o painel do servidor cobre a aba: a tela nova não abre por baixo dele
        self.close_server_panel(cx);
        // o foco é dado pela própria tela no primeiro desenho (`TabelaEditor::render`)
        self.editor_tabela = Some(OpenTableEditor { view, tab: tab_id, connection, _subs: vec![events] });
        cx.notify();
    }

    /// A tela está aberta e a aba de origem é a ativa: só então ela cobre a aba e segura o teclado.
    pub(super) fn editor_na_aba_ativa(&self) -> bool {
        self.editor_tabela.as_ref().is_some_and(|e| e.tab == self.active_tab().entity_id())
    }

    /// Recado de um pedido recusado, na própria tela do editor: ela cobre a aba, então o toast da aba
    /// não apareceria. Não faz nada se a tela não estiver aberta.
    pub(super) fn avisar_editor(&self, texto: &str, cx: &mut Context<Self>) {
        if let Some(view) = self.editor_tabela.as_ref().map(|e| e.view.clone()) {
            view.update(cx, |v, cx| v.avisar(texto, cx));
        }
    }

    /// O foco está dentro da tela do editor de tabela (ela pode estar coberta pelo painel do servidor).
    pub(super) fn foco_na_tela_do_editor(&self, window: &Window, cx: &App) -> bool {
        self.editor_tabela.as_ref().is_some_and(|e| e.view.read(cx).foco().contains_focused(window, cx))
    }

    /// Dá o foco a quem a aba ativa mostra: a tela do editor, se ela cobre a aba; senão o editor SQL.
    pub(super) fn focar_aba_ativa(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor_na_aba_ativa()
            && let Some(editor) = &self.editor_tabela
        {
            let foco = editor.view.read(cx).foco();
            window.focus(&foco, cx);
            return;
        }
        window.focus(&self.active_tab().read(cx).editor.focus_handle(cx), cx);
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
    use gpui_kit::{
        Bounds, ClipboardItem, Modifiers, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point, px,
        size,
    };
    use mygui_core::table_edit::{Item, Sobra};
    use mygui_db::{ConnInfo, LeituraTabela};

    use crate::table_editor::testes::{coluna, indice, tabela};

    /// Janela de teste numa conexão sem senha, no banco `sintetico` (`127.0.0.1:1` recusa na hora).
    fn janela(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        janela_com(cx, "mysql://test@127.0.0.1:1/sintetico", WindowOptions::default())
    }

    /// Como `janela`, mas com senha sintética na URL. Sem ela a janela abre o pedido de senha, que
    /// toma o foco: Tab, paleta e digitação não chegariam à tela.
    fn janela_com_senha(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        janela_com(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico", WindowOptions::default())
    }

    /// Janela de teste com a conexão de `url` e o tamanho de `options`.
    fn janela_com(
        cx: &mut TestAppContext,
        url: &str,
        options: WindowOptions,
    ) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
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

    /// Tabela `pedido` com as colunas dadas, como `ler_tabela` devolveria.
    fn pedido(colunas: &[(&str, &str)]) -> LeituraTabela {
        let cols = colunas.iter().map(|(n, t)| coluna(n, t)).collect();
        LeituraTabela { tabela: tabela("pedido", cols), avisos: vec![], gatilhos: vec![], sobras: Some(vec![]) }
    }

    /// Abre o editor da aba ativa, desenha a janela (como a pessoa vê logo depois) e devolve a tela.
    fn abrir(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        view: &Entity<MainWindow>,
        tabela: Option<String>,
    ) -> Entity<TabelaEditor> {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_table_editor(tabela, window, cx));
            window.render_frame(cx);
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

    /// Ao abrir, o foco já está na tela: a pessoa digita ou usa Tab sem clicar antes.
    #[gpui_kit::test]
    fn foco_entra_na_tela_ao_abrir(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, None);
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            window.render_frame(cx);
            assert!(tela.read(cx).foco().is_focused(window), "o foco precisa estar na tela logo ao abrir");
        })
        .unwrap();
    }

    /// Abre o editor em Produção com uma coluna renomeada (sem perda de dados) e a confirmação do
    /// SQL aberta, desenhada. Devolve o contexto visual para clicar nos elementos do diálogo.
    fn confirmacao_de_producao(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        tela: &Entity<TabelaEditor>,
    ) -> VisualTestContext {
        na_tela(cx, handle, tela, |t, window, cx| {
            t.teste_producao(cx);
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| {
            window.activate_window();
            tela.update(cx, |t, cx| t.teste_confirmar_sql(window, cx));
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(window.has_active_dialog(cx), "a confirmação abre");
            window.render_frame(cx);
        });
        vcx
    }

    /// Produção, nome digitado errado: a mensagem aparece dentro do diálogo, que continua aberto, e
    /// nada é executado.
    #[gpui_kit::test]
    fn producao_nome_errado_mostra_o_erro_no_dialogo_e_nao_executa(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        let mut vcx = confirmacao_de_producao(cx, handle, &tela);
        let campo = vcx.debug_bounds("sql-nome").expect("campo do nome na confirmação");
        vcx.simulate_click(campo.center(), Modifiers::default());
        vcx.simulate_input("outra");
        let executar = vcx.debug_bounds("sql-executar").expect("botão Executar na confirmação");
        vcx.simulate_click(executar.center(), Modifiers::default());

        assert!(vcx.debug_bounds("sql-erro").is_some(), "a mensagem aparece dentro do diálogo");
        vcx.update(|window, cx| {
            assert!(window.has_active_dialog(cx), "o diálogo continua aberto");
            assert!(!tela.read(cx).aplicando(), "nome errado não executa");
            let erro = tela.read(cx).teste_erro_confirmacao(cx);
            assert!(erro.as_deref().is_some_and(|m| m.contains("`pedido`")), "erro: {erro:?}");
        });
    }

    /// Produção, nome certo: o diálogo fecha e a aplicação começa.
    #[gpui_kit::test]
    fn producao_nome_certo_executa(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        let mut vcx = confirmacao_de_producao(cx, handle, &tela);
        let campo = vcx.debug_bounds("sql-nome").expect("campo do nome na confirmação");
        vcx.simulate_click(campo.center(), Modifiers::default());
        vcx.simulate_input("pedido");
        let executar = vcx.debug_bounds("sql-executar").expect("botão Executar na confirmação");
        vcx.simulate_click(executar.center(), Modifiers::default());

        // a conexão de teste recusa na hora: a conclusão já rodou, e a mensagem diz que tentou
        vcx.update(|window, cx| {
            assert!(!window.has_active_dialog(cx), "nome certo fecha a confirmação");
            let msg = tela.read(cx).teste_mensagem();
            assert!(msg.as_deref().is_some_and(|m| m.contains("Não consegui conferir")), "a aplicação partiu: {msg:?}");
        });
    }

    /// Tab, a partir da própria tela, percorre os campos da tabela na ordem em que aparecem: o
    /// primeiro vai ao Nome, e assim por diante.
    #[gpui_kit::test]
    fn tab_percorre_os_campos_da_tabela_na_ordem_da_tela(cx: &mut TestAppContext) {
        let (handle, view) = janela_com_senha(cx);
        let tela = abrir(cx, handle, &view, None);
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(None, window, cx));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let campos = vcx.update(|window, cx| {
            window.activate_window();
            window.render_frame(cx);
            tela.read(cx).foco().focus(window, cx);
            window.render_frame(cx);
            tela.read(cx).teste_foco_campos_tabela(cx)
        });
        // em qual campo (0 = Nome, ...) o foco caiu a cada Tab; `None` = fora dos campos
        let mut visitados = Vec::new();
        for _ in 0..campos.len() {
            vcx.simulate_keystrokes("tab");
            visitados.push(vcx.update(|window, _| campos.iter().position(|c| c.is_focused(window))));
        }
        let esperado: Vec<Option<usize>> = (0..campos.len()).map(Some).collect();
        assert_eq!(visitados, esperado, "Tab a partir da tela, campo a campo");
    }

    /// Criar tabela, pelo comando, leva o teclado à tela mesmo com a janela recém-aberta.
    #[gpui_kit::test]
    fn criar_tabela_pelo_comando_leva_o_foco_a_tela(cx: &mut TestAppContext) {
        let (handle, view) = janela_com_senha(cx);
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| {
                let run = super::super::commands::COMMANDS.iter().find(|c| c.0 == "Criar tabela…").unwrap().2;
                run(w, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let tela = view.read(cx).editor_tabela.as_ref().expect("a tela abriu").view.clone();
            assert!(tela.read(cx).foco().is_focused(window), "o foco precisa estar na tela");
        })
        .unwrap();
    }

    /// Com 500 colunas, só as linhas que cabem na lista são desenhadas.
    #[gpui_kit::test]
    fn tabela_com_500_colunas_desenha_so_as_linhas_visiveis(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        let nomes: Vec<String> = (0..500).map(|i| format!("c{i}")).collect();
        let colunas: Vec<(&str, &str)> = nomes.iter().map(|n| (n.as_str(), "int")).collect();
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(Some(pedido(&colunas)), window, cx));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        TabelaEditor::teste_zerar_linhas_desenhadas();
        vcx.update(|window, cx| window.render_frame(cx));
        let desenhadas = TabelaEditor::teste_linhas_desenhadas();
        assert!((1..=60).contains(&desenhadas), "linhas desenhadas de 500: {desenhadas}");
    }

    /// Em 1280x800 e em 1000x700, o corpo e o formulário de coluna ficam acima do rodapé, que
    /// cabe na janela.
    #[gpui_kit::test]
    fn formulario_de_coluna_nao_cobre_o_rodape(cx: &mut TestAppContext) {
        for (largura, altura) in [(1280., 800.), (1000., 700.)] {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(largura), px(altura)),
                ))),
                ..Default::default()
            };
            let (handle, view) = janela_com(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico", options);
            let tela = abrir(cx, handle, &view, Some("pedido".into()));
            let nomes: Vec<String> = (0..40).map(|i| format!("c{i}")).collect();
            let colunas: Vec<(&str, &str)> = nomes.iter().map(|n| (n.as_str(), "varchar(80)")).collect();
            na_tela(cx, handle, &tela, |t, window, cx| {
                t.teste_injetar(Some(pedido(&colunas)), window, cx);
                t.teste_selecionar_coluna(0, window, cx);
            });
            let mut vcx = VisualTestContext::from_window(handle, cx);
            vcx.update(|window, cx| window.render_frame(cx));
            let corpo = vcx.debug_bounds("editor-corpo").expect("corpo na tela");
            let rodape = vcx.debug_bounds("editor-rodape").expect("rodapé na tela");
            let formulario = vcx.debug_bounds("coluna-formulario").expect("formulário na tela");
            assert!(corpo.bottom() <= rodape.top(), "{largura}x{altura}: o corpo {corpo:?} cobre o rodapé {rodape:?}");
            assert!(
                formulario.bottom() <= corpo.bottom(),
                "{largura}x{altura}: o formulário {formulario:?} sai do corpo {corpo:?}"
            );
            assert!(rodape.bottom() <= px(altura), "{largura}x{altura}: o rodapé sai da janela: {rodape:?}");
            // o formulário tem altura útil, e dois campos seguidos dele não se sobrepõem
            assert!(formulario.size.height >= px(120.), "{largura}x{altura}: formulário sem altura: {formulario:?}");
            let nome = vcx.debug_bounds("campo-col-nome").expect("campo do nome da coluna na tela");
            let tipo = vcx.debug_bounds("campo-col-tipo").expect("campo do tipo na tela");
            assert!(nome.bottom() <= tipo.top(), "{largura}x{altura}: campos sobrepostos: {nome:?} e {tipo:?}");
        }
    }

    /// Conexão caída numa instrução e sem releitura: a próxima aplicação fica bloqueada, o motivo
    /// manda Recarregar e Recarregar é oferecido.
    #[gpui_kit::test]
    fn conexao_caida_sem_releitura_bloqueia_nova_aplicacao(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        cx.update_window(handle, |_, window, cx| {
            tela.update(cx, |t, cx| t.teste_concluir_conexao_caida(Err("sem conexão".into()), window, cx));
        })
        .unwrap();
        cx.read(|cx| {
            let t = tela.read(cx);
            assert!(t.teste_bloqueio_incerto(), "sem releitura, a aplicação espera Recarregar");
            let motivo = t.teste_motivo(cx);
            assert!(motivo.as_deref().is_some_and(|m| m.contains("Recarregar")), "motivo: {motivo:?}");
            assert!(t.teste_recarregar_oferecido(), "Recarregar tem que ser oferecido");
        });
    }

    /// Conexão caída com a releitura mostrando um estado intermediário (o servidor não tem tudo o
    /// que foi mandado): o rascunho continua na tela, com o que faltou.
    #[gpui_kit::test]
    fn conexao_caida_com_releitura_intermediaria_mantem_o_rascunho(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        let relida = pedido(&[("total", "int"), ("extra", "int")]);
        cx.update_window(handle, |_, window, cx| {
            tela.update(cx, |t, cx| t.teste_concluir_conexao_caida(Ok(Some(relida)), window, cx));
        })
        .unwrap();
        cx.read(|cx| {
            let t = tela.read(cx);
            assert!(t.sujo(), "o rascunho continua diferente do servidor");
            assert!(t.teste_sql().contains("`valor`"), "o rascunho mantém o que faltou: {}", t.teste_sql());
        });
    }

    /// Conexão caída com a tabela relida: o estado lido vira a base, o rascunho continua, e a
    /// aplicação segue livre.
    #[gpui_kit::test]
    fn conexao_caida_com_releitura_adota_a_tabela_e_segue_livre(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        // o servidor ficou com o que a aplicação mandou: a releitura bate com o rascunho
        let relida = pedido(&[("valor", "int")]);
        cx.update_window(handle, |_, window, cx| {
            tela.update(cx, |t, cx| t.teste_concluir_conexao_caida(Ok(Some(relida)), window, cx));
        })
        .unwrap();
        cx.read(|cx| {
            let t = tela.read(cx);
            assert!(!t.teste_bloqueio_incerto(), "com a tabela relida, a aplicação segue livre");
            assert!(t.teste_sql().is_empty(), "o que estava no rascunho já está no servidor: nada a aplicar");
        });
    }

    /// Editor de `pedido` aberto na aba ativa, com um rascunho não aplicado (`total` virou `valor`).
    fn com_rascunho(
        cx: &mut TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        view: &Entity<MainWindow>,
    ) -> Entity<TabelaEditor> {
        let tela = abrir(cx, handle, view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx);
            t.teste_selecionar_coluna(0, window, cx);
        });
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_digitar_coluna_nome("valor", window, cx));
        assert!(cx.read(|cx| tela.read(cx).sujo()), "o rascunho precisa estar sujo antes");
        tela
    }

    /// Comparação e mapa pedidos com o editor na aba ativa: nenhum abre, o aviso aparece na tela do
    /// editor, o rascunho segue e nada executa.
    #[gpui_kit::test]
    fn comparacao_e_mapa_sao_recusados_com_o_editor_na_aba_ativa(cx: &mut TestAppContext) {
        let (handle, view) = janela_com_senha(cx);
        let tela = com_rascunho(cx, handle, &view);

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_compare(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.read(|cx| {
            assert!(!view.read(cx).comparacao_aberta(), "a comparação é recusada");
            let msg = tela.read(cx).teste_mensagem();
            assert!(msg.as_deref().is_some_and(|m| m.contains("Feche o editor de tabela")), "aviso: {msg:?}");
        });

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_er_map(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(w.map.is_none(), "o mapa é recusado");
            assert!(w.editor_tabela.is_some(), "o editor continua aberto");
            assert!(w.editor_na_aba_ativa());
            assert!(w.hist.is_empty(), "nada executou");
            assert!(!w.active_tab().read(cx).is_running());
            let msg = tela.read(cx).teste_mensagem();
            assert!(msg.as_deref().is_some_and(|m| m.contains("mapa do banco")), "aviso: {msg:?}");
            assert!(tela.read(cx).sujo(), "o rascunho continua");
            assert!(tela.read(cx).teste_sql().contains("`valor`"));
        });
    }

    /// Editor na aba A com rascunho; comparação e mapa abrem na aba B. Voltar à A deixa só a tela do
    /// editor, com o foco e o rascunho.
    #[gpui_kit::test]
    fn comparacao_e_mapa_em_outra_aba_nao_mexem_no_editor_e_voltar_mostra_so_a_tela(cx: &mut TestAppContext) {
        for mapa in [false, true] {
            let (handle, view) = janela_com_senha(cx);
            let tela = com_rascunho(cx, handle, &view);
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |w, cx| {
                    w.new_tab("", window, cx);
                    if mapa {
                        w.open_er_map(window, cx);
                    } else {
                        w.open_compare(window, cx);
                    }
                });
                window.render_frame(cx);
            })
            .unwrap();
            cx.read(|cx| {
                let w = view.read(cx);
                assert_eq!(w.tabs.itens().len(), 2);
                assert!(w.hist.is_empty(), "mapa={mapa}: nada executou");
                assert_eq!(w.comparacao_aberta(), !mapa, "mapa={mapa}: a tela abre na aba nova");
                assert_eq!(w.map.is_some(), mapa, "mapa={mapa}: a tela abre na aba nova");
                assert!(w.editor_tabela.is_some(), "mapa={mapa}: o editor segue na aba A");
            });

            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |w, cx| w.activate(0, window, cx));
                window.render_frame(cx);
                assert!(tela.read(cx).foco().is_focused(window), "mapa={mapa}: o foco vai à tela do editor");
            })
            .unwrap();
            cx.read(|cx| {
                let w = view.read(cx);
                assert!(!w.comparacao_aberta(), "mapa={mapa}: a comparação sai ao voltar");
                assert!(w.map.is_none(), "mapa={mapa}: o mapa sai ao voltar");
                assert!(w.editor_na_aba_ativa(), "mapa={mapa}");
                assert!(tela.read(cx).sujo(), "mapa={mapa}: o rascunho continua");
            });
        }
    }

    /// Editor aberto com a comparação na tela: o editor não abre (a comparação diz por quê) e a
    /// comparação fica como estava.
    #[gpui_kit::test]
    fn editor_nao_abre_com_a_comparacao_aberta(cx: &mut TestAppContext) {
        let (handle, view) = janela_com_senha(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_compare(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_table_editor(Some("pedido".into()), window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(w.editor_tabela.is_none(), "o editor é recusado");
            assert!(w.comparacao_aberta(), "a comparação fica como estava");
            assert!(w.hist.is_empty(), "nada executou");
            assert!(!w.active_tab().read(cx).is_running());
        });
    }

    /// Com o painel do servidor na frente do editor (com rascunho), Esc e Ctrl+W agem no painel: ele
    /// fecha, sem diálogo, e o editor e o rascunho ficam.
    #[gpui_kit::test]
    fn esc_e_ctrl_w_com_o_painel_sobre_o_editor_fecham_so_o_painel(cx: &mut TestAppContext) {
        for tecla in ["escape", secondary!("w")] {
            let (handle, view) = janela_com_senha(cx);
            let tela = com_rascunho(cx, handle, &view);
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |w, cx| w.open_server_panel(window, cx));
                window.activate_window();
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();

            cx.simulate_keystrokes(handle, tecla);
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                let sem_dialogo = !window.has_active_dialog(cx);
                let w = view.read(cx);
                assert!(w.server_panel.is_none(), "{tecla}: o painel fecha");
                assert!(w.editor_tabela.is_some(), "{tecla}: o editor continua");
                assert!(sem_dialogo, "{tecla}: nenhum diálogo de rascunho");
                assert!(w.hist.is_empty(), "{tecla}: nada executou");
                assert!(tela.read(cx).foco().is_focused(window), "{tecla}: o foco volta à tela do editor");
            })
            .unwrap();
            cx.read(|cx| assert!(tela.read(cx).sujo(), "{tecla}: o rascunho continua"));
        }
    }

    /// Editor com rascunho na aba A; a comparação está na aba B, e "Criar tabela…" pedido nela é recusado
    /// com o aviso no topo da comparação (que é o que a pessoa vê). O rascunho de A e a janela ficam.
    #[gpui_kit::test]
    fn criar_tabela_com_comparacao_em_outra_aba_avisa_na_comparacao(cx: &mut TestAppContext) {
        let (handle, view) = janela_com_senha(cx);
        let tela = com_rascunho(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.new_tab("", window, cx);
                w.open_compare(window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_table_editor(None, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            let aviso = w.aviso_comparacao_para_teste();
            assert!(aviso.as_deref().is_some_and(|a| a.contains("Feche a comparação")), "aviso: {aviso:?}");
            assert!(
                w.editor_tabela.as_ref().is_some_and(|e| e.view.entity_id() == tela.entity_id()),
                "o editor de A segue"
            );
            assert!(tela.read(cx).sujo(), "o rascunho de A continua");
            assert!(w.hist.is_empty(), "nada executou");
            assert!(!w.active_tab().read(cx).is_running());
        });
    }

    /// Foco na tela do editor, coberta pelo painel (como um Tab a partir do painel levaria): Esc fecha só
    /// o painel, sem fechar a tela nem pedir confirmação do rascunho.
    #[gpui_kit::test]
    fn esc_com_o_foco_na_tela_coberta_pelo_painel_fecha_so_o_painel(cx: &mut TestAppContext) {
        for rascunho in [false, true] {
            let (handle, view) = janela_com_senha(cx);
            let tela = if rascunho {
                com_rascunho(cx, handle, &view)
            } else {
                abrir(cx, handle, &view, Some("pedido".into()))
            };
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |w, cx| w.open_server_panel(window, cx));
                window.activate_window();
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                let foco = tela.read(cx).foco();
                window.focus(&foco, cx);
                window.render_frame(cx);
            })
            .unwrap();

            cx.simulate_keystrokes(handle, "escape");
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                let sem_dialogo = !window.has_active_dialog(cx);
                let w = view.read(cx);
                assert!(w.server_panel.is_none(), "rascunho={rascunho}: o Esc fecha o painel");
                assert!(w.editor_tabela.is_some(), "rascunho={rascunho}: a tela segue aberta");
                assert!(sem_dialogo, "rascunho={rascunho}: sem diálogo");
                assert!(w.hist.is_empty(), "rascunho={rascunho}: nada executou");
            })
            .unwrap();
        }
    }

    /// "Criar tabela…" com o painel aberto: o painel sai e a tela nova leva o foco.
    #[gpui_kit::test]
    fn criar_tabela_com_o_painel_aberto_fecha_o_painel(cx: &mut TestAppContext) {
        let (handle, view) = janela_com_senha(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_server_panel(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_table_editor(None, window, cx));
            window.render_frame(cx);
            let tela = view.read(cx).editor_tabela.as_ref().expect("a tela abriu").view.clone();
            assert!(tela.read(cx).foco().is_focused(window), "o foco vai à tela nova");
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(w.server_panel.is_none(), "o painel não fica por baixo da tela");
            assert!(w.hist.is_empty(), "nada executou");
            assert!(!w.active_tab().read(cx).is_running());
        });
    }

    /// Com a lateral aberta em 1000x700 (a janela mais estreita que a pessoa usa), o nome da coluna sobra
    /// largura para ser lido depois que as marcas tomam o seu espaço.
    #[gpui_kit::test]
    fn nome_da_coluna_com_a_lateral_aberta_em_1000x700(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(700.))))),
            ..Default::default()
        };
        let (handle, view) = janela_com(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico", options);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, _| w.sidebar = true);
            cx.set_global(super::super::SidebarOpen(true));
        })
        .unwrap();
        let mut com_ai = coluna("id", "int");
        com_ai.extra = "auto_increment".into();
        let leitura = LeituraTabela {
            tabela: tabela("pedido", vec![com_ai, coluna("nome_do_cliente_principal", "varchar(120)")]),
            avisos: vec![],
            gatilhos: vec![],
            sobras: Some(vec![]),
        };
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(Some(leitura), window, cx));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        // medido: 72 px com a lateral aberta, antes de qualquer marca; a marca não pode comer o nome
        let com_ai = vcx.debug_bounds("col-nome-0").expect("nome da linha com AI na tela");
        let sem_ai = vcx.debug_bounds("col-nome-1").expect("nome da linha sem AI na tela");
        assert!(com_ai.size.width >= px(60.), "nome com AI: {:?}", com_ai.size.width);
        assert_eq!(com_ai.size.width, sem_ai.size.width, "a marca não estreita o nome");
    }

    /// Coluna com AI e coluna sem AI: o tipo e a nulidade começam na mesma posição nas duas linhas.
    #[gpui_kit::test]
    fn marca_ai_nao_desloca_o_tipo_nem_a_nulidade(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.))))),
            ..Default::default()
        };
        let (handle, view) = janela_com(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico", options);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        let mut com_ai = coluna("id", "int");
        com_ai.extra = "auto_increment".into();
        let leitura = LeituraTabela {
            tabela: tabela("pedido", vec![com_ai, coluna("nome", "varchar(80)")]),
            avisos: vec![],
            gatilhos: vec![],
            sobras: Some(vec![]),
        };
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(Some(leitura), window, cx));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        for (com_ai, sem_ai) in [("col-tipo-0", "col-tipo-1"), ("col-nulo-0", "col-nulo-1")] {
            let com = vcx.debug_bounds(com_ai).expect("linha com AI na tela");
            let sem = vcx.debug_bounds(sem_ai).expect("linha sem AI na tela");
            assert_eq!(com.origin.x, sem.origin.x, "{com_ai} desalinhado: {com:?} e {sem:?}");
        }
        assert!(vcx.debug_bounds("col-marcas-0").is_some(), "a marca tem o seu espaço mesmo com AI");
    }

    /// Janela alta, com a senha sintética (sem ela o diálogo de senha toma o foco e a digitação não chega à tela).
    fn janela_alta(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(900.))))),
            ..Default::default()
        };
        janela_com(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico", options)
    }

    /// Tela da tabela `pedido` com `leitura` (sem falar com o servidor). Devolve a janela e a tela.
    fn tela_de_teste(
        cx: &mut TestAppContext,
        leitura: LeituraTabela,
    ) -> (gpui_kit::AnyWindowHandle, Entity<TabelaEditor>) {
        let (handle, view) = janela_alta(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(Some(leitura), window, cx));
        (handle, tela)
    }

    /// Clica no elemento de seletor `sel`, com a janela desenhada antes, como a pessoa faz.
    fn clicar(vcx: &mut VisualTestContext, sel: &'static str) {
        vcx.update(|window, cx| window.render_frame(cx));
        let alvo = vcx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel} na tela"));
        vcx.simulate_click(alvo.center(), Modifiers::default());
        vcx.run_until_parked();
    }

    /// Põe o foco no campo `campo` (ver `teste_campo`), já desenhado.
    fn focar(vcx: &mut VisualTestContext, tela: &Entity<TabelaEditor>, campo: &str) {
        vcx.update(|window, cx| window.render_frame(cx));
        let foco = vcx
            .read(|cx| tela.read(cx).teste_foco_campo(campo, cx))
            .unwrap_or_else(|| panic!("campo `{campo}` na tela"));
        vcx.update(|window, cx| window.focus(&foco, cx));
    }

    /// Foca o campo `campo` e digita `texto` pelo teclado.
    fn digitar(vcx: &mut VisualTestContext, tela: &Entity<TabelaEditor>, campo: &str, texto: &str) {
        focar(vcx, tela, campo);
        vcx.simulate_input(texto);
        vcx.run_until_parked();
    }

    /// Apaga `n` caracteres do campo que tem o foco.
    fn apagar(vcx: &mut VisualTestContext, n: usize) {
        vcx.simulate_keystrokes(&vec!["backspace"; n].join(" "));
        vcx.run_until_parked();
    }

    fn sql_de(vcx: &mut VisualTestContext, tela: &Entity<TabelaEditor>) -> String {
        vcx.read(|cx| tela.read(cx).teste_sql())
    }

    fn motivo_de(vcx: &mut VisualTestContext, tela: &Entity<TabelaEditor>) -> Option<String> {
        vcx.read(|cx| tela.read(cx).teste_motivo(cx))
    }

    fn texto_de(vcx: &mut VisualTestContext, tela: &Entity<TabelaEditor>, campo: &str) -> Option<String> {
        vcx.read(|cx| tela.read(cx).teste_texto_campo(campo, cx))
    }

    /// Expressão vazia: a escolha fica marcada, Aplicar mostra o motivo, e digitar a expressão gera o DEFAULT.
    #[gpui_kit::test]
    fn padrao_expressao_vazia_fica_marcada_e_o_texto_digitado_vira_default(cx: &mut TestAppContext) {
        let (handle, tela) = tela_de_teste(cx, pedido(&[("total", "int")]));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        clicar(&mut vcx, "col-nome-0");
        // com NULL marcado não há campo de valor para digitar
        assert!(vcx.debug_bounds("campo-col-padrao").is_none(), "NULL marcado não mostra o campo do valor");
        clicar(&mut vcx, "padrao-expr");
        assert!(sql_de(&mut vcx, &tela).is_empty());
        let motivo = motivo_de(&mut vcx, &tela).expect("aplicar bloqueado enquanto a expressão está vazia");
        assert!(motivo.contains("a expressão do padrão está vazia"), "{motivo}");
        // a escolha segue marcada: o campo do valor continua na tela, e o texto digitado entra nela
        assert!(vcx.debug_bounds("campo-col-padrao").is_some());
        digitar(&mut vcx, &tela, "valor_padrao", "uuid()");
        let sql = sql_de(&mut vcx, &tela);
        assert!(sql.contains("DEFAULT (uuid())"), "{sql}");
        assert_eq!(motivo_de(&mut vcx, &tela), None);
    }

    /// Texto: clicar em Texto e digitar gera o DEFAULT entre aspas.
    #[gpui_kit::test]
    fn padrao_texto_digitado_vira_default_entre_aspas(cx: &mut TestAppContext) {
        let (handle, tela) = tela_de_teste(cx, pedido(&[("total", "int")]));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        clicar(&mut vcx, "col-nome-0");
        clicar(&mut vcx, "padrao-texto");
        digitar(&mut vcx, &tela, "valor_padrao", "uuid()");
        let sql = sql_de(&mut vcx, &tela);
        assert!(sql.contains("DEFAULT 'uuid()'"), "{sql}");
        assert_eq!(motivo_de(&mut vcx, &tela), None);
    }

    /// NULL só aparece em coluna que aceita NULL, e Nenhum só em coluna NOT NULL.
    #[gpui_kit::test]
    fn nulo_e_nenhum_aparecem_conforme_a_coluna_aceita_null(cx: &mut TestAppContext) {
        let (handle, tela) = tela_de_teste(cx, pedido(&[("total", "int")]));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        clicar(&mut vcx, "col-nome-0");
        assert!(vcx.debug_bounds("padrao-nulo").is_some());
        assert!(vcx.debug_bounds("padrao-nenhum").is_none());
        let mut nao_nula = pedido(&[("total", "int")]);
        nao_nula.tabela.colunas[0].nulo = false;
        vcx.update(|window, cx| tela.update(cx, |t, cx| t.teste_injetar(Some(nao_nula), window, cx)));
        vcx.update(|window, cx| window.render_frame(cx));
        assert!(vcx.debug_bounds("padrao-nenhum").is_some());
        assert!(vcx.debug_bounds("padrao-nulo").is_none());
    }

    /// Chave que não resolve: o texto sobrevive a trocar de aba e de item, Aplicar fica bloqueado com o
    /// motivo, e completar a chave gera o `FOREIGN KEY`.
    #[gpui_kit::test]
    fn chave_que_nao_resolve_sobrevive_a_trocar_de_aba_e_de_item(cx: &mut TestAppContext) {
        let (handle, tela) = tela_de_teste(cx, pedido(&[("id", "int"), ("cliente", "int")]));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        clicar(&mut vcx, "aba-2");
        clicar(&mut vcx, "fk-add");
        digitar(&mut vcx, &tela, "fk_locais", "nao_existe");
        let motivo = motivo_de(&mut vcx, &tela).expect("aplicar bloqueado pela chave");
        assert!(motivo.contains("nao_existe"), "{motivo}");
        assert!(vcx.read(|cx| tela.read(cx).sujo()), "o texto que não resolve ainda não foi aplicado");
        // trocar de aba e voltar: o texto digitado está no campo
        clicar(&mut vcx, "aba-0");
        clicar(&mut vcx, "aba-2");
        assert_eq!(texto_de(&mut vcx, &tela, "fk_locais").as_deref(), Some("nao_existe"));
        // trocar de item: a chave nova começa vazia (e sem coluna local ela bloqueia, então sai), e a
        // primeira volta com o seu texto
        clicar(&mut vcx, "fk-add");
        assert_eq!(texto_de(&mut vcx, &tela, "fk_locais").as_deref(), Some(""));
        clicar(&mut vcx, "fk-remove");
        clicar(&mut vcx, "fk-item-0");
        assert_eq!(texto_de(&mut vcx, &tela, "fk_locais").as_deref(), Some("nao_existe"));
        // completar: troca a coluna pela que existe, e preenche a tabela e as colunas referenciadas
        focar(&mut vcx, &tela, "fk_locais");
        apagar(&mut vcx, "nao_existe".len());
        vcx.simulate_input("cliente");
        vcx.run_until_parked();
        digitar(&mut vcx, &tela, "fk_tabela", "clientes");
        digitar(&mut vcx, &tela, "fk_refs", "id");
        let sql = sql_de(&mut vcx, &tela);
        let estado = format!(
            "sql={sql:?} motivo={:?} locais={:?} tabela={:?} refs={:?}",
            motivo_de(&mut vcx, &tela),
            texto_de(&mut vcx, &tela, "fk_locais"),
            texto_de(&mut vcx, &tela, "fk_tabela"),
            texto_de(&mut vcx, &tela, "fk_refs"),
        );
        assert!(sql.contains("FOREIGN KEY (`cliente`)") && sql.contains("REFERENCES `clientes` (`id`)"), "{estado}");
        assert_eq!(motivo_de(&mut vcx, &tela), None, "{estado}");
    }

    /// Nome da tabela apagado: o motivo diz o campo, a mensagem aparece junto dele, e some ao corrigir.
    #[gpui_kit::test]
    fn nome_vazio_destaca_o_campo_e_some_ao_corrigir(cx: &mut TestAppContext) {
        let (handle, tela) = tela_de_teste(cx, pedido(&[("total", "int")]));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        focar(&mut vcx, &tela, "nome");
        apagar(&mut vcx, "pedido".len());
        let motivo = motivo_de(&mut vcx, &tela).expect("aplicar bloqueado pelo nome vazio");
        assert!(motivo.contains("corrija tabela") && motivo.contains("o nome está vazio"), "{motivo}");
        assert!(vcx.debug_bounds("erro-campo").is_some(), "a mensagem aparece junto do campo Nome");
        digitar(&mut vcx, &tela, "nome", "pedido");
        assert!(vcx.debug_bounds("erro-campo").is_none(), "corrigido, a mensagem some");
        assert!(!motivo_de(&mut vcx, &tela).unwrap_or_default().contains("corrija"));
    }

    /// Fechar com uma chave digitada que não resolve pede confirmação: o rascunho ainda não foi aplicado.
    #[gpui_kit::test]
    fn chave_digitada_que_nao_resolve_pede_confirmacao_ao_fechar(cx: &mut TestAppContext) {
        let (handle, tela) = tela_de_teste(cx, pedido(&[("id", "int")]));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        clicar(&mut vcx, "aba-2");
        clicar(&mut vcx, "fk-add");
        digitar(&mut vcx, &tela, "fk_locais", "nao_existe");
        vcx.update(|window, cx| tela.update(cx, |t, cx| t.pedir_fechar(window, cx)));
        vcx.run_until_parked();
        assert!(vcx.read(|cx| tela.read(cx).sujo()));
        assert!(vcx.update(|window, cx| window.has_active_dialog(cx)), "fechar pergunta antes de descartar");
    }

    /// Põe um texto conhecido no clipboard: se Copiar recusado não mexer nele, ele continua igual.
    fn sentinela(cx: &mut TestAppContext) {
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("SENTINELA".into())));
    }

    /// Perda numa recriação (índice com um COMMENT que o editor não lê): o SQL não sai por nenhum
    /// caminho. Copiar e Abrir recusam com o motivo (botão e ação), o painel mostra o motivo no lugar
    /// do SQL, e o cabeçalho diz que as mudanças estão bloqueadas.
    #[gpui_kit::test]
    fn perda_nao_deixa_o_sql_sair_por_copiar_nem_abrir(cx: &mut TestAppContext) {
        let (handle, view) = janela_alta(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        let mut l = pedido(&[("id", "int"), ("total", "int")]);
        l.tabela.indices.push(indice("ix_total", false, &["total"]));
        l.sobras = Some(vec![Sobra { item: Item::Indice("ix_total".into()), texto: "COMMENT 'x'".into() }]);
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(Some(l), window, cx));
        na_tela(cx, handle, &tela, |t, _, cx| t.teste_definir_unico(0, true, cx));

        let m = motivo(cx, &tela).expect("aplicar bloqueado pela perda");
        assert!(m.contains("COMMENT 'x'"), "{m}");
        assert!(sql(cx, &tela).is_empty(), "o SQL incompleto não sai");
        assert_eq!(cx.read(|cx| tela.read(cx).teste_estado_texto()), "mudanças bloqueadas");
        let painel = cx.read(|cx| tela.read(cx).teste_texto_sql_painel());
        assert!(painel.starts_with("-- ") && painel.contains("COMMENT 'x'"), "o painel mostra o motivo: {painel}");

        // pelos botões: desabilitados, sem efeito
        sentinela(cx);
        let abas = cx.read(|cx| view.read(cx).tabs.itens().len());
        let mut vcx = VisualTestContext::from_window(handle, cx);
        clicar(&mut vcx, "copiar-sql");
        clicar(&mut vcx, "abrir-sql");
        assert_eq!(vcx.read(|cx| cx.read_from_clipboard()).and_then(|i| i.text()).as_deref(), Some("SENTINELA"));
        assert_eq!(vcx.read(|cx| view.read(cx).tabs.itens().len()), abas, "Abrir não cria aba");

        // pela ação, como um atalho ou a paleta faria: a recusa diz o motivo
        na_tela(cx, handle, &tela, |t, _, cx| t.teste_copiar(cx));
        na_tela(cx, handle, &tela, |t, _, cx| t.teste_abrir(cx));
        assert_eq!(cx.read(|cx| cx.read_from_clipboard()).and_then(|i| i.text()).as_deref(), Some("SENTINELA"));
        assert_eq!(cx.read(|cx| view.read(cx).tabs.itens().len()), abas, "a ação não cria aba");
        let recusa = cx.read(|cx| tela.read(cx).teste_mensagem());
        assert!(recusa.as_deref().is_some_and(|t| t.contains("COMMENT 'x'")), "a recusa diz o motivo: {recusa:?}");

        // somente leitura não troca o motivo: a perda continua sendo o que bloqueia
        na_tela(cx, handle, &tela, |t, _, cx| t.teste_somente_leitura(true, cx));
        let m = motivo(cx, &tela).expect("a perda segue bloqueando");
        assert!(m.contains("COMMENT 'x'") && !m.contains("somente leitura"), "{m}");
    }

    /// Motivos que não tornam o SQL errado (somente leitura, Produção, aplicação em curso) não tiram
    /// Copiar nem Abrir: o SQL completo sai pelos dois botões.
    #[gpui_kit::test]
    fn somente_leitura_producao_e_aplicacao_em_curso_mantem_copiar_e_abrir(cx: &mut TestAppContext) {
        for cenario in ["somente leitura", "producao", "aplicando"] {
            let (handle, view) = janela_com_senha(cx);
            let tela = com_rascunho(cx, handle, &view);
            na_tela(cx, handle, &tela, |t, _, cx| match cenario {
                "somente leitura" => t.teste_somente_leitura(true, cx),
                "producao" => t.teste_producao(cx),
                _ => t.teste_aplicando(),
            });
            let esperado = sql(cx, &tela);
            assert!(esperado.contains("`valor`"), "{cenario}: o SQL sai: {esperado}");

            sentinela(cx);
            let abas = cx.read(|cx| view.read(cx).tabs.itens().len());
            let mut vcx = VisualTestContext::from_window(handle, cx);
            clicar(&mut vcx, "copiar-sql");
            let copiado = vcx.read(|cx| cx.read_from_clipboard()).and_then(|i| i.text());
            assert_eq!(copiado.as_deref(), Some(esperado.as_str()), "{cenario}: Copiar leva o SQL");
            clicar(&mut vcx, "abrir-sql");
            assert_eq!(vcx.read(|cx| view.read(cx).tabs.itens().len()), abas + 1, "{cenario}: Abrir cria a aba");
        }
    }

    /// Rascunho sujo que não sai (nome apagado): não diz "sem mudanças" no cabeçalho nem na caixa de SQL,
    /// e Copiar e Abrir ficam sem efeito.
    #[gpui_kit::test]
    fn rascunho_com_erro_nao_diz_sem_mudancas_e_nao_copia_nem_abre(cx: &mut TestAppContext) {
        let (handle, view) = janela_alta(cx);
        let tela = abrir(cx, handle, &view, Some("pedido".into()));
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(Some(pedido(&[("total", "int")])), window, cx));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        assert_eq!(vcx.read(|cx| tela.read(cx).teste_estado_texto()), "sem mudanças");
        assert_eq!(vcx.read(|cx| tela.read(cx).teste_texto_sql_painel()), "-- sem mudanças");

        focar(&mut vcx, &tela, "nome");
        apagar(&mut vcx, "pedido".len());
        assert!(vcx.read(|cx| tela.read(cx).sujo()), "o rascunho está sujo");
        assert_eq!(vcx.read(|cx| tela.read(cx).teste_estado_texto()), "mudanças com erro");
        let painel = vcx.read(|cx| tela.read(cx).teste_texto_sql_painel());
        assert!(painel.starts_with("-- ") && painel.contains("corrija tabela"), "{painel}");
        assert!(!painel.contains("sem mudanças"), "{painel}");

        sentinela(cx);
        let abas = cx.read(|cx| view.read(cx).tabs.itens().len());
        let mut vcx = VisualTestContext::from_window(handle, cx);
        clicar(&mut vcx, "copiar-sql");
        clicar(&mut vcx, "abrir-sql");
        assert_eq!(vcx.read(|cx| cx.read_from_clipboard()).and_then(|i| i.text()).as_deref(), Some("SENTINELA"));
        assert_eq!(vcx.read(|cx| view.read(cx).tabs.itens().len()), abas, "Abrir não cria aba");
    }

    /// Tabela nova, sem nada digitado: não está suja, e o cabeçalho e a caixa dizem "sem mudanças".
    #[gpui_kit::test]
    fn tabela_nova_intacta_diz_sem_mudancas(cx: &mut TestAppContext) {
        let (handle, view) = janela_alta(cx);
        let tela = abrir(cx, handle, &view, None);
        na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(None, window, cx));
        cx.read(|cx| assert!(!tela.read(cx).sujo()));
        assert_eq!(cx.read(|cx| tela.read(cx).teste_estado_texto()), "sem mudanças");
        assert_eq!(cx.read(|cx| tela.read(cx).teste_texto_sql_painel()), "-- sem mudanças");
    }

    /// Mudar o tipo de uma coluna com um atributo que o editor não lê (um binário, que o `MODIFY` apagaria)
    /// não deixa o SQL sair por Copiar nem por Abrir. Sem o atributo, o mesmo `MODIFY` sai normalmente.
    #[gpui_kit::test]
    fn modify_com_atributo_que_nao_se_le_nao_sai_por_copiar_nem_abrir(cx: &mut TestAppContext) {
        for com_atributo in [true, false] {
            let (handle, view) = janela_alta(cx);
            let tela = abrir(cx, handle, &view, Some("pedido".into()));
            let mut l = pedido(&[("id", "int"), ("total", "int")]);
            if com_atributo {
                l.sobras =
                    Some(vec![Sobra { item: Item::Coluna("total".into()), texto: "CHARACTER SET binary".into() }]);
            }
            na_tela(cx, handle, &tela, |t, window, cx| t.teste_injetar(Some(l), window, cx));
            na_tela(cx, handle, &tela, |t, window, cx| {
                t.teste_selecionar_coluna(1, window, cx);
                t.teste_digitar_coluna_tipo("bigint", window, cx);
            });
            let sql_da_mudanca = sql(cx, &tela);
            let mut vcx = VisualTestContext::from_window(handle, cx);
            if com_atributo {
                assert!(sql_da_mudanca.is_empty(), "o MODIFY sem o atributo não sai: {sql_da_mudanca}");
                let m = motivo_de(&mut vcx, &tela).expect("aplicar bloqueado pelo atributo");
                assert!(m.contains("CHARACTER SET binary"), "{m}");
            } else {
                assert!(sql_da_mudanca.contains("MODIFY COLUMN `total` bigint"), "controle: {sql_da_mudanca}");
            }

            sentinela(cx);
            let abas = cx.read(|cx| view.read(cx).tabs.itens().len());
            let mut vcx = VisualTestContext::from_window(handle, cx);
            clicar(&mut vcx, "copiar-sql");
            clicar(&mut vcx, "abrir-sql");
            let copiado = vcx.read(|cx| cx.read_from_clipboard()).and_then(|i| i.text());
            let abas_depois = vcx.read(|cx| view.read(cx).tabs.itens().len());
            if com_atributo {
                assert_eq!(copiado.as_deref(), Some("SENTINELA"), "Copiar recusado");
                assert_eq!(abas_depois, abas, "Abrir recusado");
            } else {
                assert_eq!(copiado.as_deref(), Some(sql_da_mudanca.as_str()), "controle: Copiar leva o MODIFY");
                assert_eq!(abas_depois, abas + 1, "controle: Abrir cria a aba");
            }
        }
    }

    /// Rascunho diferente da tabela que não gera SQL (o tipo digitado com outra grafia, `int(11)` sobre
    /// `int`): está sujo, e nem o cabeçalho nem a caixa dizem "sem mudanças".
    #[gpui_kit::test]
    fn rascunho_sujo_sem_sql_nao_diz_sem_mudancas(cx: &mut TestAppContext) {
        let (handle, tela) = tela_de_teste(cx, pedido(&[("total", "int")]));
        na_tela(cx, handle, &tela, |t, window, cx| {
            t.teste_selecionar_coluna(0, window, cx);
            t.teste_digitar_coluna_tipo("int(11)", window, cx);
        });
        assert!(cx.read(|cx| tela.read(cx).sujo()), "a grafia diferente deixa o rascunho sujo");
        assert!(sql(cx, &tela).is_empty(), "a grafia não gera SQL");
        assert_eq!(cx.read(|cx| tela.read(cx).teste_estado_texto()), "mudanças sem SQL");
        let painel = cx.read(|cx| tela.read(cx).teste_texto_sql_painel());
        assert!(painel.starts_with("-- ") && !painel.contains("sem mudanças"), "{painel}");
        let mut vcx = VisualTestContext::from_window(handle, cx);
        assert_eq!(
            motivo_de(&mut vcx, &tela).as_deref(),
            Some("Nada para aplicar: as mudanças não geram SQL."),
            "o motivo do rodapé"
        );
    }
}
