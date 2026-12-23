//! Consultas salvas na lateral (#34): a lista em pastas dos `.sql` da pasta escolhida, com filtro
//! por nome e escopo "esta conexão e banco" ou "todas". Abrir não executa. A leitura e a gravação
//! rodam em segundo plano; a lista relê ao abrir a tela, ao voltar o foco para a janela e no ⟳.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    div, px, uniform_list,
};
use mygui_core::consultas::{self, Arvore, Entrada, Escopo, Linha};
use mygui_db::saved_queries::{ConsultasSalvas, Erro};
use mygui_db::state_file;
use serde_json::Value;

use super::MainWindow;
use super::consultas_dialog::Acao;
use crate::connection::Connection;
use crate::tab::Tab;
use crate::theme::Palette;
use crate::widgets::{button, primary, segmented};

/// Preferência (`prefs.consultasPasta` no `state.json`) com a pasta das consultas.
pub(super) const PREF_PASTA: &str = "consultasPasta";
/// Altura de toda linha da lista (a da lateral de tabelas).
const ROW_H: f32 = 29.;

/// O que a lateral mostra: as tabelas (e objetos) do banco ou as consultas salvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Modo {
    Tabelas,
    Consultas,
}

/// O que uma leitura da pasta achou: as consultas (com o caminho relativo de cada uma, na mesma
/// ordem), as pastas (vazias inclusive) e os avisos de arquivos que não puderam entrar.
#[derive(Default)]
pub(super) struct Leitura {
    pub entradas: Vec<Entrada>,
    pub relativos: Vec<PathBuf>,
    pub pastas: Vec<String>,
    pub avisos: Vec<(String, String)>,
}

/// O estado da lateral de consultas. Vive na janela: a pasta, a última leitura que deu certo e o
/// motivo quando a pasta não pode ser lida.
pub(super) struct Painel {
    pub modo: Modo,
    /// Pasta escolhida (`prefs.consultasPasta`); `None` até a pessoa escolher uma.
    pub pasta: Option<PathBuf>,
    pub leitura: Option<Arc<Leitura>>,
    pub erro: Option<SharedString>,
    pub lendo: bool,
    pub filtro: Entity<InputState>,
    /// Mostra as consultas de todas as conexões e bancos, não só as da aba atual.
    pub todas: bool,
    pub recolhidas: HashSet<String>,
    /// Caminho da consulta sob o mouse (as ações ✎ ⇄ ✕ aparecem só com o mouse sobre a linha ou
    /// quando ela tem foco).
    hover: Option<String>,
    /// Um handle de foco estável por consulta, para a linha aparecer focada entre quadros.
    focos: RefCell<HashMap<String, FocusHandle>>,
    /// Uma leitura nova substitui a anterior: soltar a tarefa cancela a que ainda corre.
    _leitura: Task<()>,
    _filtro: Subscription,
}

impl Painel {
    pub(super) fn novo(pasta: Option<PathBuf>, window: &mut Window, cx: &mut Context<MainWindow>) -> Self {
        let filtro = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar consultas…"));
        let sub = cx.subscribe(&filtro, |_, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                cx.notify();
            }
        });
        Painel {
            modo: Modo::Tabelas,
            pasta,
            leitura: None,
            erro: None,
            lendo: false,
            filtro,
            todas: false,
            recolhidas: HashSet::new(),
            hover: None,
            focos: RefCell::new(HashMap::new()),
            _leitura: Task::ready(()),
            _filtro: sub,
        }
    }

    /// Guarda o resultado de uma leitura: a lista nova, ou o motivo de a pasta não ser lida.
    fn receber(&mut self, lido: Result<Leitura, String>) {
        self.lendo = false;
        match lido {
            Ok(leitura) => {
                self.leitura = Some(Arc::new(leitura));
                self.erro = None;
                self.hover = None;
            }
            Err(motivo) => {
                self.leitura = None;
                self.erro = Some(motivo.into());
            }
        }
    }

    /// As ações da linha aparecem com o mouse sobre ela ou quando ela tem foco.
    fn acoes_visiveis(&self, chave: &str, focado: bool) -> bool {
        focado || self.hover.as_deref() == Some(chave)
    }

    /// Atualiza a linha sob o mouse; devolve se a visibilidade das ações mudou.
    fn atualizar_hover(&mut self, chave: &str, hovered: bool) -> bool {
        let antes = self.hover.as_deref().map(str::to_string);
        if hovered {
            self.hover = Some(chave.to_string());
        } else if self.hover.as_deref() == Some(chave) {
            self.hover = None;
        }
        self.hover != antes
    }
}

