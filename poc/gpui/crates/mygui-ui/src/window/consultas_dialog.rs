//! Diálogos das consultas salvas (#34): salvar uma aba sem arquivo, renomear, mover, nova pasta,
//! apagar (com o nome do arquivo na confirmação; Enter não confirma) e o aviso de arquivo mudado
//! no disco. Os diálogos só validam o que é de tela; as regras e a gravação ficam em `consultas`.
use std::path::{Path, PathBuf};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, WeakEntity, Window, div, px,
};
use mygui_core::consultas::com_extensao_sql;
use mygui_db::saved_queries::{ConsultasSalvas, Documento, valor_valido};

use super::MainWindow;
use super::consultas::motivo_arquivo;
use crate::tab::Tab;
use crate::theme::Palette;
use crate::widgets::{button, primary, segmented};

/// O que o diálogo faz quando confirmado.
#[derive(Clone)]
pub(super) enum Acao {
    /// A aba sem arquivo vira um arquivo novo (também usado por "Salvar com outro nome").
    Salvar {
        tab: Entity<Tab>,
    },
    Renomear(PathBuf),
    Mover(PathBuf),
    NovaPasta,
    Apagar(PathBuf),
}

/// Para quem vale a consulta salva: a conexão, o banco ou todas (o arquivo guarda só os metadados).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Destino {
    Conexao,
    Banco,
    Todas,
}

/// O estado de um diálogo: os campos de texto e a escolha de destino (só em "Salvar").
pub(super) struct Dialogo {
    acao: Acao,
    win: WeakEntity<MainWindow>,
    /// Conexão e banco da aba em que o diálogo foi aberto (`None` quando não há).
    alias: Option<String>,
    banco: Option<String>,
    /// Nome do arquivo (ou da pasta, em "Nova pasta" use o campo `pasta`).
    nome: Entity<InputState>,
    /// Pasta relativa à raiz (vazia é a raiz). Em "Nova pasta", o nome da pasta nova.
    pasta: Entity<InputState>,
    destino: Destino,
    /// Conexão e banco que o arquivo ligado já tinha (em "Salvar com outro nome" depois de um
    /// conflito): valem na confirmação até a pessoa mexer no seletor de destino.
    escopo_inicial: Option<(Option<String>, Option<String>)>,
    /// A pessoa já mudou a escolha de destino neste diálogo?
    mexeu_no_seletor: bool,
    erro: Option<SharedString>,
}

