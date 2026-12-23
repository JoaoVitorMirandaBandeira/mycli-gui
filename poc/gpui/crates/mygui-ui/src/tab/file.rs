//! Aba ligada a um arquivo da pasta de consultas (#34). O editor é salvo no próprio arquivo; o
//! título mostra o nome e um `•` quando há alterações não salvas; a faixa acima do editor mostra o
//! nome, esse estado e o aviso de origem. A janela cuida de pedir pasta, nome e conexão e de gravar
//! em segundo plano.
use std::path::{Path, PathBuf};

use gpui_kit::{AnyElement, App, Context, IntoElement, ParentElement, SharedString, Styled, Window, div, px};
use mygui_core::consultas::modificado;
use mygui_db::saved_queries::Documento;

use super::Tab;
use crate::theme::Palette;

/// O arquivo de uma aba: onde está, o documento como o disco o tinha e o texto do editor que ele
/// representa (`base`, a referência de "modificado").
pub(crate) struct Ligacao {
    pub raiz: PathBuf,
    pub relativo: PathBuf,
    pub documento: Documento,
    pub base: String,
    /// Uma gravação está em andamento: outra espera o resultado, para não parecer conflito.
    pub salvando: bool,
    /// O que o arquivo diz sobre a origem, quando não é a conexão e o banco atuais.
    pub aviso: Option<String>,
}

impl Tab {
    /// O editor tem alterações em relação ao arquivo? Chamado por `update_title`, a porta de toda
    /// troca de texto (digitação, `set_sql`, histórico e FK).
    pub(crate) fn atualizar_modificado(&mut self, cx: &mut Context<Self>) {
        let sql = self.editor.read(cx).value().to_string();
        let mudou = self.arquivo.as_ref().is_some_and(|l| modificado(&sql, &l.base));
        if mudou != self.modificado_arquivo {
            self.modificado_arquivo = mudou;
            cx.notify();
        }
    }

    /// O título da aba: o nome do arquivo (com `•` se há alterações) ou, sem arquivo, o SQL.
    pub(crate) fn titulo_da_aba(&self, cx: &App) -> SharedString {
        match &self.arquivo {
            Some(ligacao) => {
                let nome = ligacao.relativo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let marca = if self.modificado_arquivo { " •" } else { "" };
                format!("{nome}{marca}").into()
            }
            None => super::title_of(&self.editor.read(cx).value()),
        }
    }

    /// Abre `documento` na aba, sem executar. O cabeçalho do gráfico, se houver, vira o gráfico.
    pub(crate) fn abrir_arquivo(
        &mut self,
        raiz: PathBuf,
        relativo: PathBuf,
        documento: Documento,
        aviso: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.read_query_file(&documento.sql, window, cx);
        let base = self.editor.read(cx).value().to_string();
        self.arquivo = Some(Ligacao { raiz, relativo, documento, base, salvando: false, aviso });
        self.update_title(cx);
    }

    /// Liga a aba a um arquivo recém-criado. `base` é o texto que foi gravado (não o editor de
    /// agora: o que foi digitado durante a gravação continua como alteração não salva).
    pub(crate) fn ligar_arquivo(&mut self, raiz: PathBuf, documento: Documento, base: String, cx: &mut Context<Self>) {
        let relativo = documento.caminho().strip_prefix(&raiz).unwrap_or(documento.caminho()).to_path_buf();
        self.arquivo = Some(Ligacao { raiz, relativo, documento, base, salvando: false, aviso: None });
        self.update_title(cx);
    }

    /// Recarrega o disco na aba: o texto do editor é trocado pelo do arquivo (as alterações não
    /// salvas se perdem, por isso a janela só chama depois de a pessoa escolher "Recarregar").
    pub(crate) fn recarregar_arquivo(&mut self, documento: Documento, window: &mut Window, cx: &mut Context<Self>) {
        self.read_query_file(&documento.sql, window, cx);
        let base = self.editor.read(cx).value().to_string();
        if let Some(ligacao) = self.arquivo.as_mut() {
            ligacao.documento = documento;
            ligacao.base = base;
            ligacao.salvando = false;
        }
        self.update_title(cx);
    }

    /// A aba mostra o arquivo `raiz/relativo`?
    pub(crate) fn mostra_arquivo(&self, raiz: &Path, relativo: &Path) -> bool {
        self.arquivo.as_ref().is_some_and(|l| l.raiz == raiz && l.relativo == relativo)
    }

    /// A aba deixa de estar ligada e mantém o texto (o arquivo foi apagado).
    pub(crate) fn desligar_arquivo(&mut self, cx: &mut Context<Self>) {
        self.arquivo = None;
        self.update_title(cx);
    }

    /// Acompanha um rename ou move feito pelo app: se a aba mostra `de`, passa a mostrar `para`.
    pub(crate) fn reapontar_arquivo(&mut self, de: &Path, para: &Path, cx: &mut Context<Self>) {
        if let Some(ligacao) = self.arquivo.as_mut().filter(|l| l.relativo == de) {
            ligacao.documento.apontar(ligacao.raiz.join(para));
            ligacao.relativo = para.to_path_buf();
            self.update_title(cx);
        }
    }