/// Caminho relativo com `/` (o formato de `Entrada::pasta`), sem o nome das partes especiais.
pub(super) fn caminho_texto(caminho: &Path) -> String {
    caminho
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str().map(str::to_string),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Por que a pasta não pode ser lida, em frase para a tela. O caminho não entra na mensagem.
pub(super) fn motivo_pasta(erro: &Erro) -> String {
    match erro {
        Erro::Io(e) if e.kind() == io::ErrorKind::NotFound => "A pasta não existe mais.".into(),
        Erro::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => "Sem permissão para ler esta pasta.".into(),
        Erro::TipoInvalido => "O caminho escolhido não é uma pasta.".into(),
        outro => format!("Não foi possível ler a pasta: {outro}"),
    }
}

/// Por que uma operação em um arquivo ou pasta falhou, em frase para a tela. Não repete a
/// palavra "pasta" para um erro que é do arquivo, nem o contrário.
pub(super) fn motivo_arquivo(erro: &Erro) -> String {
    match erro {
        Erro::Io(e) if e.kind() == io::ErrorKind::NotFound => "O arquivo ou a pasta de destino não existe mais.".into(),
        Erro::Io(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            "Sem permissão para fazer isso nesta pasta.".into()
        }
        Erro::JaExiste => "Já existe um arquivo ou pasta com este nome.".into(),
        Erro::Conflito => "O arquivo mudou no disco desde que foi aberto.".into(),
        outro => outro.to_string(),
    }
}

/// Lê a pasta inteira (listagem e metadados). Roda em segundo plano.
fn ler_pasta(pasta: &Path) -> Result<Leitura, String> {
    let consultas = ConsultasSalvas::abrir(pasta).map_err(|e| motivo_pasta(&e))?;
    let lista = consultas.listar().map_err(|e| motivo_pasta(&e))?;
    let mut leitura = Leitura {
        pastas: lista.pastas.iter().map(|p| caminho_texto(p)).collect(),
        avisos: lista.avisos.iter().map(|a| (caminho_texto(&a.caminho), a.mensagem.clone())).collect(),
        ..Leitura::default()
    };
    for consulta in lista.consultas {
        leitura.relativos.push(consulta.pasta.join(&consulta.nome));
        leitura.entradas.push(Entrada {
            pasta: caminho_texto(&consulta.pasta),
            nome: consulta.nome,
            conexao: consulta.conexao,
            banco: consulta.banco,
        });
    }
    Ok(leitura)
}

/// O escopo de uma aba: a conexão e o banco em uso (para o aviso de origem, sempre).
pub(super) fn escopo_da_aba(conn: &Connection) -> Escopo {
    Escopo::Atual { conexao: conn.alias.clone(), banco: conn.info.db.clone() }
}

/// O escopo da lista: o da aba, ou tudo quando "Todas" está marcado.
pub(super) fn escopo_da_lista(conn: &Connection, todas: bool) -> Escopo {
    if todas { Escopo::Todas } else { escopo_da_aba(conn) }
}

/// Uma linha desenhada pela lista. Pastas e consultas são clicáveis; avisos não.
#[derive(Clone)]
enum Fila {
    Pasta { caminho: String, nome: String, profundidade: usize, aberta: bool },
    Consulta { relativo: PathBuf, nome: String, profundidade: usize, origem: String },
    Aviso(SharedString),
}

/// O que dizer no lugar da lista quando nenhuma consulta casa. A lista de linhas com altura fixa
/// não serve para texto de várias linhas, então esta mensagem fica acima dela.
fn mensagem_vazia(leitura: &Leitura, casam: usize) -> Option<&'static str> {
    if casam > 0 {
        None
    } else if leitura.entradas.is_empty() {
        Some("Esta pasta ainda não tem consultas. Use Ctrl+Shift+S numa aba para salvar uma.")
    } else {
        Some("Nenhuma consulta casa com o filtro ou com esta conexão. Marque Todas para ver as outras.")
    }
}

/// Rótulo curto da origem de uma consulta na lista: `conexão · banco`, ou `todas` / parte dela.
fn rotulo_origem(entrada: &Entrada) -> String {
    match (&entrada.conexao, &entrada.banco) {
        (None, None) => "todas".into(),
        (Some(c), None) => c.clone(),
        (None, Some(b)) => b.clone(),
        (Some(c), Some(b)) => format!("{c} · {b}"),
    }
}

/// A dica da linha mostra o nome inteiro da consulta e a origem.
fn dica_da_linha(nome: &str, origem: &str) -> SharedString {
    format!("{nome} · {origem}").into()
}

/// As linhas da lista para o filtro e o escopo, e quantas consultas casam.
fn filas(leitura: &Leitura, escopo: &Escopo, filtro: &str, recolhidas: &HashSet<String>) -> (Vec<Fila>, usize) {
    let Arvore { linhas, consultas: casam } =
        consultas::arvore(&leitura.entradas, &leitura.pastas, escopo, filtro, recolhidas);
    let mut out = Vec::with_capacity(linhas.len() + leitura.avisos.len());
    for linha in linhas {
        out.push(match linha {
            Linha::Pasta { caminho, nome, profundidade, aberta } => Fila::Pasta { caminho, nome, profundidade, aberta },
            Linha::Consulta { indice, profundidade } => {
                let entrada = &leitura.entradas[indice];
                Fila::Consulta {
                    relativo: leitura.relativos[indice].clone(),
                    nome: entrada.nome.clone(),
                    profundidade,
                    origem: rotulo_origem(entrada),
                }
            }
        });
    }
    out.extend(leitura.avisos.iter().map(|(caminho, mensagem)| Fila::Aviso(format!("{caminho}: {mensagem}").into())));
    (out, casam)
}

impl MainWindow {
    /// Troca o modo da lateral. Ao abrir as consultas, a pasta é relida.
    pub(super) fn set_modo(&mut self, modo: Modo, _window: &mut Window, cx: &mut Context<Self>) {
        self.consultas.modo = modo;
        if modo == Modo::Consultas {
            self.recarregar_consultas(cx);
        }
        cx.notify();
    }

    /// Comando "Consultas salvas" da paleta: abre a lateral (se estiver fechada) nas consultas.
    pub(super) fn abrir_consultas_salvas(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar {
            self.toggle_sidebar(cx);
        }
        self.set_modo(Modo::Consultas, window, cx);
    }