impl Dialogo {
    /// `escopo` é a conexão e o banco da aba (`alias`, `banco`); `iniciais` são o nome e a pasta
    /// que os campos já mostram.
    fn new(
        acao: Acao,
        win: WeakEntity<MainWindow>,
        escopo: (Option<String>, Option<String>),
        iniciais: (String, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (nome_inicial, pasta_inicial) = iniciais;
        let nome = cx.new(|cx| InputState::new(window, cx).placeholder("nome da consulta").default_value(nome_inicial));
        let pasta =
            cx.new(|cx| InputState::new(window, cx).placeholder("pasta (vazio = raiz)").default_value(pasta_inicial));
        let (alias, banco) = escopo;
        Dialogo {
            acao,
            win,
            alias,
            banco,
            nome,
            pasta,
            destino: Destino::Todas,
            escopo_inicial: None,
            mexeu_no_seletor: false,
            erro: None,
        }
    }

    /// Faz o diálogo partir do escopo que o arquivo ligado já tinha no cabeçalho.
    fn definir_escopo_inicial(&mut self, escopo: (Option<String>, Option<String>)) {
        self.destino = match (&escopo.0, &escopo.1) {
            (Some(_), _) => Destino::Conexao,
            (None, Some(_)) => Destino::Banco,
            (None, None) => Destino::Todas,
        };
        self.escopo_inicial = Some(escopo);
    }

    /// Valida o que é de tela e manda a operação para a janela. O diálogo fecha logo depois de
    /// mandar: o resultado (salvo, ou o motivo de não ter salvo) aparece depois, como aviso.
    pub(super) fn confirmar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.erro = None;
        let nome = self.nome.read(cx).value().trim().to_string();
        let pasta = self.pasta.read(cx).value().trim().trim_matches('/').to_string();
        let win = self.win.clone();
        match self.acao.clone() {
            Acao::Apagar(relativo) => {
                _ = win.update(cx, |w, cx| w.aplicar_apagar(relativo, window, cx));
                window.close_dialog(cx);
            }
            Acao::NovaPasta => {
                if pasta.is_empty() {
                    return self.recusar("Informe o nome da pasta.", cx);
                }
                _ = win.update(cx, |w, cx| w.aplicar_nova_pasta(PathBuf::from(&pasta), window, cx));
                window.close_dialog(cx);
            }
            Acao::Renomear(de) => {
                if nome.is_empty() {
                    return self.recusar("Informe o novo nome.", cx);
                }
                let pasta_de = de.parent().map(Path::to_path_buf).unwrap_or_default();
                let para = pasta_de.join(com_extensao_sql(&nome));
                _ = win.update(cx, |w, cx| w.aplicar_mover(de, para, window, cx));
                window.close_dialog(cx);
            }
            Acao::Mover(de) => {
                let Some(arquivo) = de.file_name() else { return self.recusar("Arquivo inválido.", cx) };
                let para = PathBuf::from(&pasta).join(arquivo);
                _ = win.update(cx, |w, cx| w.aplicar_mover(de, para, window, cx));
                window.close_dialog(cx);
            }
            Acao::Salvar { tab } => {
                if nome.is_empty() {
                    return self.recusar("Dê um nome à consulta.", cx);
                }
                let arquivo = com_extensao_sql(&nome);
                let relativo = PathBuf::from(&pasta).join(&arquivo);
                let inicial = if self.mexeu_no_seletor { None } else { self.escopo_inicial.clone() };
                let (conexao, banco) = if let Some(escopo) = inicial {
                    escopo
                } else {
                    let (alias, banco_da_aba) = (self.alias.clone(), self.banco.clone());
                    match (self.destino, alias, banco_da_aba) {
                        (Destino::Todas, _, _) => (None, None),
                        (Destino::Conexao, Some(alias), _) => (Some(alias), None),
                        (Destino::Banco, _, Some(banco)) => (None, Some(banco)),
                        (Destino::Conexao, None, _) => {
                            return self.recusar("Esta aba não está numa conexão salva: escolha Todas.", cx);
                        }
                        (Destino::Banco, _, None) => {
                            return self.recusar("Esta aba não tem banco escolhido: escolha outro destino.", cx);
                        }
                    }
                };
                // o formato do arquivo só aceita letras, números e _ . - $ nos metadados
                for valor in conexao.iter().chain(banco.iter()) {
                    if !valor_valido(valor) {
                        let texto = format!(
                            "O nome “{valor}” não cabe no formato do arquivo (letras, números e _ . - $). Escolha Todas."
                        );
                        return self.recusar(&texto, cx);
                    }
                }
                // o SQL é o do momento da confirmação: o que for digitado depois fica como alteração
                let sql = tab.read(cx).sql_do_editor(cx);
                let texto = match tab.read(cx).texto_do_arquivo(&sql) {
                    Ok(texto) => texto,
                    Err(e) => return self.recusar(&format!("Não foi possível preparar a consulta: {e}"), cx),
                };
                _ = win.update(cx, |w, cx| w.salvar_nova(tab, relativo, (texto, sql), (conexao, banco), window, cx));
                window.close_dialog(cx);
            }
        }
    }

    fn recusar(&mut self, texto: &str, cx: &mut Context<Self>) {
        self.erro = Some(texto.to_string().into());
        cx.notify();
    }
}

