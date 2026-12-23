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
        Dialogo { acao, win, alias, banco, nome, pasta, destino: Destino::Todas, erro: None }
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
                let (alias, banco_da_aba) = (self.alias.clone(), self.banco.clone());
                let (conexao, banco) = match (self.destino, alias, banco_da_aba) {
                    (Destino::Todas, _, _) => (None, None),
                    (Destino::Conexao, Some(alias), _) => (Some(alias), None),
                    (Destino::Banco, Some(alias), Some(banco)) => (Some(alias), Some(banco)),
                    (Destino::Conexao, None, _) => {
                        return self.recusar("Esta aba não está numa conexão salva: escolha Todas.", cx);
                    }
                    (Destino::Banco, _, _) => {
                        return self.recusar("Esta aba não tem banco escolhido: escolha outro destino.", cx);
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
        // "Salvar" usa a conexão da própria aba que será gravada; as outras ações, a da aba ativa
        let conn = match &acao {
            Acao::Salvar { tab } => tab.read(cx).connection().clone(),
            _ => self.active_connection(cx),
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
        let dialogo = cx.new(|cx| Dialogo::new(acao, win, (alias, banco), (nome_inicial, pasta_inicial), window, cx));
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

/// O caminho da pasta de um arquivo relativo, com `/`, para o campo de destino.
fn caminho_de_pasta(pasta: &Path) -> String {
    super::consultas::caminho_texto(pasta)
}