    /// Relê a pasta em segundo plano. Sem pasta escolhida, não faz nada.
    pub(super) fn recarregar_consultas(&mut self, cx: &mut Context<Self>) {
        let Some(pasta) = self.consultas.pasta.clone() else { return };
        self.consultas.lendo = true;
        self.consultas._leitura = cx.spawn(async move |this, cx| {
            let lido = cx.background_spawn(async move { ler_pasta(&pasta) }).await;
            _ = this.update(cx, |this, cx| {
                this.consultas.receber(lido);
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Dobra ou abre uma pasta da lista.
    pub(super) fn alternar_pasta(&mut self, caminho: String, cx: &mut Context<Self>) {
        if !self.consultas.recolhidas.remove(&caminho) {
            self.consultas.recolhidas.insert(caminho);
        }
        cx.notify();
    }

    /// Pede a pasta das consultas ao sistema e a grava nas preferências.
    pub(super) fn escolher_pasta(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pedir_pasta(None, window, cx);
    }

    /// Pede a pasta e, escolhida uma, abre o diálogo de salvar para a mesma aba.
    fn escolher_pasta_para_salvar(&mut self, tab: Entity<Tab>, window: &mut Window, cx: &mut Context<Self>) {
        self.pedir_pasta(Some(tab), window, cx);
    }

    fn pedir_pasta(&mut self, salvar_depois: Option<Entity<Tab>>, window: &mut Window, cx: &mut Context<Self>) {
        let escolha = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Escolher pasta de consultas".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let pasta = match escolha.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(pasta) = pasta else { return };
            _ = this.update_in(cx, |this, window, cx| {
                this.definir_pasta(pasta, window, cx);
                if let Some(tab) = salvar_depois
                    && this.tabs.itens().contains(&tab)
                {
                    this.abrir_dialogo(Acao::Salvar { tab }, window, cx);
                }
            });
        })
        .detach();
    }

    /// Grava a pasta em `prefs.consultasPasta` e relê. Sem `HOME` não há onde gravar: vale só nesta
    /// sessão, e a aba ativa avisa.
    fn definir_pasta(&mut self, pasta: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.state_path.clone() {
            let valor = Value::String(pasta.to_string_lossy().into_owned());
            if let Err(e) = state_file::set_pref(&path, PREF_PASTA, valor) {
                self.toast_ativa(format!("A pasta vale nesta sessão; não foi gravada: {e}"), window, cx);
            }
        }
        // a lista da pasta antiga não pode continuar clicável contra a nova
        self.consultas.pasta = Some(pasta);
        self.consultas.recolhidas.clear();
        self.consultas.hover = None;
        self.consultas.focos.borrow_mut().clear();
        self.consultas.leitura = None;
        self.consultas.erro = None;
        self.recarregar_consultas(cx);
    }

    /// Mostra uma mensagem rápida na aba ativa.
    pub(super) fn toast_ativa(&mut self, texto: String, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab().clone();
        tab.update(cx, |t, cx| t.toast(texto, window, cx));
    }

    /// Roda uma operação de arquivos em segundo plano e depois, na janela, faz o `depois`.
    pub(super) fn em_segundo_plano<T: Send + 'static>(
        &mut self,
        trabalho: impl FnOnce() -> Result<T, Erro> + Send + 'static,
        depois: impl FnOnce(&mut Self, Result<T, Erro>, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let resultado = cx.background_spawn(async move { trabalho() }).await;
            _ = this.update_in(cx, |this, window, cx| depois(this, resultado, window, cx));
        })
        .detach();
    }

    /// Abre a consulta numa aba nova da conexão atual, sem executar. Se o arquivo diz outra
    /// conexão ou banco, a aba fica na atual e o aviso vai para a faixa do arquivo.
    pub(super) fn abrir_consulta(&mut self, relativo: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pasta) = self.consultas.pasta.clone() else { return };
        // a conexão é a do clique: se a pessoa trocar de aba enquanto o arquivo é lido, nada muda
        let conn = self.active_connection(cx);
        let escopo = escopo_da_aba(conn.read(cx));
        cx.spawn_in(window, async move |this, cx| {
            let lido = cx
                .background_spawn(async move {
                    let arquivos = ConsultasSalvas::abrir(&pasta)?;
                    let documento = arquivos.ler(&relativo)?;
                    Ok::<_, Erro>((arquivos.raiz().to_path_buf(), relativo, documento))
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| match lido {
                Ok((raiz, relativo, documento)) => {
                    let origem = Entrada {
                        nome: String::new(),
                        pasta: String::new(),
                        conexao: documento.conexao.clone(),
                        banco: documento.banco.clone(),
                    };
                    let aviso = consultas::aviso_de_origem(&origem, &escopo);
                    let tab = this.open_tab("", conn, window, cx);
                    tab.update(cx, |t, cx| t.abrir_arquivo(raiz, relativo, documento, aviso, window, cx));
                }
                Err(e) => {
                    this.toast_ativa(format!("Não foi possível abrir a consulta: {}", motivo_arquivo(&e)), window, cx)
                }
            });
        })
        .detach();
    }

    /// Ctrl+Shift+S: a aba ligada grava no próprio arquivo; sem arquivo, pede nome, pasta e escopo.
    pub(super) fn salvar_aba(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.active_tab().clone();
        if tab.read(cx).arquivo.is_some() {
            self.gravar_arquivo_da_aba(tab, window, cx);
        } else if self.consultas.pasta.is_none() {
            // sem pasta não há para onde salvar: escolhe-se a pasta antes de pedir o nome; escolhida
            // uma, o diálogo de salvar abre sozinho para esta mesma aba
            self.toast_ativa("Escolha a pasta das consultas primeiro.".into(), window, cx);
            self.escolher_pasta_para_salvar(tab, window, cx);
        } else {
            self.abrir_dialogo(Acao::Salvar { tab }, window, cx);
        }
    }

    /// Grava a aba ligada no próprio arquivo. Se o arquivo mudou no disco, pergunta o que fazer.
    pub(super) fn gravar_arquivo_da_aba(&mut self, tab: Entity<Tab>, window: &mut Window, cx: &mut Context<Self>) {
        if !tab.read(cx).pronta_para_salvar() {
            return;
        }
        let Some((documento, sql, raiz)) = tab.read(cx).documento_para_salvar(cx) else { return };
        let corpo = match tab.read(cx).texto_do_arquivo(&sql) {
            Ok(corpo) => corpo,
            Err(e) => {
                self.toast_ativa(format!("Não foi possível preparar a consulta: {e}"), window, cx);
                return;
            }
        };
        // "nada a salvar" só quando nem o SQL nem a linha do gráfico diferem do disco
        let base_mudou = tab.read(cx).arquivo.as_ref().is_some_and(|l| consultas::modificado(&sql, &l.base));
        let disco_difere = consultas::modificado(corpo.trim_end(), documento.sql.trim_end());
        if !base_mudou && !disco_difere {
            self.toast_ativa("Nada a salvar: a aba não tem alterações".into(), window, cx);
            return;
        }
        let mut doc = documento;
        doc.sql = corpo;
        tab.update(cx, |t, cx| t.inicio_salvar(cx));
        let sql_gravado = sql;
        let relativo = tab.read(cx).arquivo.as_ref().map(|l| l.relativo.clone()).unwrap_or_default();
        let raiz_da_conferencia = raiz.clone();
        self.em_segundo_plano(
            move || ConsultasSalvas::abrir(&raiz)?.salvar(&doc),
            move |this, resultado, window, cx| match resultado {
                Ok(novo) => {
                    tab.update(cx, |t, cx| {
                        t.fim_salvar(Some((novo, sql_gravado)), cx);
                        t.toast("Consulta salva", window, cx);
                    });
                    this.recarregar_consultas(cx);
                }
                Err(Erro::Conflito) => {
                    tab.update(cx, |t, cx| t.fim_salvar(None, cx));
                    this.conferir_conflito(tab, raiz_da_conferencia, relativo, window, cx);
                }
                Err(e) => {
                    tab.update(cx, |t, cx| t.fim_salvar(None, cx));
                    let texto = format!("Não foi possível salvar: {}", motivo_arquivo(&e));
                    tab.update(cx, |t, cx| t.toast(texto, window, cx));
                }
            },
            window,
            cx,
        );
    }

    /// Depois de um conflito de gravação, vê em segundo plano se o arquivo ainda existe. Se não
    /// existe, a janela de conflito só oferece salvar com outro nome (não há o que recarregar).
    fn conferir_conflito(
        &mut self,
        tab: Entity<Tab>,
        raiz: PathBuf,
        relativo: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.em_segundo_plano(
            move || {
                // só "não existe" conta como sumido; qualquer outro erro (codificação, metadados,
                // tamanho) quer dizer que o arquivo está lá, e "Recarregar" mostra o motivo
                let lido = ConsultasSalvas::abrir(&raiz).and_then(|c| c.ler(&relativo));
                let existe = !matches!(lido, Err(Erro::Io(e)) if e.kind() == io::ErrorKind::NotFound);
                Ok(existe)
            },
            move |this, resultado, window, cx| match resultado {
                Ok(existe) => this.abrir_conflito(tab, existe, window, cx),
                Err(e) => {
                    let texto = format!("Não foi possível verificar o arquivo: {}", motivo_arquivo(&e));
                    tab.update(cx, |t, cx| t.toast(texto, window, cx));
                }
            },
            window,
            cx,
        );
    }

    /// Renomear ou mover um arquivo do app: a lista relê e as abas que mostram o arquivo o seguem.
    pub(super) fn aplicar_mover(&mut self, de: PathBuf, para: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pasta) = self.consultas.pasta.clone() else { return };
        let (origem, destino) = (de.clone(), para.clone());
        self.em_segundo_plano(
            move || {
                let consultas = ConsultasSalvas::abrir(&pasta)?;
                consultas.mover(&origem, &destino)?;
                Ok(consultas.raiz().to_path_buf())
            },
            move |this, resultado, window, cx| match resultado {
                Ok(raiz) => {
                    for tab in this.tabs.itens().to_vec() {
                        tab.update(cx, |t, cx| {
                            if t.mostra_arquivo(&raiz, &de) {
                                t.reapontar_arquivo(&de, &para, cx);
                            }
                        });
                    }
                    this.recarregar_consultas(cx);
                }
                Err(e) => this.toast_ativa(format!("Não foi possível mover: {}", motivo_arquivo(&e)), window, cx),
            },
            window,
            cx,
        );
    }