impl Render for Dialogo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let mut corpo = div().flex().flex_col().gap_3().text_size(px(13.));
        match &self.acao {
            Acao::Apagar(relativo) => {
                corpo = corpo.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.warn)
                                .child(format!("Apagar “{}”?", relativo.display())),
                        )
                        .child(
                            div()
                                .text_color(p.mut_)
                                .child("O arquivo sai do disco e não há lixeira. Ele não vai para o git sozinho."),
                        ),
                );
            }
            Acao::NovaPasta => {
                corpo = corpo.child(campo("Nome da pasta (use / para criar dentro de outra)", &self.pasta, &p))
            }
            Acao::Renomear(_) => corpo = corpo.child(campo("Novo nome", &self.nome, &p)),
            Acao::Mover(_) => corpo = corpo.child(campo("Pasta de destino (vazio = raiz)", &self.pasta, &p)),
            Acao::Salvar { .. } => {
                let dialogo = cx.entity();
                let escolha = segmented(
                    "salvar-destino",
                    &[(Destino::Conexao, "Esta conexão"), (Destino::Banco, "Este banco"), (Destino::Todas, "Todas")],
                    self.destino,
                    &p,
                    move |destino, _, cx| {
                        dialogo.update(cx, |d, cx| {
                            d.destino = destino;
                            d.mexeu_no_seletor = true;
                            d.erro = None;
                            cx.notify();
                        });
                    },
                );
                corpo = corpo
                    .child(campo("Nome", &self.nome, &p))
                    .child(campo("Pasta (vazio = raiz)", &self.pasta, &p))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_size(px(12.)).text_color(p.mut_).child("Vale para"))
                            .child(escolha),
                    );
            }
        }
        corpo.children(self.erro.clone().map(|erro| div().text_color(p.err).text_size(px(12.5)).child(erro)))
    }
}

/// Rótulo acima de um campo de texto.
fn campo(rotulo: &'static str, entrada: &Entity<InputState>, p: &Palette) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_size(px(12.)).text_color(p.mut_).child(rotulo))
        .child(Input::new(entrada))
}

