//! Comparar schemas (#37): escolhe origem e destino, lê os dois bancos em segundo plano e mostra
//! as diferenças e o script. O script altera só o DESTINO, para ficar igual à ORIGEM. Esta tela só
//! LÊ: "Abrir em nova aba" abre a aba no destino sem executar nada.
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EntityId, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, ListHorizontalSizingBehavior, ParentElement,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, UniformListScrollHandle, Window, actions, div,
    px, uniform_list,
};
use mygui_core::schema_compare::{
    Classe, Comparacao, Detalhe, Filtro, Linha, Mudanca, arvore, classificar_script, comparar,
};
use mygui_db::state_file::Environment;
use mygui_db::{ConnInfo, DbError, DbResult, Leitura, Session, kill_query};

use super::MainWindow;
use crate::connection::Connection;
use crate::tab::{ExplainStatement, RunScript, RunStatement};
use crate::theme::Palette;
use crate::widgets::{MenuTrigger, button, primary, select_box};

actions!(schemas_compare, [FecharComparacao]);

/// Atalhos da tela: F5 e Ctrl+Enter só revelam o editor coberto (ver `revelar_aba`), nunca executam.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f5", RunStatement, Some("SchemaCompare")),
        KeyBinding::new(secondary!("enter"), RunStatement, Some("SchemaCompare")),
        KeyBinding::new(secondary!("e"), ExplainStatement, Some("SchemaCompare")),
        KeyBinding::new(secondary!("shift-enter"), RunScript, Some("SchemaCompare")),
        // o Input do filtro não tem Ctrl+Enter próprio: sem isto ele viraria `PressEnter`
        KeyBinding::new(secondary!("enter"), RunStatement, Some("SchemaCompare > Input")),
        KeyBinding::new("escape", FecharComparacao, Some("SchemaCompare")),
    ]);
}

/// Altura de toda linha das listas (a da lateral).
const ROW_H: f32 = 22.;
/// Tamanho da fonte do script.
const TAMANHO_SCRIPT: f32 = 13.;
/// Altura máxima de um grupo de avisos (cinco linhas): passando disso, ele rola por dentro.
const ALTURA_AVISOS: f32 = 5. * ROW_H;
/// Bancos de sistema: a leitura os recusa (ver `schema_read::banco_de_sistema`), então não entram nas
/// listas. Mesmos nomes de lá, que é privado.
const BANCOS_DE_SISTEMA: [&str; 4] = ["mysql", "information_schema", "performance_schema", "sys"];
/// Quanto a leitura de um lado pode levar, no total, antes de ser cancelada.
const LIMITE: Duration = Duration::from_secs(120);
/// Primeiro intervalo entre os `KILL QUERY` repetidos de um cancelamento; dobra a cada rodada.
const INTERVALO_KILL: Duration = Duration::from_millis(250);
/// Teto do intervalo entre os `KILL QUERY`: a leitura pode durar, e o kill continua pedindo.
const INTERVALO_MAX: Duration = Duration::from_secs(4);
/// Passo das esperas: dentro de cada intervalo do `KILL` (para a leitura que termina soltar o laço
/// logo) e entre as conferências do fechamento do túnel.
const PASSO_ESPERA: Duration = Duration::from_millis(100);
/// Fases da leitura de um lado, para mostrar o progresso.
const CONECTANDO: u8 = 0;
const LENDO: u8 = 1;

/// Destino aberto por esta tela, por (alias, banco): o mesmo que `MainWindow::targets`.
type Chave = (String, String);

fn chave(escolha: &Escolha) -> Chave {
    (escolha.alias.clone().unwrap_or_default(), escolha.db.clone().unwrap_or_default())
}

/// Controle de uma leitura: o id da conexão de leitura (para o `KILL QUERY`), a fase e os sinais de
/// cancelamento, de tempo esgotado e de fim. Cada lado tem o seu.
pub(super) struct Controle {
    info: ConnInfo,
    id: AtomicU32,
    fase: AtomicU8,
    cancelado: AtomicBool,
    expirou: AtomicBool,
    terminou: AtomicBool,
    /// Laços de `KILL QUERY` ainda rodando (contados antes de a thread nascer): o túnel só fecha
    /// depois deles.
    kills: AtomicU32,
}

impl Controle {
    fn novo(info: ConnInfo) -> Arc<Self> {
        Arc::new(Self {
            info,
            id: AtomicU32::new(0),
            fase: AtomicU8::new(CONECTANDO),
            cancelado: AtomicBool::new(false),
            expirou: AtomicBool::new(false),
            terminou: AtomicBool::new(false),
            kills: AtomicU32::new(0),
        })
    }

    fn ativa(&self) -> bool {
        !self.terminou.load(Ordering::SeqCst)
    }

    /// Leitura parada e sem `KILL QUERY` em curso: nada mais usa o túnel dela.
    fn encerrada(&self) -> bool {
        !self.ativa() && self.kills.load(Ordering::SeqCst) == 0
    }

    /// Marca o cancelamento; `true` se foi esta chamada que marcou.
    fn marcar(&self) -> bool {
        !self.cancelado.swap(true, Ordering::SeqCst)
    }

    /// Cancela a leitura sem esperar: o laço de `KILL QUERY` roda em outra thread. O laço é contado
    /// antes de a thread nascer, para o fechamento do túnel nunca ver a leitura parada sem ele.
    fn cancelar(self: &Arc<Self>) {
        if self.marcar() {
            self.kills.fetch_add(1, Ordering::SeqCst);
            let controle = self.clone();
            std::thread::spawn(move || controle.laco_de_kill());
        }
    }

    /// Cancela e espera o laço de `KILL QUERY`, até a leitura terminar. Usado ao fechar o app, onde o
    /// tempo é limitado por `run_bounded`.
    fn cancelar_bloqueante(&self) {
        if self.marcar() {
            self.kills.fetch_add(1, Ordering::SeqCst);
            self.laco_de_kill();
        }
    }

    fn laco_de_kill(&self) {
        self.laco(|id| kill_query(&self.info, id), std::thread::sleep);
    }

    /// Repete o `KILL QUERY` até a leitura terminar, com intervalo crescente até `INTERVALO_MAX`. Não
    /// há limite de tentativas: enquanto a leitura roda, o túnel dela não pode fechar. Um kill entre
    /// duas consultas do `ler_banco` não pega nada, por isso a repetição. `matar` e `dormir` vêm de
    /// fora para o teste; a espera anda em passos de `PASSO_ESPERA`.
    fn laco(&self, mut matar: impl FnMut(u32) -> DbResult<()>, mut dormir: impl FnMut(Duration)) {
        let mut intervalo = INTERVALO_KILL;
        while !self.terminou.load(Ordering::SeqCst) {
            let id = self.id.load(Ordering::SeqCst);
            if id != 0 {
                // um kill que falha (servidor fora do ar, por exemplo) só espera a próxima rodada
                _ = matar(id);
            }
            let mut esperado = Duration::ZERO;
            while esperado < intervalo && !self.terminou.load(Ordering::SeqCst) {
                let passo = PASSO_ESPERA.min(intervalo - esperado);
                dormir(passo);
                esperado += passo;
            }
            intervalo = (intervalo * 2).min(INTERVALO_MAX);
        }
        self.kills.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Marca a leitura como terminada ao sair de escopo. Vale também quando a tarefa é descartada sem
/// rodar (a tela solta o lado antes de ela começar) e quando a leitura entra em pânico: sem isso, o
/// laço de `KILL` nunca pararia.
struct Terminou(Arc<Controle>);

impl Drop for Terminou {
    fn drop(&mut self) {
        self.0.terminou.store(true, Ordering::SeqCst);
    }
}

/// A leitura de um lado, para rodar em segundo plano. O `Terminou` vai junto no futuro.
fn leitura_em_segundo_plano(controle: Arc<Controle>, db: String) -> impl Future<Output = Result<Leitura, DbError>> {
    let terminou = Terminou(controle.clone());
    async move {
        let _terminou = terminou;
        ler(&controle, &db)
    }
}

/// Lê o banco numa sessão própria, que fecha ao sair (com a conexão e o túnel dela). Não abre
/// conexão nem manda consulta depois do cancelamento.
fn ler(controle: &Controle, db: &str) -> Result<Leitura, DbError> {
    if controle.cancelado.load(Ordering::SeqCst) {
        return Err(DbError::Cancelled);
    }
    let mut sessao = Session::connect(&controle.info)?;
    controle.id.store(sessao.connection_id(), Ordering::SeqCst);
    if controle.cancelado.load(Ordering::SeqCst) {
        return Err(DbError::Cancelled);
    }
    controle.fase.store(LENDO, Ordering::SeqCst);
    sessao.ler_banco_cancelavel(db, &|| controle.cancelado.load(Ordering::SeqCst))
}

/// Conexão e banco escolhidos para um lado. `alias` `None` é a conexão da URL (`MYGUI_DSN`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Escolha {
    alias: Option<String>,
    db: Option<String>,
}

/// O que a conexão era na hora da leitura: se mudar até "Abrir em nova aba", o script não vale.
/// A senha fica de fora (ela muda com o pedido e não define o destino).
#[derive(Clone, PartialEq, Eq)]
struct Instantanea {
    info: ConnInfo,
    read_only: bool,
    ambiente: Environment,
}

fn instantanea(conn: &Connection) -> Instantanea {
    Instantanea {
        info: ConnInfo { password: None, ..(*conn.info).clone() },
        read_only: conn.read_only,
        ambiente: conn.environment,
    }
}

/// Situação de um lado da comparação.
#[derive(Clone)]
enum Situacao {
    Parada,
    AguardandoSenha,
    Lendo(Arc<Controle>),
    Lida(Arc<Leitura>),
    Falhou(String),
    Cancelada,
    Expirou,
}

/// Um lado: a escolha, o destino aberto (`Connection`, que dá a senha e a lista de bancos), o que
/// ele era na leitura e a situação. Soltar o lado cancela a leitura dele.
pub(super) struct Lado {
    escolha: Escolha,
    conn: Entity<Connection>,
    /// O destino foi aberto por esta tela (ainda não existia em `targets`): a comparação o guarda
    /// em `criados` e o solta ao fechar, se nenhuma aba o usar.
    criado: bool,
    snapshot: Option<Instantanea>,
    situacao: Situacao,
    _observa: Subscription,
    _tarefas: Vec<Task<()>>,
}

impl Drop for Lado {
    fn drop(&mut self) {
        if let Situacao::Lendo(controle) = &self.situacao {
            controle.cancelar();
        }
    }
}

/// O script classificado e a linha mais longa dele. Calculado uma vez por comparação: a tecla do
/// filtro só refaz a árvore.
struct Roteiro {
    linhas: Vec<(Classe, String)>,
    /// Índice da linha mais longa: o `uniform_list` mede a rolagem horizontal por ela.
    linha_mais_longa: usize,
}

impl Roteiro {
    fn de(script: &str) -> Self {
        let linhas = classificar_script(script);
        Self { linha_mais_longa: indice_da_linha_mais_longa(&linhas), linhas }
    }
}

/// Árvore e script já prontos para desenhar: refeitos quando a comparação chega, o filtro muda ou um
/// chip é clicado, e não a cada repintura.
struct Vista {
    /// A comparação que deu esta vista: se a atual for outra, o roteiro é refeito.
    comparacao: Arc<Comparacao>,
    linhas: Arc<Vec<Linha>>,
    roteiro: Arc<Roteiro>,
}

/// Leituras soltas por uma tela fechada (ou trocada) que ainda rodam ou têm `KILL QUERY` em curso.
/// Ficam na janela, não na tela: a próxima tela que fechar espera por elas antes de fechar um túnel.
pub(super) type LeiturasSoltas = Arc<Mutex<Vec<Arc<Controle>>>>;

/// Há leitura solta ainda lendo ou com `KILL QUERY` em curso? Tira do registro as que terminaram.
fn leituras_pendentes(soltas: &LeiturasSoltas) -> bool {
    let mut lista = soltas.lock().unwrap_or_else(PoisonError::into_inner);
    lista.retain(|c| !c.encerrada());
    !lista.is_empty()
}

/// Fecha os túneis só quando nenhuma leitura solta roda mais (`pendentes`): um laço de `KILL` ainda em
/// curso abriria outro `ssh` depois do fechamento. Espera com `passo` entre as conferências, sem
/// limite; depois `fechar` confere cada túnel e o fecha.
async fn fechar_tuneis_quando_livres<Espera: Future<Output = ()>>(
    pendentes: impl Fn() -> bool,
    tuneis: &[Arc<ConnInfo>],
    mut passo: impl FnMut() -> Espera,
    mut fechar: impl FnMut(&Arc<ConnInfo>),
) {
    while pendentes() {
        passo().await;
    }
    for info in tuneis {
        fechar(info);
    }
}

/// Cancelamentos das leituras soltas, para o encerramento do app (com prazo, em `run_bounded`).
pub(super) fn jobs_de_cancelamento_soltas(soltas: &LeiturasSoltas) -> Vec<Box<dyn FnOnce() + Send>> {
    let lista = soltas.lock().unwrap_or_else(PoisonError::into_inner);
    lista
        .iter()
        .filter(|c| !c.encerrada())
        .map(|controle| {
            let controle = controle.clone();
            Box::new(move || controle.cancelar_bloqueante()) as Box<dyn FnOnce() + Send>
        })
        .collect()
}

/// Estado da tela "Comparar schemas". `geracao` muda a cada troca, nova leitura e cancelamento:
/// resultado de outra geração é descartado.
pub(super) struct Comparar {
    origem: Lado,
    destino: Lado,
    /// Destinos que a tela abriu (ver `Lado::criado`).
    criados: Vec<Chave>,
    /// Leituras iniciadas nesta comparação, inclusive as já paradas: uma leitura cancelada pode ainda
    /// estar com o `KILL QUERY` rodando, e o túnel só fecha depois dele.
    leituras: Vec<Arc<Controle>>,
    /// Aba em que a tela abriu: se a ativa mudar, a tela sai.
    aba: EntityId,
    geracao: u64,
    comparando: bool,
    comparacao: Option<Arc<Comparacao>>,
    vista: Option<Vista>,
    /// Linha da árvore cujo antes e depois aparecem inteiros no painel.
    selecionada: Option<usize>,
    aviso: Option<String>,
    /// Os avisos da leitura (os que não escondem nada) abertos. Recolhidos a cada nova comparação.
    avisos_abertos: bool,
    /// Rolagem da lista do script: a vertical e a horizontal (pela linha mais longa).
    script_scroll: UniformListScrollHandle,
    mudanca: Option<Mudanca>,
    filtro: Entity<InputState>,
    _filtro: Subscription,
    _compara: Task<()>,
    foco: FocusHandle,
}

impl Comparar {
    /// Leituras que ainda não terminaram (lidas ou paradas) ou cujo `KILL QUERY` ainda roda.
    fn controles(&self) -> Vec<Arc<Controle>> {
        self.leituras.iter().filter(|c| !c.encerrada()).cloned().collect()
    }