    /// Apaga um arquivo do app (já confirmado). As abas que o mostravam ficam desligadas, com o texto.
    pub(super) fn aplicar_apagar(&mut self, relativo: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pasta) = self.consultas.pasta.clone() else { return };
        let alvo = relativo.clone();
        self.em_segundo_plano(
            move || {
                let consultas = ConsultasSalvas::abrir(&pasta)?;
                consultas.apagar(&alvo)?;
                Ok(consultas.raiz().to_path_buf())
            },
            move |this, resultado, window, cx| match resultado {
                Ok(raiz) => {
                    for tab in this.tabs.itens().to_vec() {
                        tab.update(cx, |t, cx| {
                            if t.mostra_arquivo(&raiz, &relativo) {
                                t.desligar_arquivo(cx);
                            }
                        });
                    }
                    this.recarregar_consultas(cx);
                    this.toast_ativa("Consulta apagada".into(), window, cx);
                }
                Err(e) => this.toast_ativa(format!("Não foi possível apagar: {}", motivo_arquivo(&e)), window, cx),
            },
            window,
            cx,
        );
    }

    /// A linha da lateral de consultas. Com a pasta ainda não escolhida ou sem leitura, mostra o
    /// motivo no lugar da lista.
    pub(super) fn render_consultas(
        &self,
        width: f32,
        escopo: &Escopo,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let painel = &self.consultas;
        let filtro = painel.filtro.read(cx).value().to_string();
        let mut body = div().flex_1().min_h_0().flex().flex_col();
        let rodape: SharedString;
        match (&painel.pasta, &painel.leitura, &painel.erro) {
            (None, _, _) => {
                rodape = "sem pasta".into();
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .text_size(px(12.5))
                        .text_color(p.mut_)
                        .child(
                            "As consultas salvas ficam em arquivos .sql numa pasta sua, que dá para versionar no git.",
                        )
                        .child(
                            primary("consultas-escolher", p)
                                .child("Escolher pasta…")
                                .on_click(cx.listener(|this, _, window, cx| this.escolher_pasta(window, cx))),
                        ),
                );
            }
            (Some(_), _, Some(erro)) => {
                rodape = "erro".into();
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .text_size(px(12.5))
                        .child(div().text_color(p.err).child(erro.clone()))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    button("consultas-outra", p)
                                        .child("Escolher outra…")
                                        .on_click(cx.listener(|this, _, window, cx| this.escolher_pasta(window, cx))),
                                )
                                .child(
                                    button("consultas-tentar", p)
                                        .child("Tentar de novo")
                                        .on_click(cx.listener(|this, _, _, cx| this.recarregar_consultas(cx))),
                                ),
                        ),
                );
            }
            (Some(_), None, None) => {
                rodape = "lendo…".into();
                body = body.child(div().p_3().text_size(px(12.5)).text_color(p.mut_).child("Lendo a pasta…"));
            }
            (Some(_), Some(leitura), None) => {
                let (linhas, casam) = filas(leitura, escopo, &filtro, &painel.recolhidas);
                rodape = format!(
                    "{casam} consulta(s){}",
                    if leitura.avisos.is_empty() {
                        String::new()
                    } else {
                        format!(" · {} aviso(s)", leitura.avisos.len())
                    }
                )
                .into();
                if let Some(texto) = mensagem_vazia(leitura, casam) {
                    body = body.child(div().px(px(10.)).py_2().text_size(px(12.)).text_color(p.mut_).child(texto));
                }
                body = body.child(self.lista_consultas(linhas, p, width, cx));
            }
        }
        let win = cx.entity();
        let todas = painel.todas;
        let escopo_chave = segmented(
            "consultas-escopo",
            &[(false, "Esta conexão"), (true, "Todas")],
            todas,
            p,
            move |marcado, _, cx| {
                win.update(cx, |w, cx| {
                    w.consultas.todas = marcado;
                    cx.notify();
                })
            },
        );
        // quebra de linha: na lateral estreita, os botões descem em vez de sair da área
        let mut acoes = div().flex().flex_wrap().items_center().gap_2().px_2().pb_2().child(escopo_chave);
        if painel.pasta.is_some() {
            acoes = acoes
                .child(
                    button("consultas-nova-pasta", p)
                        .tooltip(|window, cx| Tooltip::new("Nova pasta dentro da pasta de consultas").build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.abrir_dialogo(Acao::NovaPasta, window, cx);
                        }))
                        .child("＋ pasta"),
                )
                .child(
                    button("consultas-trocar", p)
                        .tooltip(|window, cx| Tooltip::new("Trocar a pasta das consultas").build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| this.escolher_pasta(window, cx)))
                        .child("Pasta…"),
                );
        }
        let filtro_linha =
            div().flex().items_center().gap_2().p_2().child(div().flex_1().child(Input::new(&painel.filtro))).child(
                button("consultas-reler", p)
                    .tooltip(|window, cx| Tooltip::new("Ler a pasta de novo").build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.recarregar_consultas(cx)))
                    .child("⟳"),
            );
        let mut_ = p.mut_;
        div()
            .relative()
            .flex()
            .flex_col()
            .w(px(width))
            .flex_none()
            .min_h_0()
            .bg(p.bg2)
            .border_r_1()
            .border_color(p.line)
            .child(super::sidebar::selector(self.consultas.modo, cx.entity(), p))
            .child(filtro_linha)
            .child(acoes)
            .child(body)
            .child(
                div()
                    .px(px(10.))
                    .py_1()
                    .text_size(px(12.))
                    .text_color(mut_)
                    .border_t_1()
                    .border_color(p.line)
                    .child(rodape),
            )
            .child(super::sidebar::resize_handle(p, cx))
            .into_any_element()
    }

    /// A lista virtualizada: só as linhas visíveis são desenhadas.
    fn lista_consultas(&self, linhas: Vec<Fila>, p: &Palette, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let (hover, mut_, fg, err) = (p.bg3, p.mut_, p.fg, p.err);
        let mono = Palette::mono(cx);
        // o nome e a origem dividem a largura; a origem não come mais que isso
        let origem_w = width * 0.3;
        let focos: Vec<Option<FocusHandle>> = linhas
            .iter()
            .map(|linha| match linha {
                Fila::Consulta { relativo, .. } => {
                    let chave = caminho_texto(relativo);
                    let mut mapa = self.consultas.focos.borrow_mut();
                    Some(mapa.entry(chave).or_insert_with(|| cx.focus_handle()).clone())
                }
                _ => None,
            })
            .collect();
        uniform_list(
            "consultas",
            linhas.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                range
                    .map(|i| match linhas[i].clone() {
                        Fila::Pasta { caminho, nome, profundidade, aberta } => div()
                            .id(("pasta", i))
                            .h(px(ROW_H))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl(px(10. + 12. * profundidade as f32))
                            .pr(px(10.))
                            .text_size(px(12.5))
                            .cursor_pointer()
                            .hover(|s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| this.alternar_pasta(caminho.clone(), cx)))
                            .child(div().w(px(12.)).flex_none().text_color(mut_).child(if aberta {
                                "▾"
                            } else {
                                "▸"
                            }))
                            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(nome)),
                        Fila::Consulta { relativo, nome, profundidade, origem } => {
                            let chave = caminho_texto(&relativo);
                            let foco = focos[i].clone().unwrap_or_else(|| cx.focus_handle());
                            let focado = foco.is_focused(window);
                            let mostrar_acoes = this.consultas.acoes_visiveis(&chave, focado);
                            let dica = dica_da_linha(&nome, &origem);
                            let (abrir, renomear, mover, apagar) =
                                (relativo.clone(), relativo.clone(), relativo.clone(), relativo);
                            let chave_hover = chave.clone();
                            div()
                                .id(("consulta", i))
                                .h(px(ROW_H))
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .pl(px(10. + 12. * profundidade as f32 + 12.))
                                .pr(px(6.))
                                .font_family(mono.clone())
                                .text_size(px(12.))
                                .cursor_pointer()
                                .hover(|s| s.bg(hover))
                                .track_focus(&foco)
                                .tab_index(0)
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if this.consultas.atualizar_hover(&chave_hover, *hovered) {
                                        cx.notify();
                                    }
                                }))
                                .tooltip(move |window, cx| Tooltip::new(dica.clone()).build(window, cx))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.abrir_consulta(abrir.clone(), window, cx)
                                }))
                                .child(div().flex_1().min_w_0().truncate().child(nome))
                                .child(
                                    div()
                                        .flex_none()
                                        .max_w(px(origem_w))
                                        .min_w_0()
                                        .text_color(mut_)
                                        .truncate()
                                        .child(origem),
                                )
                                .when(mostrar_acoes, |d| {
                                    d.child(icone(
                                        ("renomear", i),
                                        "✎",
                                        "Renomear",
                                        mut_,
                                        fg,
                                        hover,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.abrir_dialogo(Acao::Renomear(renomear.clone()), window, cx);
                                        }),
                                    ))
                                    .child(icone(
                                        ("mover", i),
                                        "⇄",
                                        "Mover para outra pasta",
                                        mut_,
                                        fg,
                                        hover,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.abrir_dialogo(Acao::Mover(mover.clone()), window, cx);
                                        }),
                                    ))
                                    .child(icone(
                                        ("apagar", i),
                                        "✕",
                                        "Apagar a consulta",
                                        mut_,
                                        err,
                                        hover,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.abrir_dialogo(Acao::Apagar(apagar.clone()), window, cx);
                                        }),
                                    ))
                                })
                        }
                        Fila::Aviso(texto) => div()
                            .id(("aviso", i))
                            .h(px(ROW_H))
                            .w_full()
                            .flex()
                            .items_center()
                            .px(px(10.))
                            .text_size(px(12.))
                            .text_color(err)
                            .tooltip({
                                let texto = texto.clone();
                                move |window, cx| Tooltip::new(texto.clone()).build(window, cx)
                            })
                            .child(div().flex_1().min_w_0().truncate().child(texto)),
                    })
                    .collect()
            }),
        )
        .flex_1()
        .into_any_element()
    }
}