impl MainWindow {
    /// Abre o diálogo da ação, com a conexão e o banco da aba ativa (para o destino de "Salvar").
    pub(super) fn abrir_dialogo(&mut self, acao: Acao, window: &mut Window, cx: &mut Context<Self>) {
        // "Salvar" usa a conexão da própria aba que será gravada; as outras ações, a da aba ativa.
        // Com arquivo ligado (conflito), o escopo inicial é o que o cabeçalho dele já tinha.
        let (conn, escopo_inicial) = match &acao {
            Acao::Salvar { tab } => {
                let tab = tab.read(cx);
                (tab.connection().clone(), escopo_do_arquivo_ligado(tab))
            }
            _ => (self.active_connection(cx), None),
        };
        let (alias, banco) = {
            let conn = conn.read(cx);
            (conn.alias.clone(), conn.info.db.clone())
        };
        let (titulo, largura, rotulo, perigo) = match &acao {
            Acao::Salvar { .. } => ("Salvar consulta", 500., "Salvar", false),
            Acao::Renomear(_) => ("Renomear consulta", 460., "Renomear", false),
            Acao::Mover(_) => ("Mover consulta", 460., "Mover", false),
            Acao::NovaPasta => ("Nova pasta", 440., "Criar", false),
            Acao::Apagar(_) => ("Apagar consulta", 460., "Apagar", true),
        };
        // Enter não apaga: só o clique confirma a exclusão
        let enter_confirma = !perigo;
        let (nome_inicial, pasta_inicial) = match &acao {
            Acao::Renomear(de) => {
                (de.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), String::new())
            }
            Acao::Mover(de) => (String::new(), de.parent().map(caminho_de_pasta).unwrap_or_default()),
            _ => (String::new(), String::new()),
        };
        let win = cx.entity().downgrade();
        let dialogo = cx.new(|cx| {
            let mut dialogo = Dialogo::new(acao, win, (alias, banco), (nome_inicial, pasta_inicial), window, cx);
            if let Some(escopo) = escopo_inicial {
                dialogo.definir_escopo_inicial(escopo);
            }
            dialogo
        });
        let (enter, clique) = (dialogo.clone(), dialogo.clone());
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (enter, clique) = (enter.clone(), clique.clone());
            let botao = if perigo {
                button("dialogo-confirmar", &p).text_color(p.err)
            } else {
                primary("dialogo-confirmar", &p)
            };
            dialog
                .title(titulo)
                .w(px(largura))
                .on_ok(move |_, window, cx| {
                    if enter_confirma {
                        enter.update(cx, |d, cx| d.confirmar(window, cx));
                    }
                    false
                })
                .child(dialogo.clone())
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("dialogo-cancelar", &p).child("Cancelar").on_click(|_, window, cx| {
                            window.close_dialog(cx);
                        }))
                        .child(
                            botao
                                .child(rotulo)
                                .on_click(move |_, window, cx| clique.update(cx, |d, cx| d.confirmar(window, cx))),
                        ),
                )
        });
    }

    /// Gravação de uma aba ligada falhou porque o arquivo mudou no disco ou sumiu. Com o arquivo
    /// ainda lá, a pessoa pode recarregar; sem ele, só cabe salvar com outro nome.
    pub(super) fn abrir_conflito(
        &mut self,
        tab: Entity<Tab>,
        existe: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let win = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (tab_recarregar, win_recarregar) = (tab.clone(), win.clone());
            let (tab_outro, win_outro) = (tab.clone(), win.clone());
            let (titulo, aviso) = if existe {
                (
                    "A consulta mudou no disco",
                    "O arquivo foi alterado desde que a aba o abriu. Recarregar descarta o que está no editor \
                     desta aba. Salvar com outro nome cria um arquivo novo e deixa o outro como está. Nada foi gravado.",
                )
            } else {
                (
                    "A consulta sumiu do disco",
                    "O arquivo foi apagado desde que a aba o abriu. Salvar com outro nome cria um arquivo novo com o \
                     texto desta aba. Nada foi gravado.",
                )
            };
            dialog
                .title(titulo)
                .w(px(520.))
                .child(div().text_size(px(13.)).child(aviso))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("conflito-cancelar", &p).child("Cancelar").on_click(|_, window, cx| {
                            window.close_dialog(cx);
                        }))
                        .child(button("conflito-outro", &p).child("Salvar com outro nome…").on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                                _ = win_outro.update(cx, |w, cx| {
                                    w.abrir_dialogo(Acao::Salvar { tab: tab_outro.clone() }, window, cx)
                                });
                            },
                        ))
                        .children(existe.then(move || {
                            primary("conflito-recarregar", &p).child("Recarregar").on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                _ = win_recarregar.update(cx, |w, cx| {
                                    w.recarregar_do_disco(tab_recarregar.clone(), window, cx)
                                });
                            })
                        })),
                )
        });
    }

    /// "Recarregar" do aviso de conflito: lê o arquivo de novo e troca o texto da aba.
    fn recarregar_do_disco(&mut self, tab: Entity<Tab>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((raiz, relativo)) = tab.read(cx).arquivo.as_ref().map(|l| (l.raiz.clone(), l.relativo.clone())) else {
            return;
        };
        self.em_segundo_plano(
            move || ConsultasSalvas::abrir(&raiz)?.ler(&relativo),
            move |this, resultado, window, cx| match resultado {
                Ok(documento) => tab.update(cx, |t, cx| t.recarregar_arquivo(documento, window, cx)),
                Err(e) => this.toast_ativa(format!("Não foi possível recarregar: {}", motivo_arquivo(&e)), window, cx),
            },
            window,
            cx,
        );
    }

    /// Grava uma aba sem arquivo como arquivo novo e a liga a ele. Nunca sobrescreve.
    /// `conteudo` é (texto do arquivo, SQL do editor que ele representa: a base da comparação
    /// de alterações). `metadados` é a (conexão, banco) que o arquivo grava no cabeçalho de escopo.
    pub(super) fn salvar_nova(
        &mut self,
        tab: Entity<Tab>,
        relativo: PathBuf,
        conteudo: (String, String),
        metadados: (Option<String>, Option<String>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (texto, base) = conteudo;
        let (conexao, banco) = metadados;
        let Some(pasta) = self.consultas.pasta.clone() else {
            self.toast_ativa("Escolha uma pasta de consultas antes de salvar.".into(), window, cx);
            return;
        };
        let destino = relativo.clone();
        self.em_segundo_plano(
            move || -> Result<(PathBuf, Documento), mygui_db::saved_queries::Erro> {
                let arquivos = ConsultasSalvas::abrir(&pasta)?;
                let documento = arquivos.criar(&destino, &texto, conexao.as_deref(), banco.as_deref())?;
                Ok((arquivos.raiz().to_path_buf(), documento))
            },
            move |this, resultado, window, cx| match resultado {
                Ok((raiz, documento)) => {
                    tab.update(cx, |t, cx| t.ligar_arquivo(raiz, documento, base, cx));
                    this.recarregar_consultas(cx);
                    let aviso = format!("Consulta salva em {}", relativo.display());
                    tab.update(cx, |t, cx| t.toast(aviso, window, cx));
                }
                Err(mygui_db::saved_queries::Erro::JaExiste) => this.toast_ativa(
                    "Já existe uma consulta com este nome nesta pasta. Escolha outro nome.".into(),
                    window,
                    cx,
                ),
                Err(e) => this.toast_ativa(format!("Não foi possível salvar: {}", motivo_arquivo(&e)), window, cx),
            },
            window,
            cx,
        );
    }

    /// "Nova pasta": cria uma pasta vazia dentro da pasta das consultas.
    pub(super) fn aplicar_nova_pasta(&mut self, relativo: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pasta) = self.consultas.pasta.clone() else { return };
        self.em_segundo_plano(
            move || ConsultasSalvas::abrir(&pasta)?.criar_pasta(&relativo),
            move |this, resultado, window, cx| match resultado {
                Ok(()) => this.recarregar_consultas(cx),
                Err(e) => {
                    this.toast_ativa(format!("Não foi possível criar a pasta: {}", motivo_arquivo(&e)), window, cx)
                }
            },
            window,
            cx,
        );
    }
}