    /// Fim de uma gravação: `Some` com o documento novo e o texto que foi gravado (vira a base);
    /// `None` quando falhou e o arquivo fica como estava.
    pub(crate) fn fim_salvar(&mut self, gravado: Option<(Documento, String)>, cx: &mut Context<Self>) {
        if let Some(ligacao) = self.arquivo.as_mut() {
            ligacao.salvando = false;
            if let Some((documento, base)) = gravado {
                ligacao.documento = documento;
                ligacao.base = base;
            }
        }
        self.update_title(cx);
    }

    /// Marca que uma gravação começou (a faixa mostra "salvando…").
    pub(crate) fn inicio_salvar(&mut self, cx: &mut Context<Self>) {
        if let Some(ligacao) = self.arquivo.as_mut() {
            ligacao.salvando = true;
        }
        cx.notify();
    }

    /// O documento como o disco o tem (a gravação parte dele, e a comparação de conflito é com o
    /// original dele), a raiz e o SQL do editor que o documento representa.
    pub(crate) fn documento_para_salvar(&self, cx: &App) -> Option<(Documento, String, PathBuf)> {
        let ligacao = self.arquivo.as_ref()?;
        let sql = self.editor.read(cx).value().to_string();
        Some((ligacao.documento.clone(), sql, ligacao.raiz.clone()))
    }

    /// Está ligada e sem uma gravação em andamento?
    pub(crate) fn pronta_para_salvar(&self) -> bool {
        self.arquivo.as_ref().is_some_and(|l| !l.salvando)
    }