/// Um ícone clicável da linha (renomear, mover, apagar), com dica.
fn icone(
    id: (&'static str, usize),
    simbolo: &'static str,
    dica: &'static str,
    cor: gpui_kit::Hsla,
    cor_hover: gpui_kit::Hsla,
    fundo: gpui_kit::Hsla,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .px(px(4.))
        .rounded(px(4.))
        .text_color(cor)
        .hover(move |s| s.bg(fundo).text_color(cor_hover))
        .tooltip(move |window, cx| Tooltip::new(dica).build(window, cx))
        .on_click(on_click)
        .child(simbolo)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    fn entrada(nome: &str, pasta: &str, conexao: Option<&str>, banco: Option<&str>) -> Entrada {
        Entrada {
            nome: nome.into(),
            pasta: pasta.into(),
            conexao: conexao.map(Into::into),
            banco: banco.map(Into::into),
        }
    }

    fn leitura_com(entradas: Vec<Entrada>, relativos: Vec<&str>) -> Leitura {
        Leitura {
            entradas,
            relativos: relativos.into_iter().map(PathBuf::from).collect(),
            pastas: vec![],
            avisos: vec![("x.sql".into(), "Limite de 5000 arquivos SQL atingido".into())],
        }
    }

    #[test]
    fn lista_mostra_so_o_escopo_e_avisa_quando_nada_casa() {
        let leitura = leitura_com(vec![entrada("a", "", Some("loja"), None)], vec!["a.sql"]);
        let atual = Escopo::Atual { conexao: Some("prod".into()), banco: None };
        let (linhas, casam) = filas(&leitura, &atual, "", &HashSet::new());
        assert_eq!(casam, 0);
        assert!(mensagem_vazia(&leitura, casam).is_some_and(|t| t.contains("Marque Todas")));
        assert!(matches!(linhas.last(), Some(Fila::Aviso(texto)) if texto.contains("x.sql: Limite")));
        // com Todas, a mesma consulta aparece com a origem dela
        let (linhas, casam) = filas(&leitura, &Escopo::Todas, "", &HashSet::new());
        assert_eq!(casam, 1);
        assert!(
            matches!(&linhas[0], Fila::Consulta { nome, origem, profundidade: 0, .. } if nome == "a" && origem == "loja")
        );
    }

    #[test]
    fn pasta_vazia_diz_como_salvar_a_primeira_consulta() {
        let leitura = Leitura::default();
        let (linhas, casam) = filas(&leitura, &Escopo::Todas, "", &HashSet::new());
        assert_eq!(casam, 0);
        assert!(linhas.is_empty());
        assert!(mensagem_vazia(&leitura, casam).is_some_and(|t| t.contains("Ctrl+Shift+S")));
        // com consultas e nenhuma casando, a mensagem muda: não é a pasta vazia
        let leitura = leitura_com(vec![entrada("a", "", Some("loja"), None)], vec!["a.sql"]);
        let atual = Escopo::Atual { conexao: Some("prod".into()), banco: None };
        let (_, casam) = filas(&leitura, &atual, "", &HashSet::new());
        assert!(mensagem_vazia(&leitura, casam).is_some_and(|t| !t.contains("Ctrl+Shift+S")));
        // com alguma casando, não há mensagem
        let (_, casam) = filas(&leitura, &Escopo::Todas, "", &HashSet::new());
        assert_eq!(mensagem_vazia(&leitura, casam), None);
    }

    #[test]
    fn rotulo_da_origem_junta_conexao_e_banco() {
        assert_eq!(rotulo_origem(&entrada("a", "", None, None)), "todas");
        assert_eq!(rotulo_origem(&entrada("a", "", Some("loja"), None)), "loja");
        assert_eq!(rotulo_origem(&entrada("a", "", None, Some("vendas"))), "vendas");
        assert_eq!(rotulo_origem(&entrada("a", "", Some("loja"), Some("vendas"))), "loja · vendas");
    }

    #[test]
    fn motivo_distingue_os_casos_e_nao_traz_o_caminho() {
        let sumiu = Erro::Io(io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(motivo_pasta(&sumiu), "A pasta não existe mais.");
        let negada = Erro::Io(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(motivo_pasta(&negada), "Sem permissão para ler esta pasta.");
        assert_eq!(motivo_pasta(&Erro::TipoInvalido), "O caminho escolhido não é uma pasta.");
        // erro de arquivo não fala em pasta que sumiu
        assert_eq!(motivo_arquivo(&sumiu), "O arquivo ou a pasta de destino não existe mais.");
        assert_eq!(motivo_arquivo(&Erro::JaExiste), "Já existe um arquivo ou pasta com este nome.");
        assert_eq!(motivo_arquivo(&Erro::Conflito), "O arquivo mudou no disco desde que foi aberto.");
    }

    /// O fluxo de uma aba ligada pela janela: abrir sem executar, gravar, arquivo apagado por fora,
    /// arquivo com bytes que não são UTF-8 e salvar uma aba nova. Cada passo roda até a fila vazar.
    #[gpui_kit::test]
    fn abrir_gravar_e_conflitos_passam_pela_janela(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, point, px, size};
        use mygui_db::{ConnInfo, SavedConnection};

        use super::super::Home;

        let dir = tempfile::tempdir().unwrap();
        let raiz = ConsultasSalvas::abrir(dir.path()).unwrap().raiz().to_path_buf();
        std::fs::write(raiz.join("consulta.sql"), "select 1").unwrap();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test:senha-sintetica@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info.clone() }];
                let home = Home { alias: Some("a".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "", window, cx))
            })
            .unwrap()
        });
        let dialogo_aberto =
            |cx: &mut TestAppContext| cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx)).unwrap();

        // 1. abrir: a aba nova fica ligada ao arquivo, com o SQL dele, e nada é executado
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.consultas.pasta = Some(raiz.clone());
                w.abrir_consulta(PathBuf::from("consulta.sql"), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let aba = view.read_with(cx, |w, _| w.tabs.ativo().clone());
        assert_eq!(view.read_with(cx, |w, _| w.tabs.itens().len()), 2);
        assert!(aba.read_with(cx, |t, _| t.arquivo.is_some() && !t.is_running()));
        assert_eq!(aba.read_with(cx, |t, app| t.sql_do_editor(app)), "select 1");

        // 2. gravar: o disco recebe o texto novo e a aba fica limpa
        cx.update_window(handle, |_, window, cx| {
            aba.update(cx, |t, cx| t.set_sql("select 2", window, cx));
            view.update(cx, |w, cx| w.gravar_arquivo_da_aba(aba.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let no_disco = ConsultasSalvas::abrir(&raiz).unwrap().ler(Path::new("consulta.sql")).unwrap();
        assert_eq!(no_disco.sql.trim(), "select 2");
        assert!(!aba.read_with(cx, |t, _| t.modificado_arquivo));

        // 3. arquivo apagado por fora: nada é recriado, o texto fica e a janela de conflito abre
        std::fs::remove_file(raiz.join("consulta.sql")).unwrap();
        cx.update_window(handle, |_, window, cx| {
            aba.update(cx, |t, cx| t.set_sql("select 3", window, cx));
            view.update(cx, |w, cx| w.gravar_arquivo_da_aba(aba.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!raiz.join("consulta.sql").exists());
        assert!(aba.read_with(cx, |t, _| t.pronta_para_salvar()));
        assert_eq!(aba.read_with(cx, |t, app| t.sql_do_editor(app)), "select 3");
        assert!(dialogo_aberto(cx));

        // 4. arquivo com bytes que não são UTF-8: o diálogo abre e os bytes ficam como estavam
        cx.update_window(handle, |_, window, cx| window.close_dialog(cx)).unwrap();
        std::fs::write(raiz.join("consulta.sql"), b"\xff\xfe nao e utf-8").unwrap();
        cx.update_window(handle, |_, window, cx| {
            aba.update(cx, |t, cx| t.set_sql("select 4", window, cx));
            view.update(cx, |w, cx| w.gravar_arquivo_da_aba(aba.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read(raiz.join("consulta.sql")).unwrap(), b"\xff\xfe nao e utf-8");
        assert!(dialogo_aberto(cx));

        // 5. aba sem arquivo: "Salvar" cria o arquivo e a aba termina ligada a ele, limpa
        cx.update_window(handle, |_, window, cx| window.close_dialog(cx)).unwrap();
        // a base do arquivo novo é o texto do editor no momento de salvar, como na janela real
        let nova = cx
            .update_window(handle, |_, window, cx| view.update(cx, |w, cx| w.new_tab("select 5", window, cx)))
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                let conteudo = ("select 5".to_string(), "select 5".to_string());
                w.salvar_nova(nova.clone(), PathBuf::from("nova.sql"), conteudo, (None, None), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(raiz.join("nova.sql")).unwrap().trim(), "select 5");
        assert!(nova.read_with(cx, |t, _| t.arquivo.is_some() && !t.modificado_arquivo));
    }

    #[gpui_kit::test]
    fn salvar_sem_pasta_abre_o_dialogo_depois_de_escolher_e_cancelar_nao_faz_nada(cx: &mut TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::{AppContext as _, Bounds, WindowBounds, WindowOptions, point, px, size};
        use mygui_db::{ConnInfo, SavedConnection};

        use super::super::Home;

        let dir = tempfile::tempdir().unwrap();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(900.), px(650.))))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test:senha-sintetica@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info.clone() }];
                let home = Home { alias: Some("a".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "select 1", window, cx))
            })
            .unwrap()
        });
        let dialogo_aberto =
            |cx: &mut TestAppContext| cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx)).unwrap();

        // sem pasta: Ctrl+Shift+S pede a pasta; cancelar não abre nada
        assert!(!dialogo_aberto(cx));
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.salvar_aba(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|_| None);
        cx.run_until_parked();
        assert!(!dialogo_aberto(cx));
        assert!(view.read_with(cx, |w, _| w.consultas.pasta.is_none()));

        // escolhida a pasta, grava a preferência e abre o diálogo de salvar desta aba
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.salvar_aba(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|_| Some(vec![dir.path().to_path_buf()]));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |w, _| w.consultas.pasta.clone()), Some(dir.path().to_path_buf()));
        assert!(dialogo_aberto(cx));
    }

    #[gpui_kit::test]
    fn acoes_da_consulta_aparecem_so_com_mouse_ou_foco(cx: &mut TestAppContext) {
        use gpui_kit::{AppContext as _, WindowOptions};
        use mygui_db::{ConnInfo, SavedConnection};

        use super::super::Home;

        let (_, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test:senha-sintetica@127.0.0.1:1/db_a").unwrap();
                let saved = vec![SavedConnection { alias: "a".into(), info: info.clone() }];
                let home = Home { alias: Some("a".into()), info };
                cx.new(|cx| MainWindow::for_test(home, saved, true, "select 1", window, cx))
            })
            .unwrap()
        });
        let chave = "consulta.sql";
        assert!(!view.read_with(cx, |w, _| w.consultas.acoes_visiveis(chave, false)));
        assert!(view.read_with(cx, |w, _| w.consultas.acoes_visiveis(chave, true)));
        assert!(cx.update(|cx| view.update(cx, |w, _| w.consultas.atualizar_hover(chave, true))));
        assert!(view.read_with(cx, |w, _| w.consultas.acoes_visiveis(chave, false)));
        assert!(!view.read_with(cx, |w, _| w.consultas.acoes_visiveis("outra.sql", false)));
        assert!(cx.update(|cx| view.update(cx, |w, _| w.consultas.atualizar_hover(chave, false))));
        assert!(!view.read_with(cx, |w, _| w.consultas.acoes_visiveis(chave, false)));
        assert_eq!(dica_da_linha("consulta_longa.sql", "loja · vendas"), "consulta_longa.sql · loja · vendas");
    }

    #[test]
    fn ler_pasta_traz_consultas_pastas_vazias_e_avisos() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("vazia")).unwrap();
        std::fs::create_dir(dir.path().join("rel")).unwrap();
        std::fs::write(dir.path().join("rel/loja.sql"), "-- my-gui: conexao=loja\nselect 1").unwrap();
        std::fs::write(dir.path().join("global.sql"), "select 2").unwrap();
        let leitura = ler_pasta(dir.path()).unwrap();
        assert_eq!(leitura.pastas, ["rel", "vazia"]);
        assert_eq!(leitura.relativos, [PathBuf::from("global.sql"), PathBuf::from("rel/loja.sql")]);
        assert_eq!(leitura.entradas[1].pasta, "rel");
        assert_eq!(leitura.entradas[1].conexao.as_deref(), Some("loja"));
        assert!(leitura.avisos.is_empty());
        // pasta que sumiu: o motivo em frase, sem o caminho
        let sumida = dir.path().join("sumiu");
        assert_eq!(ler_pasta(&sumida).err().as_deref(), Some("A pasta não existe mais."));
    }

    #[test]
    fn caminho_texto_usa_barra_e_ignora_as_partes_que_nao_sao_nomes() {
        assert_eq!(caminho_texto(Path::new("a/b")), "a/b");
        assert_eq!(caminho_texto(Path::new("./a/./b")), "a/b");
        assert_eq!(caminho_texto(Path::new("")), "");
    }
}