/// O escopo que o arquivo ligado à aba já tinha no cabeçalho, se houver arquivo.
fn escopo_do_arquivo_ligado(tab: &Tab) -> Option<(Option<String>, Option<String>)> {
    tab.arquivo.as_ref().map(|ligacao| (ligacao.documento.conexao.clone(), ligacao.documento.banco.clone()))
}

/// O caminho da pasta de um arquivo relativo, com `/`, para o campo de destino.
fn caminho_de_pasta(pasta: &Path) -> String {
    super::consultas::caminho_texto(pasta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AnyWindowHandle, Bounds, TestAppContext, WindowBounds, WindowOptions, point, px, size};
    use mygui_db::{ConnInfo, SavedConnection};

    use super::super::Home;

    fn abrir_janela(
        cx: &mut TestAppContext,
        url: &str,
        alias: Option<&str>,
    ) -> (tempfile::TempDir, AnyWindowHandle, Entity<MainWindow>) {
        let dir = tempfile::tempdir().unwrap();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = ConnInfo::from_url(url).unwrap();
                let saved = alias
                    .map(|alias| vec![SavedConnection { alias: alias.into(), info: info.clone() }])
                    .unwrap_or_default();
                let home = Home { alias: alias.map(Into::into), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "select 1", window, cx))
            })
            .unwrap()
        });
        (dir, handle, view)
    }

    struct SalvarNoTeste<'a> {
        escopo: (Option<&'a str>, Option<&'a str>),
        inicial: Option<(Option<&'a str>, Option<&'a str>)>,
        destino: Option<Destino>,
        mexeu_no_seletor: bool,
        nome: &'a str,
    }

    fn confirmar_salvar(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        view: Entity<MainWindow>,
        raiz: &Path,
        tab: Entity<Tab>,
        salvar: SalvarNoTeste<'_>,
    ) -> Entity<Dialogo> {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, _| w.consultas.pasta = Some(raiz.to_path_buf()));
            let (alias, banco) = (salvar.escopo.0.map(Into::into), salvar.escopo.1.map(Into::into));
            let inicial = salvar.inicial.map(|(conexao, banco)| (conexao.map(Into::into), banco.map(Into::into)));
            let nome = salvar.nome.to_string();
            let dialogo = view.update(cx, |_, cx| {
                let win = cx.entity().downgrade();
                cx.new(|cx| {
                    let mut dialogo =
                        Dialogo::new(Acao::Salvar { tab }, win, (alias, banco), (nome, String::new()), window, cx);
                    if let Some(escopo) = inicial {
                        dialogo.definir_escopo_inicial(escopo);
                    }
                    if let Some(destino) = salvar.destino {
                        dialogo.destino = destino;
                    }
                    dialogo.mexeu_no_seletor = salvar.mexeu_no_seletor;
                    dialogo
                })
            });
            dialogo.update(cx, |dialogo, cx| dialogo.confirmar(window, cx));
            dialogo
        })
        .unwrap()
    }

    fn conteudo(dir: &Path, nome: &str) -> String {
        std::fs::read_to_string(dir.join(nome)).unwrap()
    }

    #[gpui_kit::test]
    fn cada_destino_grava_no_disco_so_o_que_lhe_cabe(cx: &mut TestAppContext) {
        // "Este banco" grava só banco=, mesmo sem alias na conexão
        let (dir, handle, view) = abrir_janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/vendas", None);
        let tab = view.read_with(cx, |w, _| w.tabs.ativo().clone());
        confirmar_salvar(
            cx,
            handle,
            view,
            dir.path(),
            tab,
            SalvarNoTeste {
                escopo: (None, Some("vendas")),
                inicial: None,
                destino: Some(Destino::Banco),
                mexeu_no_seletor: true,
                nome: "banco",
            },
        );
        cx.run_until_parked();
        assert_eq!(conteudo(dir.path(), "banco.sql"), "-- my-gui: banco=vendas\nselect 1");

        // "Esta conexão" grava só conexao=
        let (dir, handle, view) = abrir_janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/vendas", Some("loja"));
        let tab = view.read_with(cx, |w, _| w.tabs.ativo().clone());
        confirmar_salvar(
            cx,
            handle,
            view,
            dir.path(),
            tab,
            SalvarNoTeste {
                escopo: (Some("loja"), Some("vendas")),
                inicial: None,
                destino: Some(Destino::Conexao),
                mexeu_no_seletor: true,
                nome: "conexao",
            },
        );
        cx.run_until_parked();
        assert_eq!(conteudo(dir.path(), "conexao.sql"), "-- my-gui: conexao=loja\nselect 1");

        // "Todas" não grava linha de escopo
        let (dir, handle, view) = abrir_janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/vendas", Some("loja"));
        let tab = view.read_with(cx, |w, _| w.tabs.ativo().clone());
        confirmar_salvar(
            cx,
            handle,
            view,
            dir.path(),
            tab,
            SalvarNoTeste {
                escopo: (Some("loja"), Some("vendas")),
                inicial: None,
                destino: Some(Destino::Todas),
                mexeu_no_seletor: true,
                nome: "todas",
            },
        );
        cx.run_until_parked();
        assert_eq!(conteudo(dir.path(), "todas.sql"), "select 1");
    }

    #[gpui_kit::test]
    fn faltando_alias_ou_banco_recusa_com_a_mensagem_e_nada_e_gravado(cx: &mut TestAppContext) {
        let (dir, handle, view) = abrir_janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/vendas", None);
        let tab = view.read_with(cx, |w, _| w.tabs.ativo().clone());
        let dialogo = confirmar_salvar(
            cx,
            handle,
            view,
            dir.path(),
            tab,
            SalvarNoTeste {
                escopo: (None, Some("vendas")),
                inicial: None,
                destino: Some(Destino::Conexao),
                mexeu_no_seletor: true,
                nome: "sem_alias",
            },
        );
        cx.run_until_parked();
        assert_eq!(
            dialogo.read_with(cx, |d, _| d.erro.as_ref().map(ToString::to_string)),
            Some("Esta aba não está numa conexão salva: escolha Todas.".into())
        );
        assert!(!dir.path().join("sem_alias.sql").exists());

        let (dir, handle, view) = abrir_janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/", Some("loja"));
        let tab = view.read_with(cx, |w, _| w.tabs.ativo().clone());
        let dialogo = confirmar_salvar(
            cx,
            handle,
            view,
            dir.path(),
            tab,
            SalvarNoTeste {
                escopo: (Some("loja"), None),
                inicial: None,
                destino: Some(Destino::Banco),
                mexeu_no_seletor: true,
                nome: "sem_banco",
            },
        );
        cx.run_until_parked();
        assert_eq!(
            dialogo.read_with(cx, |d, _| d.erro.as_ref().map(ToString::to_string)),
            Some("Esta aba não tem banco escolhido: escolha outro destino.".into())
        );
        assert!(!dir.path().join("sem_banco.sql").exists());
    }

    #[gpui_kit::test]
    fn salvar_com_outro_nome_parte_do_escopo_do_arquivo_ligado(cx: &mut TestAppContext) {
        let (dir, handle, view) = abrir_janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/atual", Some("atual"));
        std::fs::write(dir.path().join("original.sql"), "-- my-gui: conexao=loja banco=vendas\nselect 1").unwrap();
        let (raiz, documento) = {
            let consultas = ConsultasSalvas::abrir(dir.path()).unwrap();
            (consultas.raiz().to_path_buf(), consultas.ler(Path::new("original.sql")).unwrap())
        };
        let tab = view.read_with(cx, |w, _| w.tabs.ativo().clone());
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |tab, cx| tab.abrir_arquivo(raiz, "original.sql".into(), documento, None, window, cx));
        })
        .unwrap();
        let escopo = tab.read_with(cx, |tab, _| escopo_do_arquivo_ligado(tab)).unwrap();
        assert_eq!(escopo, (Some("loja".into()), Some("vendas".into())));

        // sem mexer no seletor, mantém conexão e banco do cabeçalho original
        confirmar_salvar(
            cx,
            handle,
            view.clone(),
            dir.path(),
            tab.clone(),
            SalvarNoTeste {
                escopo: (Some("atual"), Some("atual")),
                inicial: Some((Some("loja"), Some("vendas"))),
                destino: None,
                mexeu_no_seletor: false,
                nome: "copia",
            },
        );
        cx.run_until_parked();
        assert_eq!(conteudo(dir.path(), "copia.sql"), "-- my-gui: conexao=loja banco=vendas\nselect 1");

        // se mexer no seletor, vale a escolha nova
        confirmar_salvar(
            cx,
            handle,
            view,
            dir.path(),
            tab,
            SalvarNoTeste {
                escopo: (Some("atual"), Some("atual")),
                inicial: Some((Some("loja"), Some("vendas"))),
                destino: Some(Destino::Conexao),
                mexeu_no_seletor: true,
                nome: "outra",
            },
        );
        cx.run_until_parked();
        assert_eq!(conteudo(dir.path(), "outra.sql"), "-- my-gui: conexao=atual\nselect 1");
    }
}