    /// O SQL do editor (o que a aba mostra, sem o cabeçalho do arquivo).
    pub(crate) fn sql_do_editor(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// A faixa do arquivo: nome, alterações não salvas e o aviso de origem. `None` sem arquivo.
    pub(crate) fn barra_do_arquivo(&self, p: &Palette, cx: &Context<Self>) -> Option<AnyElement> {
        let ligacao = self.arquivo.as_ref()?;
        let nome: SharedString = ligacao.relativo.to_string_lossy().into_owned().into();
        let estado: SharedString = match (self.modificado_arquivo, ligacao.salvando) {
            (_, true) => "salvando…".into(),
            (true, false) => "alterações não salvas".into(),
            (false, false) => "salvo".into(),
        };
        let aviso = ligacao.aviso.clone().map(|texto| {
            div().px(px(10.)).text_size(px(12.)).text_color(p.warn).truncate().child(SharedString::from(texto))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .border_b_1()
                .border_color(p.line)
                .bg(p.bg2)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px(px(10.))
                        .py(px(3.))
                        .text_size(px(12.))
                        .child(div().min_w_0().truncate().font_family(Palette::mono(cx)).child(nome))
                        .child(
                            div()
                                .flex_none()
                                .text_color(if self.modificado_arquivo { p.warn } else { p.mut_ })
                                .child(estado),
                        ),
                )
                .children(aviso)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Connection;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use mygui_db::saved_queries::{ConsultasSalvas, Erro};

    /// O recolhimento só esconde: executar, salvar e copiar continuam com o SQL inteiro.
    #[gpui_kit::test]
    fn sql_recolhido_vai_inteiro_para_executar_salvar_e_copiar(cx: &mut TestAppContext) {
        let texto = "select\n  a,\n  b\nfrom t;\nselect 2;\n";
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("consulta.sql"), texto).unwrap();
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@localhost").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new("", &connection, window, cx))
            })
            .unwrap()
        });
        let consultas = ConsultasSalvas::abrir(dir.path()).unwrap();
        let raiz = consultas.raiz().to_path_buf();
        let documento = consultas.ler(Path::new("consulta.sql")).unwrap();
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.abrir_arquivo(raiz.clone(), "consulta.sql".into(), documento.clone(), None, window, cx)
            });
        })
        .unwrap();
        // o cursor dentro da primeira instrução (no `b`, numa linha que o recolhimento esconde)
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.editor.update(cx, |state, cx| {
                    state.set_selected_range(14..14, cx);
                    assert!(state.set_folded(0, true, cx), "a seta da primeira instrução recolhe");
                });
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            vcx.update(|window, cx| window.render_frame(cx));
            assert!(vcx.debug_bounds("fold-linha-0").is_some(), "o trecho está recolhido de fato");
        }

        // executar: a instrução sob o cursor, inteira
        let executar = cx.read(|cx| tab.read(cx).current_sql(cx)).unwrap().unwrap();
        assert!(executar.starts_with("select\n  a,\n  b\nfrom t"), "{executar:?}");
        // salvar: o documento leva o SQL do editor, inteiro
        let salvar = cx.read(|cx| tab.read(cx).documento_para_salvar(cx)).unwrap().1;
        assert_eq!(salvar, texto);
        // copiar: selecionar tudo e Ctrl+C leva o texto inteiro para a área de transferência
        cx.update_window(handle, |_, window, cx| {
            let editor = tab.read(cx).editor.clone();
            editor.update(cx, |state, cx| state.focus(window, cx));
        })
        .unwrap();
        cx.simulate_keystrokes(handle, "ctrl-a");
        cx.simulate_keystrokes(handle, "ctrl-c");
        cx.run_until_parked();
        let copiado = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copiado.as_deref(), Some(texto));
    }

    #[gpui_kit::test]
    fn editar_aba_ligada_marca_modificado_e_salvar_limpa(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("consulta.sql"), "select 1").unwrap();
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@localhost").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new("", &connection, window, cx))
            })
            .unwrap()
        });
        let consultas = ConsultasSalvas::abrir(dir.path()).unwrap();
        let raiz = consultas.raiz().to_path_buf();
        let documento = consultas.ler(Path::new("consulta.sql")).unwrap();
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.abrir_arquivo(raiz.clone(), "consulta.sql".into(), documento.clone(), None, window, cx)
            });
        })
        .unwrap();
        assert!(!tab.read_with(cx, |t, _| t.modificado_arquivo));
        assert_eq!(tab.read_with(cx, |t, app| t.titulo_da_aba(app)).to_string(), "consulta.sql");

        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.set_sql("select 2", window, cx));
        })
        .unwrap();
        assert!(tab.read_with(cx, |t, _| t.modificado_arquivo));
        assert_eq!(tab.read_with(cx, |t, app| t.titulo_da_aba(app)).to_string(), "consulta.sql •");

        // gravar: o disco recebe o SQL do editor e a aba volta a estar limpa
        let (mut doc, sql, raiz) = tab.read_with(cx, |t, app| t.documento_para_salvar(app)).unwrap();
        doc.sql = sql.clone();
        let salvo = ConsultasSalvas::abrir(&raiz).unwrap().salvar(&doc).unwrap();
        cx.update_window(handle, |_, _, cx| {
            tab.update(cx, |t, cx| t.fim_salvar(Some((salvo, sql)), cx));
        })
        .unwrap();
        assert!(!tab.read_with(cx, |t, _| t.modificado_arquivo));
        assert_eq!(tab.read_with(cx, |t, app| t.titulo_da_aba(app)).to_string(), "consulta.sql");
        let no_disco = ConsultasSalvas::abrir(dir.path()).unwrap().ler(Path::new("consulta.sql")).unwrap();
        assert_eq!(no_disco.sql.trim(), "select 2");
    }

    #[gpui_kit::test]
    fn salvar_nova_com_editor_mudado_no_meio_continua_modificado(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@localhost").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new("select 1", &connection, window, cx))
            })
            .unwrap()
        });
        // o arquivo nasce com "select 1"; o editor recebe outra digitação antes da ligação terminar
        let consultas = ConsultasSalvas::abrir(dir.path()).unwrap();
        let raiz = consultas.raiz().to_path_buf();
        let documento = consultas.criar(Path::new("nova.sql"), "select 1", None, None).unwrap();
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.set_sql("select 1 -- digitado durante a gravação", window, cx);
                t.ligar_arquivo(raiz.clone(), documento.clone(), "select 1".into(), cx);
            });
        })
        .unwrap();
        assert!(tab.read_with(cx, |t, _| t.modificado_arquivo));
        assert_eq!(tab.read_with(cx, |t, app| t.titulo_da_aba(app)).to_string(), "nova.sql •");
        assert!(tab.read_with(cx, |t, _| t.mostra_arquivo(&raiz, Path::new("nova.sql"))));
    }

    #[gpui_kit::test]
    fn alteracao_externa_nao_e_sobrescrita_e_o_editor_fica(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("consulta.sql"), "select 1").unwrap();
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = mygui_db::ConnInfo::from_url("mysql://test@localhost").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new("", &connection, window, cx))
            })
            .unwrap()
        });
        let consultas = ConsultasSalvas::abrir(dir.path()).unwrap();
        let raiz = consultas.raiz().to_path_buf();
        let documento = consultas.ler(Path::new("consulta.sql")).unwrap();
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.abrir_arquivo(raiz.clone(), "consulta.sql".into(), documento.clone(), None, window, cx)
            });
        })
        .unwrap();
        // outro editor muda o arquivo; a aba edita o próprio texto
        std::fs::write(dir.path().join("consulta.sql"), "select 9 -- de outro editor").unwrap();
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.set_sql("select 2 -- minha", window, cx));
        })
        .unwrap();

        let (mut doc, sql, raiz) = tab.read_with(cx, |t, app| t.documento_para_salvar(app)).unwrap();
        doc.sql = sql.clone();
        let resultado = ConsultasSalvas::abrir(&raiz).unwrap().salvar(&doc);
        assert!(matches!(resultado, Err(Erro::Conflito)));
        // nada foi sobrescrito, e o texto da aba continua o que a pessoa digitou
        let no_disco = std::fs::read_to_string(dir.path().join("consulta.sql")).unwrap();
        assert_eq!(no_disco, "select 9 -- de outro editor");
        assert_eq!(tab.read_with(cx, |t, app| t.sql_do_editor(app)), "select 2 -- minha");
        assert!(tab.read_with(cx, |t, _| t.modificado_arquivo));
    }
}