    /// Cancelamentos das leituras em curso, para o encerramento do app (com prazo, em `run_bounded`).
    pub(super) fn jobs_de_cancelamento(&self) -> Vec<Box<dyn FnOnce() + Send>> {
        self.controles()
            .into_iter()
            .map(|controle| Box::new(move || controle.cancelar_bloqueante()) as Box<dyn FnOnce() + Send>)
            .collect()
    }

    fn lado(&self, i: usize) -> &Lado {
        if i == 0 { &self.origem } else { &self.destino }
    }

    fn lado_mut(&mut self, i: usize) -> &mut Lado {
        if i == 0 { &mut self.origem } else { &mut self.destino }
    }

    /// Para as leituras e descarta o resultado: outra escolha ou outra comparação.
    fn parar(&mut self) {
        self.geracao += 1;
        self.comparando = false;
        self.comparacao = None;
        self.vista = None;
        self.selecionada = None;
        self.aviso = None;
        for i in 0..2 {
            let lado = self.lado_mut(i);
            if let Situacao::Lendo(controle) = &lado.situacao {
                controle.cancelar();
            }
            lado.situacao = Situacao::Parada;
        }
    }
}

/// Cores da tela, copiadas para as listas (que pedem dados próprios).
#[derive(Clone, Copy)]
struct Cores {
    fg: gpui_kit::Hsla,
    mut_: gpui_kit::Hsla,
    ok: gpui_kit::Hsla,
    err: gpui_kit::Hsla,
    warn: gpui_kit::Hsla,
    selecao: gpui_kit::Hsla,
}

impl Cores {
    fn de(p: &Palette) -> Self {
        Self { fg: p.fg, mut_: p.mut_, ok: p.ok, err: p.err, warn: p.warn, selecao: p.bg3 }
    }

    fn mudanca(&self, m: Mudanca) -> gpui_kit::Hsla {
        match m {
            Mudanca::Criado => self.ok,
            Mudanca::Removido => self.err,
            Mudanca::Alterado => self.warn,
        }
    }
}

/// Texto de um rótulo de conexão ou banco.
fn rotulo_escolha(e: &Escolha) -> String {
    match (&e.alias, &e.db) {
        (Some(a), Some(d)) => format!("{a} / {d}"),
        (Some(a), None) => format!("{a} / (sem banco)"),
        (None, Some(d)) => format!("URL / {d}"),
        (None, None) => "URL / (sem banco)".into(),
    }
}

/// Frase do resumo: o que mudou. Quem o script altera está no rótulo do destino, no topo.
fn resumo(comparacao: &Comparacao) -> String {
    if comparacao.iguais() {
        return if comparacao.incompleta() {
            "Nenhuma diferença no que foi lido. Parte dos objetos ficou de fora (veja os avisos).".into()
        } else {
            "Os bancos são iguais: nenhuma diferença nas tabelas, views e rotinas.".into()
        };
    }
    let [criados, removidos, alterados] = comparacao.contagem();
    format!("{criados} criado(s), {removidos} removido(s), {alterados} alterado(s) no destino.")
}

/// Índice da linha mais longa do script (por caracteres). O `uniform_list` mede a largura da rolagem
/// horizontal por essa linha, então ela cabe inteira.
fn indice_da_linha_mais_longa(script: &[(Classe, String)]) -> usize {
    script.iter().enumerate().max_by_key(|(_, (_, texto))| texto.chars().count()).map_or(0, |(i, _)| i)
}

/// Avisos da leitura em dois grupos: os que escondem remoções ou deixam a leitura incompleta (sempre
/// visíveis) e os demais (recolhidos atrás de um clique).
fn separar_avisos(comparacao: &Comparacao) -> (Vec<String>, Vec<String>) {
    let mut sempre: Vec<String> = aviso_incompleta(&comparacao.omitidos).into_iter().collect();
    if comparacao.sem_removidos {
        sempre.push(
            "Um aviso da leitura não diz o que ficou de fora: as tabelas, views e rotinas removidas foram \
             escondidas. O script ainda pode ter DROP de coluna, índice ou FK: revise antes de usar."
                .into(),
        );
    }
    let recolhidos = comparacao.avisos.iter().chain(comparacao.dif.avisos.iter()).cloned().collect();
    (sempre, recolhidos)
}

/// Os bancos que o seletor oferece: sem os de sistema, que a leitura recusa.
fn bancos_escolhiveis(bancos: &[String]) -> Vec<&String> {
    bancos.iter().filter(|banco| !BANCOS_DE_SISTEMA.contains(&banco.as_str())).collect()
}

fn texto_situacao(situacao: &Situacao, comparando: bool, lido: bool) -> String {
    match situacao {
        Situacao::Parada if lido => "Lido".into(),
        Situacao::Parada => "Ainda não lido".into(),
        Situacao::AguardandoSenha => "Aguardando a senha da conexão…".into(),
        Situacao::Lendo(c) => match c.fase.load(Ordering::SeqCst) {
            CONECTANDO => "Conectando…".into(),
            _ => "Lendo o banco…".into(),
        },
        Situacao::Lida(_) if comparando => "Lido; comparando…".into(),
        Situacao::Lida(_) => "Lido".into(),
        Situacao::Falhou(motivo) => format!("Falhou: {motivo}"),
        Situacao::Cancelada => "Cancelado".into(),
        Situacao::Expirou => format!("Tempo esgotado ({} s)", LIMITE.as_secs()),
    }
}

impl MainWindow {
    /// Abre a tela com a conexão e o banco da aba nos dois lados.
    pub fn open_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // a tela do editor de tabela cobre a aba: a comparação não abre por baixo dela (nem a tira do rascunho)
        if self.editor_na_aba_ativa() {
            self.avisar_editor("Feche o editor de tabela antes de abrir a comparação de schemas.", cx);
            return;
        }
        self.map = None;
        self.close_server_panel(cx);
        self.fechar_comparacao(cx);
        let conn = self.active_connection(cx);
        let info = conn.read(cx).info.clone();
        let escolha = Escolha { alias: conn.read(cx).alias.clone(), db: info.db.clone().filter(|d| !d.is_empty()) };
        let origem = self.lado_em(0, escolha.clone(), cx);
        let destino = self.lado_em(1, escolha, cx);
        let criados: Vec<Chave> =
            [&origem, &destino].into_iter().filter(|l| l.criado).map(|l| chave(&l.escolha)).collect();
        let filtro = cx.new(|cx| InputState::new(window, cx).placeholder("filtrar objetos…"));
        let _filtro = cx.subscribe(&filtro, |w: &mut MainWindow, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                w.atualizar_vista(cx);
            }
        });
        let foco = cx.focus_handle();
        let aba = self.active_tab().entity_id();
        self.schemas = Some(Comparar {
            origem,
            destino,
            criados,
            leituras: Vec::new(),
            aba,
            geracao: 0,
            comparando: false,
            comparacao: None,
            vista: None,
            selecionada: None,
            aviso: None,
            avisos_abertos: false,
            script_scroll: UniformListScrollHandle::new(),
            mudanca: None,
            filtro,
            _filtro,
            _compara: Task::ready(()),
            foco: foco.clone(),
        });
        foco.focus(window, cx);
        cx.notify();
    }

    /// A tela está aberta?
    pub(super) fn comparacao_aberta(&self) -> bool {
        self.schemas.is_some()
    }

    /// Recado de um pedido recusado no topo da comparação (quando ela está na frente da aba).
    pub(super) fn avisar_comparacao(&mut self, texto: &str, cx: &mut Context<Self>) {
        if let Some(cmp) = self.schemas.as_mut() {
            cmp.aviso = Some(texto.into());
        }
        cx.notify();
    }

    /// O recado que a comparação mostra no topo (para os testes das outras telas da janela).
    #[cfg(test)]
    pub(crate) fn aviso_comparacao_para_teste(&self) -> Option<String> {
        self.schemas.as_ref()?.aviso.clone()
    }

    /// Fecha a tela: cancela as leituras, solta os destinos que ela abriu e nenhuma aba usa, e fecha
    /// os túneis que ficaram sem uso. Devolve se havia tela.
    pub(super) fn fechar_comparacao(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(cmp) = self.schemas.take() else { return false };
        let Comparar { origem, destino, criados, leituras, .. } = cmp;
        // soltar os lados cancela as leituras deles (ver `Lado::drop`); só depois disso o que ainda
        // roda vai para o registro da janela, que o fechamento dos túneis espera
        drop(origem);
        drop(destino);
        {
            let mut soltas = self.leituras_soltas.lock().unwrap_or_else(PoisonError::into_inner);
            soltas.retain(|c| !c.encerrada());
            soltas.extend(leituras.into_iter().filter(|c| !c.encerrada()));
        }
        self.soltar_criados(criados, cx);
        true
    }

    /// A tela é da aba em que abriu: se a ativa mudou, ela sai (sem executar nada).
    pub(super) fn check_comparacao(&mut self, cx: &mut Context<Self>) {
        let aba = self.active_tab().entity_id();
        if self.schemas.as_ref().is_some_and(|c| c.aba != aba) {
            self.fechar_comparacao(cx);
        }
    }

    /// Abre (ou reusa) o destino de (alias, banco) e observa a conexão: a senha que chega reinicia a
    /// leitura do lado que esperava por ela.
    fn lado_em(&mut self, i: usize, escolha: Escolha, cx: &mut Context<Self>) -> Lado {
        let criado = !self.targets.contains_key(&chave(&escolha));
        let conn = self.target(escolha.alias.clone(), escolha.db.clone(), cx);
        let _observa = cx.observe(&conn, move |w, _, cx| w.lado_mudou(i, cx));
        Lado { escolha, conn, criado, snapshot: None, situacao: Situacao::Parada, _observa, _tarefas: Vec::new() }
    }

    /// Solta os destinos que a tela abriu e que nenhuma aba usa, e fecha os túneis deles que ficaram
    /// sem uso. O túnel só fecha depois que as leituras soltas param, em segundo plano: a tela não
    /// espera, e um `KILL QUERY` ainda em curso não reabre um túnel já fechado.
    fn soltar_criados(&mut self, criados: Vec<Chave>, cx: &mut Context<Self>) {
        let mut tuneis = Vec::new();
        for chave in criados {
            let Some(target) = self.targets.get(&chave) else { continue };
            let conn = target.conn.clone();
            let em_aba = self.tabs.itens().iter().any(|t| t.read(cx).connection().entity_id() == conn.entity_id());
            if em_aba {
                continue;
            }
            let info = conn.read(cx).info.clone();
            self.targets.remove(&chave);
            if info.ssh_host.is_some() {
                tuneis.push(info);
            }
        }
        if tuneis.is_empty() {
            return;
        }
        let soltas = self.leituras_soltas.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            fechar_tuneis_quando_livres(
                || leituras_pendentes(&soltas),
                &tuneis,
                || executor.timer(PASSO_ESPERA),
                |info| {
                    // conferido na hora: uma aba pode ter aberto o mesmo túnel enquanto esperávamos
                    let livre = this.update(cx, |w, cx| !w.tunel_em_uso(info, cx)).unwrap_or(false);
                    if livre && let Some(dest) = info.ssh_host.clone() {
                        let (host, porta) = (info.host.clone(), info.port);
                        executor.spawn(async move { mygui_db::tunnel::fechar(&dest, &host, porta) }).detach();
                    }
                },
            )
            .await;
        })
        .detach();
    }

    /// O túnel de `info` é usado por algum destino aberto ou por alguma aba?
    fn tunel_em_uso(&self, info: &ConnInfo, cx: &App) -> bool {
        let mesmo =
            |outro: &ConnInfo| outro.ssh_host == info.ssh_host && outro.host == info.host && outro.port == info.port;
        self.targets.values().any(|t| mesmo(&t.conn.read(cx).info))
            || self.tabs.itens().iter().any(|t| mesmo(&t.read(cx).connection().read(cx).info))
    }

    /// Troca a escolha de um lado: a leitura em curso (dos dois lados) é descartada.
    pub(super) fn escolher_lado(&mut self, i: usize, escolha: Escolha, cx: &mut Context<Self>) {
        if self.schemas.is_none() {
            return;
        }
        let novo = self.lado_em(i, escolha, cx);
        let Some(cmp) = self.schemas.as_mut() else { return };
        if novo.criado {
            cmp.criados.push(chave(&novo.escolha));
        }
        let antigo = std::mem::replace(cmp.lado_mut(i), novo);
        cmp.parar();
        drop(antigo);
        cx.notify();
    }

    /// Inverte origem e destino (o script passa a alterar o outro banco). Os destinos continuam
    /// abertos: só o fechamento da tela os solta.
    pub(super) fn trocar_lados(&mut self, cx: &mut Context<Self>) {
        let Some(cmp) = self.schemas.as_ref() else { return };
        let (origem, destino) = (cmp.destino.escolha.clone(), cmp.origem.escolha.clone());
        let novo_origem = self.lado_em(0, origem, cx);
        let novo_destino = self.lado_em(1, destino, cx);
        let Some(cmp) = self.schemas.as_mut() else { return };
        for lado in [&novo_origem, &novo_destino] {
            if lado.criado {
                cmp.criados.push(chave(&lado.escolha));
            }
        }
        let antigo_origem = std::mem::replace(&mut cmp.origem, novo_origem);
        let antigo_destino = std::mem::replace(&mut cmp.destino, novo_destino);
        cmp.parar();
        drop((antigo_origem, antigo_destino));
        cx.notify();
    }

    /// Lê os dois lados. `force` refaz o pedido de senha que já foi cancelado ("Tentar de novo").
    pub(super) fn comparar_schemas(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(cmp) = self.schemas.as_mut() else { return };
        // sem banco escolhido, a leitura pegaria "" e o outro lado pareceria todo removido
        let sem_banco = [("da origem", &cmp.origem), ("do destino", &cmp.destino)]
            .into_iter()
            .find(|(_, lado)| lado.escolha.db.as_deref().is_none_or(str::is_empty))
            .map(|(quem, _)| quem);
        if let Some(quem) = sem_banco {
            cmp.aviso = Some(format!("Escolha o banco {quem}."));
            cx.notify();
            return;
        }
        if cmp.origem.escolha == cmp.destino.escolha {
            cmp.aviso = Some("Origem e destino são o mesmo banco: escolha outro lado.".into());
            cx.notify();
            return;
        }
        cmp.parar();
        let geracao = cmp.geracao;
        for i in 0..2 {
            self.iniciar_lado(i, geracao, force, cx);
        }
        cx.notify();
    }

    fn iniciar_lado(&mut self, i: usize, geracao: u64, force: bool, cx: &mut Context<Self>) {
        let Some(cmp) = self.schemas.as_mut() else { return };
        let conn = cmp.lado(i).conn.clone();
        if conn.read(cx).status.needs_password() {
            cmp.lado_mut(i).situacao = Situacao::AguardandoSenha;
            self.ask_password(conn, force, cx);
            return;
        }
        if conn.read(cx).status.needs_troca_senha() {
            cmp.lado_mut(i).situacao = Situacao::AguardandoSenha;
            self.ask_troca_senha(conn, force, cx);
            return;
        }
        let db = cmp.lado(i).escolha.db.clone().unwrap_or_default();
        let snapshot = instantanea(conn.read(cx));
        let controle = Controle::novo((*conn.read(cx).info).clone());
        let executor = cx.background_executor().clone();
        let leitura = cx.background_spawn(leitura_em_segundo_plano(controle.clone(), db));
        let limite = cx.background_spawn({
            let controle = controle.clone();
            let executor = executor.clone();
            async move {
                executor.timer(LIMITE).await;
                if controle.ativa() {
                    controle.expirou.store(true, Ordering::SeqCst);
                    controle.cancelar();
                }
            }
        });
        let fim = cx.spawn({
            let controle = controle.clone();
            async move |this, cx| {
                let resultado = leitura.await;
                _ = this.update(cx, |w, cx| w.receber(i, geracao, controle, resultado, cx));
            }
        });
        // a fase muda sem evento: a tela se repinta enquanto a leitura roda
        let repinta = cx.spawn({
            let controle = controle.clone();
            async move |this, cx| {
                while controle.ativa() {
                    cx.background_executor().timer(Duration::from_millis(150)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }
        });
        if let Some(cmp) = self.schemas.as_mut() {
            cmp.leituras.retain(|c| !c.encerrada());
            cmp.leituras.push(controle.clone());
            let lado = cmp.lado_mut(i);
            lado.situacao = Situacao::Lendo(controle);
            lado.snapshot = Some(snapshot);
            lado._tarefas = vec![limite, fim, repinta];
        }
    }

    /// Chegada do resultado de um lado. Descartado se a geração mudou ou se o lado já não lê isto.
    fn receber(
        &mut self,
        i: usize,
        geracao: u64,
        controle: Arc<Controle>,
        resultado: Result<Leitura, DbError>,
        cx: &mut Context<Self>,
    ) {
        let Some(cmp) = self.schemas.as_mut() else { return };
        if cmp.geracao != geracao {
            return;
        }
        let lado = cmp.lado_mut(i);
        if !matches!(&lado.situacao, Situacao::Lendo(c) if Arc::ptr_eq(c, &controle)) {
            return;
        }
        lado.situacao = if controle.expirou.load(Ordering::SeqCst) {
            Situacao::Expirou
        } else if controle.cancelado.load(Ordering::SeqCst) {
            Situacao::Cancelada
        } else {
            match resultado {
                Ok(leitura) => Situacao::Lida(Arc::new(leitura)),
                Err(DbError::Cancelled) => Situacao::Cancelada,
                Err(e) => Situacao::Falhou(e.to_string()),
            }
        };
        self.comparar_se_prontos(cx);
        cx.notify();
    }

    /// Com os dois lados lidos, compara em segundo plano (poda, diff e script).
    fn comparar_se_prontos(&mut self, cx: &mut Context<Self>) {
        let Some(cmp) = self.schemas.as_mut() else { return };
        let (Situacao::Lida(origem), Situacao::Lida(destino)) = (&cmp.origem.situacao, &cmp.destino.situacao) else {
            return;
        };
        if cmp.comparando {
            return;
        }
        let (origem, destino) = ((**origem).clone(), (**destino).clone());
        let geracao = cmp.geracao;
        cmp.comparando = true;
        let tarefa =
            cx.background_spawn(async move { comparar(origem.banco, &origem.avisos, destino.banco, &destino.avisos) });
        cmp._compara = cx.spawn(async move |this, cx| {
            let comparacao = tarefa.await;
            _ = this.update(cx, |w, cx| w.receber_comparacao(geracao, comparacao, cx));
        });
    }

    fn receber_comparacao(&mut self, geracao: u64, comparacao: Comparacao, cx: &mut Context<Self>) {
        let Some(cmp) = self.schemas.as_mut() else { return };
        if cmp.geracao != geracao {
            return;
        }
        cmp.comparando = false;
        cmp.comparacao = Some(Arc::new(comparacao));
        cmp.avisos_abertos = false;
        // o script novo começa no topo, não na posição do anterior
        cmp.script_scroll = UniformListScrollHandle::new();
        self.atualizar_vista(cx);
    }

    /// Abre ou recolhe os avisos da leitura (um clique).
    pub(super) fn alternar_avisos(&mut self, cx: &mut Context<Self>) {
        if let Some(cmp) = self.schemas.as_mut() {
            cmp.avisos_abertos = !cmp.avisos_abertos;
        }
        cx.notify();
    }

    /// Refaz a árvore a partir da comparação e do filtro atuais. Chamado na chegada da comparação, a
    /// cada tecla do filtro e a cada chip: a repintura só desenha o que cabe. O script só se classifica
    /// de novo quando a comparação é outra (ver `Roteiro`).
    pub(super) fn atualizar_vista(&mut self, cx: &mut Context<Self>) {
        let Some(cmp) = self.schemas.as_mut() else { return };
        let Some(comparacao) = cmp.comparacao.clone() else {
            cmp.vista = None;
            return;
        };
        let roteiro = match cmp.vista.as_ref().filter(|v| Arc::ptr_eq(&v.comparacao, &comparacao)) {
            Some(vista) => vista.roteiro.clone(),
            None => Arc::new(Roteiro::de(&comparacao.script)),
        };
        let filtro = Filtro { texto: cmp.filtro.read(cx).value().to_string(), mudanca: cmp.mudanca };
        cmp.vista = Some(Vista { linhas: Arc::new(arvore(&comparacao, &filtro)), roteiro, comparacao });
        cmp.selecionada = None;
        cx.notify();
    }

    /// Motivo para não abrir o script: a conexão salva do destino sumiu, ou algum lado mudou desde a
    /// leitura (o script foi feito para o que estava lido).
    fn conexao_mudou(&self, cx: &App) -> Option<&'static str> {
        let cmp = self.schemas.as_ref()?;
        for lado in [&cmp.origem, &cmp.destino] {
            if let Some(alias) = &lado.escolha.alias
                && !self.saved.iter().any(|s| &s.alias == alias)
            {
                return Some("Uma conexão salva da comparação não existe mais. Compare de novo.");
            }
        }
        let mudou = |lado: &Lado| lado.snapshot.as_ref() != Some(&instantanea(lado.conn.read(cx)));
        (mudou(&cmp.origem) || mudou(&cmp.destino))
            .then_some("A conexão salva de origem ou de destino mudou depois da leitura. Compare de novo.")
    }

    /// A conexão de um lado mudou: se ele esperava pela senha e ela chegou, lê de novo.
    fn lado_mudou(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(cmp) = self.schemas.as_ref() else { return };
        let lado = cmp.lado(i);
        let status = &lado.conn.read(cx).status;
        if matches!(lado.situacao, Situacao::AguardandoSenha) && !status.needs_password() && !status.needs_troca_senha()
        {
            self.comparar_schemas(false, cx);
        }
    }

    /// "Abrir em nova aba": a aba vai para o destino, com o script no editor e sem executar.
    pub(super) fn abrir_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cmp) = self.schemas.as_mut() else { return };
        let Some(comparacao) = cmp.comparacao.clone() else { return };
        if comparacao.script.is_empty() {
            cmp.aviso = Some("Não há script: os bancos são iguais no que foi lido.".into());
            cx.notify();
            return;
        }
        if let Some(motivo) = self.conexao_mudou(cx) {
            if let Some(cmp) = self.schemas.as_mut() {
                cmp.aviso = Some(motivo.into());
            }
            cx.notify();
            return;
        }
        let Some(cmp) = self.schemas.as_ref() else { return };
        let conn = cmp.destino.conn.clone();
        let (producao, somente_leitura) = {
            let c = conn.read(cx);
            (matches!(c.environment, Environment::Production), c.read_only)
        };
        // a aba abre antes de a tela soltar o destino: assim o destino já é de uma aba e não se fecha
        let tab = self.open_tab(&comparacao.script, conn, window, cx);
        self.fechar_comparacao(cx);
        let aviso = match (producao, somente_leitura) {
            (true, true) => {
                Some("Destino é PRODUÇÃO e somente leitura: a aba abriu com o script e nada foi executado.")
            }
            (true, false) => Some("Destino é PRODUÇÃO: a aba abriu com o script e nada foi executado."),
            (false, true) => {
                Some("Destino somente leitura: a aba abriu com o script e recusa escrita. Nada foi executado.")
            }
            (false, false) => None,
        };
        if let Some(texto) = aviso {
            tab.update(cx, |t, cx| t.toast(texto, window, cx));
        }
        window.focus(&tab.read(cx).editor.focus_handle(cx), cx);
        cx.notify();
    }

    fn script_atual(&self) -> Option<String> {
        self.schemas.as_ref()?.comparacao.as_ref().map(|c| c.script.clone()).filter(|s| !s.is_empty())
    }

    fn salvar_script(&mut self, cx: &mut Context<Self>) {
        let Some(script) = self.script_atual() else { return };
        let caminho = cx.prompt_for_new_path(&crate::tab::downloads_dir(), Some("sincronizar.sql"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(caminho))) = caminho.await else { return };
            let resultado =
                cx.background_spawn(async move { std::fs::write(caminho, script).map_err(|e| e.to_string()) }).await;
            _ = this.update(cx, |w, cx| {
                if let Some(cmp) = w.schemas.as_mut() {
                    cmp.aviso = Some(match resultado {
                        Ok(()) => "Script salvo. Nada foi executado.".into(),
                        Err(e) => format!("Não salvou o script: {e}"),
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn seletor_conexao(&self, i: usize, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let win = cx.entity();
        let label = self.schemas.as_ref().map(|c| rotulo_escolha(&c.lado(i).escolha)).unwrap_or_default();
        MenuTrigger::new(select_box(("cmp-conn", i), label, p).min_w(px(140.)).max_w(px(260.)).flex_shrink(1.))
            .dropdown_menu(move |menu, _, cx| {
                let w = win.read(cx);
                let atual = w.schemas.as_ref().and_then(|c| c.lado(i).escolha.alias.clone());
                // banco vazio conta como nenhum: a escolha pede o banco pelo seletor
                let mut opcoes: Vec<(Option<String>, Option<String>, String)> = w
                    .saved()
                    .iter()
                    .map(|s| {
                        (
                            Some(s.alias.clone()),
                            s.info.db.clone().filter(|d| !d.is_empty()),
                            format!("{} — {}:{}", s.alias, s.info.host, s.info.port),
                        )
                    })
                    .collect();
                if w.home.alias.is_none() {
                    opcoes.push((
                        None,
                        w.home.info.db.clone().filter(|d| !d.is_empty()),
                        "URL atual (MYGUI_DSN)".into(),
                    ));
                }
                let mut menu = menu.max_h(px(420.)).scrollable(true);
                for (alias, db, texto) in opcoes {
                    let win = win.clone();
                    let marcado = atual == alias;
                    menu = menu.item(PopupMenuItem::new(texto).checked(marcado).on_click(
                        move |_, _: &mut Window, cx: &mut App| {
                            win.update(cx, |w, cx| {
                                w.escolher_lado(i, Escolha { alias: alias.clone(), db: db.clone() }, cx)
                            })
                        },
                    ));
                }
                menu
            })
    }

    /// Os bancos que o seletor do lado `i` oferece: os de sistema ficam de fora.
    fn opcoes_de_banco(&self, i: usize, cx: &App) -> Vec<String> {
        let Some(cmp) = self.schemas.as_ref() else { return Vec::new() };
        let conn = cmp.lado(i).conn.read(cx);
        bancos_escolhiveis(&conn.databases).into_iter().cloned().collect()
    }

    fn seletor_banco(&self, i: usize, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let win = cx.entity();
        let (label, carregados, bancos, alias) = match self.schemas.as_ref() {
            Some(c) => {
                let lado = c.lado(i);
                let label = lado.escolha.db.clone().unwrap_or_else(|| "escolha o banco".into());
                let carregados = !lado.conn.read(cx).databases.is_empty();
                (label, carregados, self.opcoes_de_banco(i, cx), lado.escolha.alias.clone())
            }
            None => (String::new(), false, Vec::new(), None),
        };
        let atual = self.schemas.as_ref().and_then(|c| c.lado(i).escolha.db.clone());
        MenuTrigger::new(select_box(("cmp-db", i), label, p).min_w(px(120.)).max_w(px(220.)).flex_shrink(1.))
            .dropdown_menu(move |menu, _, _| {
                if !carregados {
                    return menu.item(PopupMenuItem::label("bancos ainda não carregados"));
                }
                if bancos.is_empty() {
                    return menu.item(PopupMenuItem::label("sem bancos de usuário neste servidor"));
                }
                let mut menu = menu.max_h(px(420.)).scrollable(true);
                for nome in bancos.iter() {
                    let db = nome.clone();
                    let win = win.clone();
                    let alias = alias.clone();
                    let marcado = atual.as_deref() == Some(db.as_str());
                    menu = menu.item(PopupMenuItem::new(db.clone()).checked(marcado).on_click(
                        move |_, _: &mut Window, cx: &mut App| {
                            win.update(cx, |w, cx| {
                                w.escolher_lado(i, Escolha { alias: alias.clone(), db: Some(db.clone()) }, cx)
                            })
                        },
                    ));
                }
                menu
            })
    }

    /// Uma linha do topo: o lado (origem ou destino), a conexão, o banco e o estado da leitura, com
    /// "Tentar de novo" ou "Cancelar" quando couberem.
    fn linha_lado(&self, i: usize, p: &Palette, cores: &Cores, cx: &mut Context<Self>) -> AnyElement {
        let Some(cmp) = self.schemas.as_ref() else { return div().into_any_element() };
        let lado = cmp.lado(i);
        let lido = matches!(lado.situacao, Situacao::Lida(_));
        let texto = texto_situacao(&lado.situacao, cmp.comparando, lido);
        let rotulo = if i == 0 { "Origem (o desejado):" } else { "Destino (será alterado):" };
        let mut linha = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().flex_none().w(px(170.)).text_color(cores.mut_).child(rotulo))
            .child(self.seletor_conexao(i, p, cx))
            .child(self.seletor_banco(i, p, cx))
            .child(div().min_w_0().text_color(cores.mut_).child(texto));
        if matches!(
            lado.situacao,
            Situacao::Falhou(_) | Situacao::Cancelada | Situacao::Expirou | Situacao::AguardandoSenha
        ) {
            linha = linha.child(
                button(("cmp-retry", i), p)
                    .child("Tentar de novo")
                    .on_click(cx.listener(|w, _, _, cx| w.comparar_schemas(true, cx))),
            );
        }
        if matches!(lado.situacao, Situacao::Lendo(_)) {
            linha = linha.child(button(("cmp-stop", i), p).child("Cancelar").on_click(cx.listener(|w, _, _, cx| {
                if let Some(cmp) = w.schemas.as_mut() {
                    cmp.parar();
                }
                cx.notify();
            })));
        }
        linha.into_any_element()
    }

    /// A tela inteira, no lugar do editor enquanto estiver aberta.
    pub(super) fn render_comparacao(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(cmp) = self.schemas.as_ref() else { return div().into_any_element() };
        let cores = Cores::de(p);
        let mesmo = cmp.origem.escolha == cmp.destino.escolha;
        let ambiente = cmp.destino.conn.read(cx).environment;
        let somente_leitura = cmp.destino.conn.read(cx).read_only;

        // Origem e destino, cada um numa linha (conexão, banco e estado da leitura); à direita, "Trocar
        // lados" e "Comparar" juntos. Produção e somente leitura podem valer juntas: cada uma tem o seu
        // aviso, do lado do destino (é nele que o script altera).
        let producao = matches!(ambiente, Environment::Production);
        let aviso_destino = [
            (producao, "DESTINO É PRODUÇÃO: nada é executado aqui; a aba só abre.", cores.err),
            (somente_leitura, "DESTINO SOMENTE LEITURA: a aba recusa escrita.", cores.warn),
        ]
        .into_iter()
        .filter(|(vale, _, _)| *vale)
        .map(|(_, texto, cor)| (texto, cor))
        .collect::<Vec<_>>();
        // título e "Fechar" na coluna da direita, acima de "Trocar lados" e "Comparar": a tela ganha uma
        // linha para o script
        let titulo =
            div().flex().items_center().gap_3().child(div().text_color(cores.fg).child("Comparar schemas")).child(
                button("cmp-close", p).child("Fechar (Esc)").on_click(cx.listener(|w, _, window, cx| {
                    w.revelar_aba(window, cx);
                })),
            );
        let lados = div()
            .flex()
            .gap_3()
            .items_start()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.linha_lado(0, p, &cores, cx))
                    .child(self.linha_lado(1, p, &cores, cx)),
            )
            .child(
                div().flex_none().flex().flex_col().items_end().gap_2().child(titulo).child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button("cmp-swap", p).child("⇄ Trocar lados").on_click(cx.listener(|w, _, _, cx| {
                            w.trocar_lados(cx);
                        })))
                        .child(primary("cmp-run", p).child("Comparar").on_click(cx.listener(|w, _, _, cx| {
                            w.comparar_schemas(false, cx);
                        }))),
                ),
            );
        let mut topo = div().flex().flex_col().gap_2().px_3().py_2().bg(p.bg2).child(lados);
        for (texto, cor) in aviso_destino {
            topo = topo.child(div().text_color(cor).child(texto));
        }
        if mesmo {
            topo = topo
                .child(div().text_color(cores.warn).child("Origem e destino são o mesmo banco: escolha outro lado."));
        }
        if let Some(aviso) = cmp.aviso.clone() {
            topo = topo.child(div().text_color(cores.warn).child(aviso));
        }

        let corpo = match (cmp.comparacao.as_deref(), cmp.vista.as_ref()) {
            (Some(comparacao), Some(vista)) => self.render_resultado(cmp, comparacao, vista, &cores, p, cx),
            (Some(_), None) => div().into_any_element(),
            (None, _) => div()
                .p_3()
                .text_color(cores.mut_)
                .child("Escolha origem e destino e clique em Comparar. Nada é gravado: os dois bancos só são lidos.")
                .into_any_element(),
        };

        div()
            .key_context("SchemaCompare")
            .track_focus(&cmp.foco)
            .on_action(cx.listener(|w, _: &RunStatement, window, cx| {
                w.revelar_aba(window, cx);
            }))
            .on_action(cx.listener(|w, _: &ExplainStatement, window, cx| {
                w.revelar_aba(window, cx);
            }))
            .on_action(cx.listener(|w, _: &RunScript, window, cx| {
                w.revelar_aba(window, cx);
            }))
            .on_action(cx.listener(|w, _: &FecharComparacao, window, cx| {
                w.revelar_aba(window, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(topo)
            .child(corpo)
            .into_any_element()
    }

    fn render_resultado(
        &self,
        cmp: &Comparar,
        comparacao: &Comparacao,
        vista: &Vista,
        cores: &Cores,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let destino = rotulo_escolha(&cmp.destino.escolha);
        let frase = resumo(comparacao);
        let cores = *cores;

        // a nota fixa diz o que a leitura não enxerga; é uma linha só
        let mut coluna_avisos = div().flex().flex_col().gap_1().px_3().child(div().text_color(cores.mut_).child(
            "A leitura usa o information_schema: tabela sem permissão de leitura não aparece e vira removida ou \
             criada: confira as permissões.",
        ));
        // os que escondem remoções ou deixam a leitura incompleta ficam sempre à vista, com rolagem se
        // forem muitos; os demais ficam recolhidos atrás de um clique. Cada aviso ocupa `ROW_H`, para
        // que as linhas do grupo fiquem alinhadas (sem metade de linha cortada no fim).
        let (sempre, recolhidos) = separar_avisos(comparacao);
        if !sempre.is_empty() {
            coluna_avisos = coluna_avisos.child(
                div()
                    .id("cmp-avisos-sempre")
                    .flex()
                    .flex_col()
                    .max_h(px(ALTURA_AVISOS))
                    .overflow_y_scroll()
                    .children(
                        sempre
                            .into_iter()
                            .map(|aviso| div().line_height(px(ROW_H)).text_color(cores.warn).child(aviso)),
                    )
                    .test_support(),
            );
        }
        if !recolhidos.is_empty() {
            let total = recolhidos.len();
            let aberto = cmp.avisos_abertos;
            let seta = if aberto { "▾" } else { "▸" };
            coluna_avisos = coluna_avisos.child(
                div().flex().child(
                    button("cmp-avisos", p)
                        .child(format!("{seta} Avisos da leitura ({total})"))
                        .on_click(cx.listener(|w, _, _, cx| w.alternar_avisos(cx)))
                        .test_support(),
                ),
            );
            if aberto {
                coluna_avisos = coluna_avisos.child(
                    div()
                        .id("cmp-avisos-lista")
                        .flex()
                        .flex_col()
                        .max_h(px(ALTURA_AVISOS))
                        .overflow_y_scroll()
                        .children(
                            recolhidos
                                .into_iter()
                                .map(|aviso| div().line_height(px(ROW_H)).text_color(cores.warn).child(aviso)),
                        ),
                );
            }
        }

        let total_linhas = vista.linhas.len();
        let linhas = vista.linhas.clone();
        let selecionada = cmp.selecionada;
        let tree = uniform_list(
            "cmp-tree",
            total_linhas,
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        // a linha inteira escolhe o detalhe; o fundo marca a escolhida
                        div()
                            .id(("cmp-row", i))
                            .h(px(ROW_H))
                            .w_full()
                            .when(selecionada == Some(i), |d| d.bg(cores.selecao))
                            .on_click(cx.listener(move |w, _, _, cx| {
                                if let Some(cmp) = w.schemas.as_mut() {
                                    cmp.selecionada = Some(i);
                                }
                                cx.notify();
                            }))
                            .child(linha_arvore(&linhas[i], i, &cores))
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        .size_full();
        let painel = painel_selecao(selecionada.and_then(|i| vista.linhas.get(i)), &cores);

        let total_script = vista.roteiro.linhas.len();
        let script_linhas = vista.roteiro.clone();
        let linha_mais_longa = vista.roteiro.linha_mais_longa;
        let script_scroll = cmp.script_scroll.clone();
        // o handle de rolagem comum, para a barra horizontal desenhar a posição da lista
        let handle_barra = cmp.script_scroll.0.borrow().base_handle.clone();
        let mono = Palette::mono(cx);
        let script = uniform_list(
            "cmp-script",
            total_script,
            cx.processor(move |_, range: std::ops::Range<usize>, _, _| {
                range
                    .map(|i| {
                        let (classe, texto) = &script_linhas.linhas[i];
                        let cor = match classe {
                            Classe::Ativo => cores.fg,
                            Classe::Comentario => cores.mut_,
                            Classe::Destrutivo => cores.err,
                            Classe::Pendente => cores.warn,
                        };
                        // sem corte: a linha inteira cabe na largura do script, que rola na horizontal
                        div()
                            .id(i)
                            .h(px(ROW_H))
                            .whitespace_nowrap()
                            .text_size(px(TAMANHO_SCRIPT))
                            .text_color(cor)
                            .font_family(mono.clone())
                            .child(texto.clone())
                            .into_any_element()
                    })
                    .collect()
            }),
        )
        // a rolagem é da lista: vertical pela altura, horizontal pela linha mais longa (cabe inteira)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item((total_script > 0).then_some(linha_mais_longa))
        .track_scroll(&script_scroll)
        .size_full();

        let filtros = [
            ("Todos", None),
            ("Criados", Some(Mudanca::Criado)),
            ("Removidos", Some(Mudanca::Removido)),
            ("Alterados", Some(Mudanca::Alterado)),
        ];
        let mut barra = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .child(div().id("cmp-filtro").flex_1().min_w(px(160.)).child(Input::new(&cmp.filtro)));
        for (i, (rotulo, mudanca)) in filtros.into_iter().enumerate() {
            let ativo = cmp.mudanca == mudanca;
            let botao = if ativo { primary(("cmp-m", i), p) } else { button(("cmp-m", i), p) };
            barra = barra.child(botao.child(rotulo).on_click(cx.listener(move |w, _, _, cx| {
                if let Some(cmp) = w.schemas.as_mut() {
                    cmp.mudanca = mudanca;
                }
                w.atualizar_vista(cx);
            })));
        }
        barra = barra.child(div().text_color(cores.mut_).child(frase));

        // título numa linha própria (quebra, sem corte) e os botões embaixo
        let acoes = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .child(div().text_color(cores.mut_).child(format!(
                "Script para o DESTINO ({destino}): nada é executado. Blocos DESTRUTIVO e PENDENTE vêm comentados."
            )))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(button("cmp-copy", p).child("Copiar").on_click(cx.listener(|w, _, _, cx| {
                        if let Some(script) = w.script_atual() {
                            cx.write_to_clipboard(ClipboardItem::new_string(script));
                        }
                    })))
                    .child(button("cmp-save", p).child("Salvar .sql…").on_click(cx.listener(|w, _, _, cx| {
                        w.salvar_script(cx);
                    })))
                    .child(primary("cmp-open", p).child("Abrir em nova aba").on_click(cx.listener(
                        |w, _, window, cx| {
                            w.abrir_script(window, cx);
                        },
                    ))),
            );

        let listas = div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().px_3().text_color(cores.mut_).child(format!("Diferenças ({total_linhas} linhas)")))
                    .child(div().flex_1().min_h_0().child(tree))
                    .child(painel),
            )
            .child(
                div().flex().flex_col().flex_1().min_w_0().child(acoes).child(
                    div()
                        .id("cmp-script-area")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .px_3()
                        .child(div().flex_1().min_h_0().child(script))
                        // a barra horizontal tem a sua faixa, abaixo da lista: não cobre a última linha
                        .child(div().flex_none().h(Scrollbar::width() + px(1.)).w_full().relative().child(
                            Scrollbar::horizontal(&handle_barra).viewport_from_layout().mode(ScrollbarMode::Always),
                        )),
                ),
            );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(coluna_avisos)
            .child(barra)
            .child(listas)
            .into_any_element()
    }
}

/// Aviso de leitura incompleta: o que ficou de fora dos dois lados (nenhum CREATE nem DROP para isso).
fn aviso_incompleta(omitidos: &[String]) -> Option<String> {
    if omitidos.is_empty() {
        return None;
    }
    Some(format!(
        "Leitura incompleta: ficou de fora desta comparação, nos dois lados, {}. A leitura não conseguiu o detalhe (sem permissão ou erro), então isso não aparece como criado nem como removido.",
        omitidos.join(", ")
    ))
}

/// Painel com o antes e o depois completos da linha escolhida: a árvore corta textos longos.
fn painel_selecao(linha: Option<&Linha>, cores: &Cores) -> AnyElement {
    let caixa = div()
        .id("cmp-detalhe")
        .flex()
        .flex_col()
        .gap_1()
        .px_3()
        .py_1()
        .max_h(px(140.))
        .overflow_y_scroll()
        .text_color(cores.fg);
    match linha {
        Some(Linha::Detalhe(Detalhe { item, campo: Some(c), .. })) => caixa
            .child(format!("{item} · {}", c.nome))
            .child(format!("Antes: {}", c.antes))
            .child(format!("Depois: {}", c.depois))
            .into_any_element(),
        Some(Linha::Detalhe(d)) => caixa.child(format!("{} {}", d.item, d.mudanca.rotulo())).into_any_element(),
        Some(Linha::Objeto { nome, mudanca, .. }) => {
            caixa.child(format!("{nome} — {}", mudanca.rotulo())).into_any_element()
        }
        _ => caixa
            .text_color(cores.mut_)
            .child("Clique numa linha para ver o antes e o depois completos.")
            .into_any_element(),
    }
}

/// Uma linha da árvore: seção, objeto (com o tipo de mudança) ou detalhe (antes e depois).
fn linha_arvore(linha: &Linha, i: usize, cores: &Cores) -> AnyElement {
    match linha {
        Linha::Secao { secao, total } => div()
            .id(i)
            .h(px(ROW_H))
            .flex()
            .items_center()
            .px_2()
            .text_color(cores.mut_)
            .child(format!("{} ({total})", secao.rotulo()))
            .into_any_element(),
        Linha::Objeto { nome, mudanca, destrutivo, .. } => {
            let mut linha = div()
                .id(i)
                .h(px(ROW_H))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .child(div().flex_1().truncate().child(nome.clone()))
                .child(div().text_color(cores.mudanca(*mudanca)).child(mudanca.rotulo()));
            if *destrutivo {
                linha = linha.child(div().text_color(cores.err).child("perde dados"));
            }
            linha.into_any_element()
        }
        Linha::Detalhe(d) => linha_detalhe(d, i, cores),
    }
}

fn linha_detalhe(d: &Detalhe, i: usize, cores: &Cores) -> AnyElement {
    let texto = match &d.campo {
        Some(c) => format!("{} · {}: {} → {}", d.item, c.nome, c.antes, c.depois),
        None => format!("{} {}", d.item, d.mudanca.rotulo()),
    };
    let mut linha = div()
        .id(i)
        .h(px(ROW_H))
        .flex()
        .items_center()
        .gap_2()
        .pl(px(24.))
        .pr_2()
        .child(div().flex_1().truncate().text_color(cores.mudanca(d.mudanca)).child(texto));
    if d.destrutivo {
        linha = linha.child(div().text_color(cores.err).child("perde dados"));
    }
    linha.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{Bounds, TestAppContext, WindowBounds, WindowOptions, point, size};

    /// O mínimo de linhas do script que a área mostra em 1280x800.
    const LINHAS_MINIMAS: f32 = 15.;

    /// Janela de teste com a conexão `url` (a porta 1 recusa na hora) e uma aba nela.
    fn janela(cx: &mut TestAppContext, url: &str) -> (gpui_kit::AnyWindowHandle, Entity<MainWindow>) {
        janela_em(cx, url, WindowOptions::default())
    }

    /// Como `janela`, com as opções da janela (o tamanho, por exemplo).
    fn janela_em(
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

    /// Uma `Leitura` sintética com uma tabela.
    fn leitura(tabela: &str) -> Leitura {
        use mygui_core::schema_diff::{Banco, Coluna, Tabela};
        let coluna = Coluna {
            nome: "id".into(),
            tipo: "int".into(),
            nulo: false,
            padrao: None,
            extra: String::new(),
            comentario: String::new(),
            collation: None,
            gerada: None,
        };
        let tabela = Tabela {
            nome: tabela.into(),
            engine: "InnoDB".into(),
            charset: "utf8mb4".into(),
            collation: "utf8mb4_general_ci".into(),
            comentario: String::new(),
            colunas: vec![coluna],
            indices: vec![],
            indices_nao_comparados: vec![],
            chaves_estrangeiras: vec![],
        };
        Leitura { banco: Banco { tabelas: vec![tabela], codigo: vec![] }, avisos: vec![] }
    }

    /// Abre a tela com origem e destino em aliases de teste (sem senha: a leitura falha na hora).
    fn abrir_com_dois_lados(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle, view: &Entity<MainWindow>) {
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| w.open_compare(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn resultado_de_geracao_antiga_e_descartado(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                let geracao_antiga = w.schemas.as_ref().unwrap().geracao;
                let controle = Controle::novo((*w.active_connection(cx).read(cx).info).clone());
                w.schemas.as_mut().unwrap().origem.situacao = Situacao::Lendo(controle.clone());
                // a escolha muda: a geração avança e o resultado antigo não entra
                w.schemas.as_mut().unwrap().parar();
                // o laço de `KILL` que `parar` iniciou sai quando a leitura (aqui, fingida) terminar
                controle.terminou.store(true, Ordering::SeqCst);
                w.receber(0, geracao_antiga, controle, Ok(leitura("velha")), cx);
                assert!(matches!(w.schemas.as_ref().unwrap().origem.situacao, Situacao::Parada));
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn resultado_de_lado_que_ja_nao_le_e_descartado(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                let geracao = w.schemas.as_ref().unwrap().geracao;
                let atual = Controle::novo((*w.active_connection(cx).read(cx).info).clone());
                w.schemas.as_mut().unwrap().destino.situacao = Situacao::Lendo(atual.clone());
                let outro = Controle::novo((*w.active_connection(cx).read(cx).info).clone());
                w.receber(1, geracao, outro, Ok(leitura("x")), cx);
                assert!(matches!(w.schemas.as_ref().unwrap().destino.situacao, Situacao::Lendo(_)));
                // a janela solta esta leitura ao fechar: ela não pode ficar sem fim
                atual.terminou.store(true, Ordering::SeqCst);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn comparar_com_o_mesmo_banco_nos_dois_lados_avisa_sem_ler(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| w.comparar_schemas(false, cx));
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            let cmp = w.schemas.as_ref().unwrap();
            assert!(cmp.aviso.as_deref().unwrap().contains("mesmo banco"));
            assert!(matches!(cmp.origem.situacao, Situacao::Parada));
        });
    }

    #[gpui_kit::test]
    fn trocar_lados_descarta_a_escolha_e_inverte(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                let outro = Escolha { alias: None, db: Some("outro".into()) };
                w.escolher_lado(1, outro.clone(), cx);
                w.trocar_lados(cx);
                let cmp = w.schemas.as_ref().unwrap();
                assert_eq!(cmp.origem.escolha, outro);
                assert_eq!(cmp.destino.escolha.db.as_deref(), Some("sintetico"));
                assert!(cmp.comparacao.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn f5_com_a_tela_aberta_so_revela_o_editor(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            window.press("f5", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(!w.comparacao_aberta());
            assert_eq!(w.hist.len(), 0);
        });
    }

    /// Comparação pronta para "Abrir em nova aba": um CREATE TABLE no script, sem depender de leitura.
    fn mostrar_resultado(w: &mut MainWindow, cx: &mut Context<MainWindow>) {
        let vazio = mygui_core::schema_diff::Banco { tabelas: vec![], codigo: vec![] };
        let comparacao = comparar(leitura("nova").banco, &[], vazio, &[]);
        w.schemas.as_mut().unwrap().comparacao = Some(Arc::new(comparacao));
        w.atualizar_vista(cx);
    }

    /// Marca os dois lados como lidos agora: é o snapshot que "Abrir em nova aba" confere.
    fn marcar_lidos(w: &mut MainWindow, cx: &App) {
        let cmp = w.schemas.as_mut().unwrap();
        let (origem, destino) = (instantanea(cmp.origem.conn.read(cx)), instantanea(cmp.destino.conn.read(cx)));
        cmp.origem.snapshot = Some(origem);
        cmp.destino.snapshot = Some(destino);
    }

    #[gpui_kit::test]
    fn abrir_em_nova_aba_avisa_se_um_dos_lados_mudou_depois_da_leitura(cx: &mut TestAppContext) {
        for lado in [0, 1] {
            let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
            abrir_com_dois_lados(cx, handle, &view);
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |w, cx| {
                    mostrar_resultado(w, cx);
                    marcar_lidos(w, cx);
                    // a conexão muda depois da leitura: o script não abre
                    let conn = w.schemas.as_ref().unwrap().lado(lado).conn.clone();
                    let trocada = ConnInfo { host: "127.0.0.2".into(), ..(*conn.read(cx).info).clone() };
                    conn.update(cx, |c, cx| c.set_info(trocada, cx));
                    w.abrir_script(window, cx);
                    assert!(w.comparacao_aberta(), "lado {lado}");
                    assert!(w.schemas.as_ref().unwrap().aviso.as_deref().unwrap().contains("mudou"), "lado {lado}");
                    assert_eq!(w.tabs.itens().len(), 1, "lado {lado}");
                });
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn abrir_em_nova_aba_vai_para_o_destino_sem_executar(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                mostrar_resultado(w, cx);
                marcar_lidos(w, cx);
                let script = w.schemas.as_ref().unwrap().comparacao.as_ref().unwrap().script.clone();
                let antes = w.tabs.itens().len();
                w.abrir_script(window, cx);
                assert!(!w.comparacao_aberta());
                assert_eq!(w.tabs.itens().len(), antes + 1);
                let nova = w.active_tab().read(cx);
                assert!(!nova.is_running());
                assert_eq!(nova.editor.read(cx).value(), script);
                assert_eq!(w.hist.len(), 0);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn abrir_em_nova_aba_no_destino_de_outro_banco_usa_esse_banco(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.escolher_lado(1, Escolha { alias: None, db: Some("outro".into()) }, cx);
                mostrar_resultado(w, cx);
                marcar_lidos(w, cx);
                let destino = w.schemas.as_ref().unwrap().destino.conn.clone();
                w.abrir_script(window, cx);
                assert!(!w.comparacao_aberta());
                let aba = w.active_tab().read(cx);
                assert_eq!(aba.connection().entity_id(), destino.entity_id());
                assert_eq!(aba.connection().read(cx).info.db.as_deref(), Some("outro"));
                assert!(!aba.is_running());
                assert_eq!(w.hist.len(), 0);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn trocar_lados_mantem_os_dois_destinos_abertos(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                w.escolher_lado(1, Escolha { alias: None, db: Some("outro".into()) }, cx);
                w.trocar_lados(cx);
                let sintetico = chave(&Escolha { alias: None, db: Some("sintetico".into()) });
                let outro = chave(&Escolha { alias: None, db: Some("outro".into()) });
                assert!(w.targets.contains_key(&sintetico));
                assert!(w.targets.contains_key(&outro));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn comparar_sem_banco_escolhido_avisa_e_nao_le(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                w.escolher_lado(1, Escolha { alias: None, db: None }, cx);
                w.comparar_schemas(false, cx);
                let cmp = w.schemas.as_ref().unwrap();
                assert!(cmp.aviso.as_deref().unwrap().contains("do destino"));
                assert!(matches!(cmp.origem.situacao, Situacao::Parada));
                assert!(matches!(cmp.destino.situacao, Situacao::Parada));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn parar_guarda_a_leitura_que_ainda_pode_estar_com_kill(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                let info = (*w.active_connection(cx).read(cx).info).clone();
                let controle = Controle::novo(info);
                let cmp = w.schemas.as_mut().unwrap();
                cmp.leituras.push(controle.clone());
                cmp.origem.situacao = Situacao::Lendo(controle);
                cmp.parar();
                assert!(matches!(cmp.origem.situacao, Situacao::Parada));
                // parada, a leitura ainda está no fechamento e no cancelamento do app
                assert_eq!(cmp.jobs_de_cancelamento().len(), 1);
                cmp.leituras[0].terminou.store(true, Ordering::SeqCst);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn fechar_solta_o_destino_que_a_tela_abriu_e_nao_o_que_uma_aba_usa(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                w.escolher_lado(1, Escolha { alias: None, db: Some("outro".into()) }, cx);
                let sintetico = chave(&Escolha { alias: None, db: Some("sintetico".into()) });
                let outro = chave(&Escolha { alias: None, db: Some("outro".into()) });
                // uma aba passa a usar o destino "sintetico": ele fica, só "outro" sai
                let conn = w.targets[&sintetico].conn.clone();
                w.open_tab("select 1", conn, window, cx);
                w.fechar_comparacao(cx);
                assert!(!w.targets.contains_key(&outro));
                assert!(w.targets.contains_key(&sintetico));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn trocar_de_aba_fecha_a_comparacao(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| {
                let conn = w.active_connection(cx);
                w.open_tab("select 1", conn, window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.read(|cx| assert!(!view.read(cx).comparacao_aberta()));
    }

    #[gpui_kit::test]
    fn abrir_o_mapa_fecha_a_comparacao(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_er_map(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(!w.comparacao_aberta());
            assert!(w.map.is_some());
        });
    }

    #[gpui_kit::test]
    fn teclas_de_execucao_com_foco_no_filtro_so_revelam(cx: &mut TestAppContext) {
        // com resultado na tela, o filtro existe; o foco dele é o caso de risco (o Enter vira PressEnter)
        for tecla in ["f5", secondary!("enter"), secondary!("e"), secondary!("shift-enter")] {
            let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
            abrir_com_dois_lados(cx, handle, &view);
            cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                view.update(cx, |w, cx| {
                    mostrar_resultado(w, cx);
                    w.schemas.as_ref().unwrap().filtro.focus_handle(cx).focus(window, cx);
                });
                window.render_frame(cx);
                for letra in ["n", "o", "v"] {
                    window.press(letra, cx);
                }
                window.render_frame(cx);
                // o texto entrou no filtro: o foco estava nele
                view.update(cx, |w, cx| {
                    assert_eq!(w.schemas.as_ref().unwrap().filtro.read(cx).value().to_string(), "nov");
                });
                window.press(tecla, cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.read(|cx| {
                let w = view.read(cx);
                assert!(!w.comparacao_aberta(), "{tecla:?}");
                assert_eq!(w.hist.len(), 0, "{tecla:?}");
                assert!(!w.active_tab().read(cx).is_running(), "{tecla:?}");
            });
        }
    }

    /// Espera as leituras dos dois lados terminarem (elas rodam em thread real).
    fn esperar_leituras(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle, view: &Entity<MainWindow>) {
        for _ in 0..500 {
            cx.run_until_parked();
            let lendo = cx
                .update_window(handle, |_, _, cx| {
                    view.read(cx).schemas.as_ref().is_some_and(|c| {
                        matches!(c.origem.situacao, Situacao::Lendo(_))
                            || matches!(c.destino.situacao, Situacao::Lendo(_))
                    })
                })
                .unwrap();
            if !lendo {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("a leitura da comparação não terminou a tempo");
    }

    #[gpui_kit::test]
    fn erro_de_um_lado_mantem_a_escolha_e_oferece_tentar_de_novo(cx: &mut TestAppContext) {
        // a porta 1 recusa na hora: os dois lados falham, e a escolha do destino continua
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                w.escolher_lado(1, Escolha { alias: None, db: Some("outro".into()) }, cx);
                w.comparar_schemas(false, cx);
            });
        })
        .unwrap();
        esperar_leituras(cx, handle, &view);
        cx.read(|cx| {
            let w = view.read(cx);
            let cmp = w.schemas.as_ref().unwrap();
            assert!(matches!(cmp.origem.situacao, Situacao::Falhou(_)));
            assert!(matches!(cmp.destino.situacao, Situacao::Falhou(_)));
            assert_eq!(cmp.destino.escolha.db.as_deref(), Some("outro"));
            assert!(cmp.comparacao.is_none());
        });
    }

    #[gpui_kit::test]
    fn atalhos_de_execucao_com_a_tela_aberta_so_revelam(cx: &mut TestAppContext) {
        // com o foco no raiz da tela (onde a ação sobe); o foco no filtro tem teste próprio
        for tecla in ["f5", secondary!("enter"), secondary!("e"), secondary!("shift-enter")] {
            let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
            abrir_com_dois_lados(cx, handle, &view);
            cx.update_window(handle, |_, window, cx| {
                window.activate_window();
                window.render_frame(cx);
                window.press(tecla, cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.read(|cx| {
                let w = view.read(cx);
                assert!(!w.comparacao_aberta(), "{tecla:?}");
                assert_eq!(w.hist.len(), 0, "{tecla:?}");
            });
        }
    }

    #[test]
    fn rotulos_e_resumo_de_bancos_iguais_e_incompletos() {
        let e = Escolha { alias: Some("a".into()), db: Some("b".into()) };
        assert_eq!(rotulo_escolha(&e), "a / b");
        let iguais = Comparacao::default();
        assert!(resumo(&iguais).starts_with("Os bancos são iguais"));
        let incompleta = Comparacao { sem_removidos: true, ..Default::default() };
        assert!(resumo(&incompleta).starts_with("Nenhuma diferença no que foi lido"));
    }

    #[test]
    fn indice_da_linha_mais_longa_conta_caracteres_e_nao_bytes() {
        // por caracteres, 41 "x" vencem 40 "ç"; por bytes, os 40 "ç" (80 bytes) venceriam
        let script = vec![
            (Classe::Ativo, "ç".repeat(40)),
            (Classe::Comentario, "a".repeat(30)),
            (Classe::Ativo, "x".repeat(41)),
            (Classe::Ativo, "curta".into()),
        ];
        assert_eq!(indice_da_linha_mais_longa(&script), 2);
        assert_eq!(indice_da_linha_mais_longa(&[]), 0);
    }

    #[test]
    fn avisos_que_escondem_remocoes_ficam_fora_do_grupo_recolhido() {
        let comparacao = Comparacao {
            omitidos: vec!["view ou rotina `v`".into()],
            sem_removidos: true,
            avisos: vec!["aviso comum".into()],
            ..Default::default()
        };
        let (sempre, recolhidos) = separar_avisos(&comparacao);
        assert_eq!(sempre.len(), 2);
        assert!(sempre[0].starts_with("Leitura incompleta"), "{}", sempre[0]);
        assert!(sempre[1].contains("escondidas"), "{}", sempre[1]);
        assert_eq!(recolhidos, ["aviso comum"]);
        let (sempre, recolhidos) = separar_avisos(&Comparacao::default());
        assert!(sempre.is_empty() && recolhidos.is_empty());
    }

    #[test]
    fn bancos_de_sistema_saem_das_listas() {
        let bancos: Vec<String> = ["information_schema", "vendas", "mysql", "sys", "performance_schema", "estoque"]
            .map(String::from)
            .to_vec();
        let escolhiveis: Vec<&str> = bancos_escolhiveis(&bancos).into_iter().map(String::as_str).collect();
        assert_eq!(escolhiveis, ["vendas", "estoque"]);
    }

    #[gpui_kit::test]
    fn bancos_de_sistema_nao_entram_nas_listas_dos_dois_lados(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                let bancos: Arc<Vec<String>> = Arc::new(
                    ["information_schema", "mysql", "performance_schema", "sys", "vendas"].map(String::from).to_vec(),
                );
                for i in 0..2 {
                    let conn = w.schemas.as_ref().unwrap().lado(i).conn.clone();
                    conn.update(cx, |c, _| c.databases = bancos.clone());
                }
                assert_eq!(w.opcoes_de_banco(0, cx), ["vendas"]);
                assert_eq!(w.opcoes_de_banco(1, cx), ["vendas"]);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn script_em_1280x800_mostra_15_linhas_e_rola_ate_a_linha_longa(cx: &mut TestAppContext) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.))))),
            ..Default::default()
        };
        let (handle, view) = janela_em(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico", options);
        abrir_com_dois_lados(cx, handle, &view);
        // bancos diferentes nos dois lados: o aviso "mesmo banco" ocuparia uma linha do topo
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.escolher_lado(1, Escolha { alias: None, db: Some("outro".into()) }, cx));
            window.render_frame(cx);
        })
        .unwrap();
        // típico (um aviso comum) e pior (os dois avisos críticos, que nunca somem, mais um comum)
        for pior in [false, true] {
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |w, cx| {
                    // 40 linhas de comentário e, no fim, uma instrução longa que só cabe rolando
                    let mut linhas: Vec<String> = (0..40).map(|i| format!("-- passo {i}")).collect();
                    linhas.push(format!("ALTER TABLE `t` COMMENT '{}';", "x".repeat(400)));
                    let comparacao = Comparacao {
                        script: linhas.join("\n"),
                        avisos: vec!["aviso comum".into()],
                        omitidos: if pior { vec!["view ou rotina `v`".into()] } else { Vec::new() },
                        sem_removidos: pior,
                        ..Default::default()
                    };
                    w.schemas.as_mut().unwrap().comparacao = Some(Arc::new(comparacao));
                    w.atualizar_vista(cx);
                });
                window.render_frame(cx);
                window.render_frame(cx);
                // no pior caso, o grupo crítico está desenhado (o clique só acha elemento desenhado) e o
                // grupo comum continua recolhido: clicar no crítico não o abre
                if pior {
                    window.click("cmp-avisos-sempre", cx);
                    window.render_frame(cx);
                    assert!(!view.read(cx).schemas.as_ref().unwrap().avisos_abertos);
                }
                let rolagem = view.read(cx).schemas.as_ref().unwrap().script_scroll.0.borrow().base_handle.clone();
                let area = rolagem.bounds();
                let janela = window.viewport_size();
                let caso = if pior { "pior" } else { "típico" };
                // no pior caso os avisos críticos ocupam a área e ela fica abaixo de 15 linhas (medido:
                // 294,5 px). Esconder aviso crítico para cumprir a contagem seria pior: esse caso não exige
                // as 15 linhas, só que a área caiba na janela.
                if !pior {
                    assert!(
                        f32::from(area.size.height) >= LINHAS_MINIMAS * ROW_H,
                        "{caso}: altura da área {:?}, menos que {LINHAS_MINIMAS} linhas",
                        area.size.height
                    );
                }
                let base = area.origin.y + area.size.height;
                assert!(base <= janela.height, "{caso}: base {base:?} abaixo da janela {:?}", janela.height);
                // a rolagem horizontal vai além de uma largura da área: a linha longa não é só 1 px maior
                let maximo = rolagem.max_offset();
                assert!(
                    f32::from(maximo.x) > f32::from(area.size.width),
                    "{caso}: a linha longa não rola além da área: {maximo:?}"
                );
            })
            .unwrap();
        }
    }

    /// Os avisos começam recolhidos, abrem e recolhem com um clique, e uma nova comparação os recolhe.
    #[gpui_kit::test]
    fn avisos_comecam_recolhidos_e_abrem_com_um_clique(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            window.activate_window();
            view.update(cx, |w, cx| {
                let geracao = w.schemas.as_ref().unwrap().geracao;
                let com_aviso = Comparacao { avisos: vec!["aviso de teste".into()], ..Default::default() };
                w.receber_comparacao(geracao, com_aviso, cx);
                assert!(!w.schemas.as_ref().unwrap().avisos_abertos);
            });
            window.render_frame(cx);
            window.render_frame(cx);
            // o clique no botão "Avisos da leitura" abre o grupo
            window.click("cmp-avisos", cx);
            window.render_frame(cx);
            assert!(view.read(cx).schemas.as_ref().unwrap().avisos_abertos);
            // filtrar (que refaz a vista) não recolhe os avisos
            view.update(cx, |w, cx| w.atualizar_vista(cx));
            assert!(view.read(cx).schemas.as_ref().unwrap().avisos_abertos);
            // outro clique recolhe
            window.click("cmp-avisos", cx);
            window.render_frame(cx);
            assert!(!view.read(cx).schemas.as_ref().unwrap().avisos_abertos);
            // uma nova comparação começa recolhida, mesmo com os avisos abertos antes
            window.click("cmp-avisos", cx);
            window.render_frame(cx);
            let geracao = view.read(cx).schemas.as_ref().unwrap().geracao;
            view.update(cx, |w, cx| w.receber_comparacao(geracao, Comparacao::default(), cx));
            assert!(!view.read(cx).schemas.as_ref().unwrap().avisos_abertos);
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[test]
    fn aviso_de_leitura_incompleta_lista_o_que_ficou_de_fora() {
        assert_eq!(aviso_incompleta(&[]), None);
        let aviso = aviso_incompleta(&["view ou rotina `v`".into(), "índice `ix` da tabela `t`".into()]).unwrap();
        assert!(aviso.starts_with("Leitura incompleta"), "{aviso}");
        assert!(aviso.contains("view ou rotina `v`, índice `ix` da tabela `t`"), "{aviso}");
    }

    /// Conexão sintética que nunca responde (a porta 1 recusa): os testes de cancelamento não usam rede.
    fn info_sintetica() -> ConnInfo {
        ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap()
    }

    /// Roda um futuro até o fim, sem executor: os futuros dos testes não esperam nada de verdade.
    fn executar<F: Future>(futuro: F) -> F::Output {
        let mut futuro = std::pin::pin!(futuro);
        let mut contexto = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(valor) = futuro.as_mut().poll(&mut contexto) {
                return valor;
            }
        }
    }

    #[test]
    fn kill_que_falha_muitas_vezes_nao_encerra_o_laco_antes_da_leitura() {
        let controle = Controle::novo(info_sintetica());
        controle.id.store(7, Ordering::SeqCst);
        // como `cancelar` faria: o laço já conta como em curso
        controle.kills.fetch_add(1, Ordering::SeqCst);
        let tentativas = std::cell::Cell::new(0u32);
        controle.laco(
            |id| {
                assert_eq!(id, 7);
                tentativas.set(tentativas.get() + 1);
                if tentativas.get() == 60 {
                    controle.terminou.store(true, Ordering::SeqCst);
                }
                // o `KILL` falha, como com o servidor fora do ar
                Err(DbError::Cancelled)
            },
            |_| {},
        );
        // 60 falhas seguidas (mais que o antigo limite de 40) e só então o laço para
        assert_eq!(tentativas.get(), 60);
        assert!(controle.encerrada());
    }

    #[test]
    fn intervalo_entre_kills_cresce_ate_o_teto() {
        let controle = Controle::novo(info_sintetica());
        controle.id.store(7, Ordering::SeqCst);
        controle.kills.fetch_add(1, Ordering::SeqCst);
        let decorrido = std::cell::Cell::new(Duration::ZERO);
        let instantes = std::cell::RefCell::new(Vec::new());
        controle.laco(
            |_| {
                instantes.borrow_mut().push(decorrido.get());
                if instantes.borrow().len() == 12 {
                    controle.terminou.store(true, Ordering::SeqCst);
                }
                Err(DbError::Cancelled)
            },
            |d| decorrido.set(decorrido.get() + d),
        );
        let entre: Vec<Duration> = instantes.borrow().windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(entre[0], INTERVALO_KILL, "{entre:?}");
        assert!(entre.windows(2).all(|w| w[0] <= w[1]), "{entre:?}");
        assert_eq!(entre.last(), Some(&INTERVALO_MAX), "{entre:?}");
    }

    #[test]
    fn cancelar_conta_o_laco_antes_de_a_thread_nascer() {
        let controle = Controle::novo(info_sintetica());
        controle.cancelar();
        // a thread não sai enquanto a leitura roda, então a contagem é a do próprio `cancelar`
        assert!(!controle.encerrada(), "o laço devia estar contado antes da thread");
        controle.terminou.store(true, Ordering::SeqCst);
    }

    #[test]
    fn tarefa_de_leitura_descartada_sem_rodar_marca_a_leitura_como_terminada() {
        let controle = Controle::novo(info_sintetica());
        let futuro = leitura_em_segundo_plano(controle.clone(), "sintetico".into());
        // a tela soltou o lado antes de a tarefa começar: ela nunca roda
        drop(futuro);
        assert!(controle.encerrada());
    }

    #[test]
    fn leitura_cancelada_nao_conecta_nem_manda_consulta() {
        let controle = Controle::novo(info_sintetica());
        controle.cancelado.store(true, Ordering::SeqCst);
        // se tentasse conectar, o erro seria o da porta recusada, não o cancelamento
        assert!(matches!(ler(&controle, "sintetico"), Err(DbError::Cancelled)));
    }

    #[test]
    fn tunel_so_fecha_depois_que_o_laco_de_kill_acaba() {
        let controle = Controle::novo(info_sintetica());
        controle.terminou.store(true, Ordering::SeqCst);
        // laço ativo: a leitura terminou, mas o `KILL` ainda pode abrir outro `ssh`
        controle.kills.fetch_add(1, Ordering::SeqCst);
        let soltas: LeiturasSoltas = Arc::new(Mutex::new(vec![controle.clone()]));
        let tunel = Arc::new(info_sintetica());
        let passos = std::cell::Cell::new(0u32);
        let fechados = std::cell::RefCell::new(Vec::new());
        executar(fechar_tuneis_quando_livres(
            || leituras_pendentes(&soltas),
            std::slice::from_ref(&tunel),
            || {
                passos.set(passos.get() + 1);
                // o laço termina só no passo 200 (20 s, bem depois dos 12 s do antigo prazo)
                if passos.get() == 200 {
                    controle.kills.fetch_sub(1, Ordering::SeqCst);
                }
                std::future::ready(())
            },
            |info| {
                assert_eq!(passos.get(), 200, "o túnel fechou com o laço ainda ativo");
                assert!(!leituras_pendentes(&soltas));
                fechados.borrow_mut().push(info.host.clone());
            },
        ));
        assert_eq!(fechados.borrow().len(), 1);
    }

    #[test]
    fn tunel_fecha_sem_espera_quando_nao_ha_leitura_pendente() {
        let soltas: LeiturasSoltas = Arc::new(Mutex::new(Vec::new()));
        let tunel = Arc::new(info_sintetica());
        let fechados = std::cell::Cell::new(0u32);
        executar(fechar_tuneis_quando_livres(
            || leituras_pendentes(&soltas),
            std::slice::from_ref(&tunel),
            || -> std::future::Ready<()> { panic!("não devia esperar") },
            |_| fechados.set(fechados.get() + 1),
        ));
        assert_eq!(fechados.get(), 1);
    }

    #[gpui_kit::test]
    fn fechar_com_leitura_em_curso_a_leva_para_o_registro_da_janela(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                let controle = Controle::novo(info_sintetica());
                let cmp = w.schemas.as_mut().unwrap();
                cmp.leituras.push(controle.clone());
                cmp.origem.situacao = Situacao::Lendo(controle.clone());
                w.fechar_comparacao(cx);
                assert!(!w.comparacao_aberta());
                // a leitura saiu com a tela e segue no registro até o fim dela
                assert_eq!(w.leituras_soltas.lock().unwrap().len(), 1);
                controle.terminou.store(true, Ordering::SeqCst);
            });
        })
        .unwrap();
    }

    fn roteiro_da_vista(w: &MainWindow) -> Arc<Roteiro> {
        w.schemas.as_ref().unwrap().vista.as_ref().unwrap().roteiro.clone()
    }

    #[gpui_kit::test]
    fn filtrar_reaproveita_o_roteiro_e_comparacao_nova_o_refaz(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |w, cx| {
                mostrar_resultado(w, cx);
                let primeiro = roteiro_da_vista(w);
                // tecla do filtro: a árvore é refeita, o script continua o mesmo
                w.atualizar_vista(cx);
                assert!(Arc::ptr_eq(&primeiro, &roteiro_da_vista(w)));
                // comparação nova: o script é classificado de novo
                mostrar_resultado(w, cx);
                assert!(!Arc::ptr_eq(&primeiro, &roteiro_da_vista(w)));
            });
        })
        .unwrap();
    }

    /// Com a comparação na tela, "Criar tabela…" (ou ＋ na lateral) não abre o editor por baixo dela: a
    /// própria comparação diz por quê, no aviso do topo, e nada muda na tela.
    #[gpui_kit::test]
    fn editor_recusado_com_a_comparacao_aberta_avisa_na_comparacao(cx: &mut TestAppContext) {
        let (handle, view) = janela(cx, "mysql://test:senha-sintetica@127.0.0.1:1/sintetico");
        abrir_com_dois_lados(cx, handle, &view);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |w, cx| w.open_table_editor(None, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.read(|cx| {
            let w = view.read(cx);
            assert!(w.editor_tabela.is_none(), "o editor não abre com a comparação na frente");
            let cmp = w.schemas.as_ref().expect("a comparação continua aberta");
            assert!(cmp.aviso.as_deref().is_some_and(|a| a.contains("Feche a comparação")), "aviso: {:?}", cmp.aviso);
        });
    }
}
