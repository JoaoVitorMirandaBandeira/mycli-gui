//! Tela do editor de tabela (#35): as abas Colunas, Índices e Chaves, o formulário do item
//! selecionado, o SQL que se atualiza enquanto a pessoa edita e as ações. As regras vêm de
//! `modelo` e de `mygui_core::table_edit`; aqui só desenha e encaminha.
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, Window, div, px, uniform_list,
};
use mygui_core::history::Outcome;
use mygui_core::table_edit::{CAMPO_PADRAO, Escolha, Nivel, Onde, Problema, Rascunho, TextosChave};
use mygui_db::alteracao::Cancelamento;
use mygui_db::{ConnInfo, LeituraTabela, Session};

use super::aplicar::{Desfecho, Servidor, aplicar};
use super::modelo::{Aba, Edicao, Resumo, aviso_nao_instantaneo, rotulo_algoritmo};
use crate::connection::Connection;
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// Confere, para a aplicação, se a aba de origem está ocupada. `None` = livre.
pub type Bloqueio = Rc<dyn Fn(&App) -> Option<&'static str>>;

/// Colunas de um índice como `(id, nome)`, escolhidas ou disponíveis.
type ListaColunas = Vec<(usize, String)>;

// Maior número de linhas que a lista de colunas desenhou num quadro (só nos testes).
#[cfg(test)]
thread_local! {
    static LINHAS_DESENHADAS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Para a lateral e a janela: o que a tela pede ao dono.
#[derive(Debug, Clone)]
pub enum EditorEvent {
    /// Uma instrução da aplicação terminou (com sucesso ou erro) e vai para o histórico.
    Executou { sql: String, outcome: Outcome, alias: String, db: String },
    /// SQL para abrir numa aba nova, sem executar (somente leitura, ou para revisar à mão).
    Sql(String),
    /// A pessoa fechou a tela (sem rascunho pendente, ou confirmou descartá-lo).
    Fechar,
}

/// Carga inicial: lendo, pronto para editar, ou falhou com o motivo.
enum Carga {
    Lendo,
    Pronta,
    Falhou(String),
}

/// O que a confirmação mostrou. A execução roda exatamente isto, e só se nada mudou desde então.
#[derive(Clone)]
struct Plano {
    instrucoes: Vec<String>,
    /// A tabela como foi lida (`None` ao criar).
    base: Option<LeituraTabela>,
    /// Nome da tabela no servidor hoje (é o que a pessoa digita em Produção).
    atual: String,
    /// O rascunho que gerou as instruções: depois de aplicar, é com ele que se vê o que ficou.
    aplicado: Rascunho,
}

/// Campos de texto da tela. Cada um é observado: o que a pessoa digita vai para o rascunho.
/// Clonar só copia as referências (`Entity`), então o render usa uma cópia sem emprestar `self`.
#[derive(Clone)]
struct Campos {
    nome: Entity<InputState>,
    motor: Entity<InputState>,
    conjunto: Entity<InputState>,
    collation: Entity<InputState>,
    comentario: Entity<InputState>,
    col_nome: Entity<InputState>,
    col_tipo: Entity<InputState>,
    col_padrao: Entity<InputState>,
    col_comentario: Entity<InputState>,
    ix_nome: Entity<InputState>,
    fk_nome: Entity<InputState>,
    fk_locais: Entity<InputState>,
    fk_tabela: Entity<InputState>,
    fk_refs: Entity<InputState>,
}

pub struct TabelaEditor {
    info: Arc<ConnInfo>,
    connection: Entity<Connection>,
    db: String,
    tabela: Option<String>,
    /// Bloqueio de outra parte da janela (ex.: transação aberta na aba), checado ao aplicar.
    bloqueio_externo: Bloqueio,
    carga: Carga,
    edicao: Option<Edicao>,
    aba: Aba,
    coluna: Option<usize>,
    indice: Option<usize>,
    chave: Option<usize>,
    campos: Campos,
    /// Foco ainda por dar: a tela o pega no primeiro desenho (o campo raiz só existe depois dele).
    focar_ao_abrir: bool,
    mensagem: Option<(bool, SharedString)>,
    aplicando: Option<Arc<Cancelamento>>,
    /// A tabela mudou por fora: o botão Recarregar aparece.
    recarregar_oferecido: bool,
    /// A conexão caiu numa instrução e a tabela não pôde ser relida: nova aplicação espera Recarregar.
    bloqueio_incerto: Option<String>,
    /// Erro da confirmação de Produção (nome digitado errado), mostrado dentro do diálogo.
    confirmacao_erro: Option<Entity<Option<SharedString>>>,
    foco: FocusHandle,
    _tarefa: Task<()>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for TabelaEditor {}

/// Se a coluna tem AUTO_INCREMENT no `extra` do servidor.
fn tem_ai(extra: &str) -> bool {
    extra.split_whitespace().any(|t| t.eq_ignore_ascii_case("auto_increment"))
}

/// Mensagens dos problemas que `filtro` escolhe, na ordem em que a validação os achou.
fn mensagens(problemas: &[Problema], filtro: impl Fn(&Problema) -> bool) -> Vec<String> {
    problemas.iter().filter(|p| filtro(p)).map(|p| p.mensagem.clone()).collect()
}

/// Posições de índices ou de chaves com problema: `de` diz, para cada `Onde`, a posição dos que são
/// do tipo de item da lista (índice ou chave), ou `None` para os outros.
fn posicoes(problemas: &[Problema], de: impl Fn(Onde) -> Option<usize>) -> Vec<usize> {
    problemas.iter().filter_map(|p| de(p.onde)).collect()
}

/// Mesmo servidor, banco e usuário (a senha não entra: digitá-la não muda o destino).
fn mesmo_destino(a: &ConnInfo, b: &ConnInfo) -> bool {
    a.host == b.host && a.port == b.port && a.user == b.user && a.db == b.db && a.ssh_host == b.ssh_host
}

/// Motivo do rodapé quando não há nada a aplicar (cor neutra: não é erro).
const SEM_MUDANCAS: &str = "Nada para aplicar: não há mudanças.";
/// Rascunho diferente da tabela que não gera SQL (ex.: só a grafia de um tipo). Não é "sem mudanças".
const SEM_SQL_COM_MUDANCA: &str = "Nada para aplicar: as mudanças não geram SQL.";
/// Largura reservada para as marcas da coluna (`AI`, `gerada`), presentes ou não. Cabe a mais larga
/// (`gerada`): coluna gerada não é AUTO_INCREMENT, então as duas não aparecem juntas.
const LARGURA_MARCAS: f32 = 56.;

/// Em Produção, o nome digitado na confirmação tem de ser o da tabela. `None` = pode executar.
fn conferir_nome(digitado: Option<&str>, atual: &str) -> Option<String> {
    match digitado {
        Some(d) if d != atual => Some(format!("Digite exatamente `{atual}` para confirmar.")),
        _ => None,
    }
}

impl TabelaEditor {
    /// Editor para a tabela `tabela` (ou uma tabela nova, com `None`) no banco `db` do destino.
    pub fn new(
        info: ConnInfo,
        connection: Entity<Connection>,
        db: String,
        tabela: Option<String>,
        bloqueio_externo: Bloqueio,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let campo = |window: &mut Window, cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx));
        let campos = Campos {
            nome: campo(window, cx),
            motor: campo(window, cx),
            conjunto: campo(window, cx),
            collation: campo(window, cx),
            comentario: campo(window, cx),
            col_nome: campo(window, cx),
            col_tipo: campo(window, cx),
            col_padrao: campo(window, cx),
            col_comentario: campo(window, cx),
            ix_nome: campo(window, cx),
            fk_nome: campo(window, cx),
            fk_locais: campo(window, cx),
            fk_tabela: campo(window, cx),
            fk_refs: campo(window, cx),
        };
        let mut subs = Vec::new();
        for input in [
            &campos.nome,
            &campos.motor,
            &campos.conjunto,
            &campos.collation,
            &campos.comentario,
            &campos.col_nome,
            &campos.col_tipo,
            &campos.col_padrao,
            &campos.col_comentario,
            &campos.ix_nome,
            &campos.fk_nome,
            &campos.fk_locais,
            &campos.fk_tabela,
            &campos.fk_refs,
        ] {
            subs.push(cx.observe(input, |this, _, cx| this.campo_mudou(cx)));
        }
        let mut this = TabelaEditor {
            info: Arc::new(info),
            connection,
            db,
            tabela,
            bloqueio_externo,
            carga: Carga::Lendo,
            edicao: None,
            aba: Aba::Colunas,
            coluna: None,
            indice: None,
            chave: None,
            campos,
            focar_ao_abrir: true,
            mensagem: None,
            aplicando: None,
            recarregar_oferecido: false,
            bloqueio_incerto: None,
            confirmacao_erro: None,
            foco: cx.focus_handle(),
            _tarefa: Task::ready(()),
            _subs: subs,
        };
        this.carregar(window, cx);
        this
    }

    /// Lê a tabela (ou só a versão, ao criar) fora da thread da interface.
    fn carregar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.carga = Carga::Lendo;
        let info = self.info.clone();
        let db = self.db.clone();
        let tabela = self.tabela.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info).map_err(|e| e.to_string())?;
            let server = s.server_info().map_err(|e| e.to_string())?;
            let versao = mygui_db::alteracao::versao_do_servidor(&server);
            let lida = match &tabela {
                Some(t) => Some(
                    s.ler_tabela(&db, t)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("a tabela `{t}` não existe mais no banco `{db}`"))?,
                ),
                None => None,
            };
            Ok::<_, String>((versao, lida))
        });
        self._tarefa = cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            _ = this.update_in(cx, |this, window, cx| {
                let db = this.db.clone();
                match r {
                    Ok((versao, Some(lida))) => {
                        this.edicao = Some(Edicao::de(&db, lida, versao));
                        this.carga = Carga::Pronta;
                    }
                    Ok((versao, None)) => {
                        this.edicao = Some(Edicao::nova(&db, versao));
                        this.carga = Carga::Pronta;
                    }
                    Err(e) => this.carga = Carga::Falhou(e),
                }
                this.carregar_campos_tabela(window, cx);
                cx.notify();
            });
        });
    }

    /// Põe nos campos da tabela os valores do rascunho (ao abrir e depois de aplicar).
    fn carregar_campos_tabela(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = &self.edicao else { return };
        let r = &e.rascunho;
        let pares = [
            (self.campos.nome.clone(), r.nome.clone()),
            (self.campos.motor.clone(), r.engine.clone()),
            (self.campos.conjunto.clone(), r.charset.clone()),
            (self.campos.collation.clone(), r.collation.clone()),
            (self.campos.comentario.clone(), r.comentario.clone()),
        ];
        for (input, valor) in pares {
            input.update(cx, |s, cx| s.set_value(valor, window, cx));
        }
    }

    /// Põe nos campos do item selecionado (coluna, índice, chave) os valores dele.
    fn carregar_campos_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = &self.edicao else { return };
        let r = &e.rascunho;
        let col = self.coluna.and_then(|id| r.coluna(id)).map(|c| {
            let padrao = match &c.coluna.padrao {
                Some(mygui_core::schema_diff::Padrao::Texto(t)) => t.clone(),
                Some(mygui_core::schema_diff::Padrao::Expressao(x)) => x.clone(),
                None => String::new(),
            };
            (c.coluna.nome.clone(), c.coluna.tipo.clone(), padrao, c.coluna.comentario.clone())
        });
        let ix = self.indice.and_then(|i| r.indices.get(i)).map(|ix| ix.nome.clone());
        let fk = self.chave.and_then(|i| r.chave_texto(i));
        let c = &self.campos;
        if let Some((nome, tipo, padrao, comentario)) = col {
            c.col_nome.update(cx, |s, cx| s.set_value(nome, window, cx));
            c.col_tipo.update(cx, |s, cx| s.set_value(tipo, window, cx));
            c.col_padrao.update(cx, |s, cx| s.set_value(padrao, window, cx));
            c.col_comentario.update(cx, |s, cx| s.set_value(comentario, window, cx));
        }
        if let Some(nome) = ix {
            c.ix_nome.update(cx, |s, cx| s.set_value(nome, window, cx));
        }
        if let Some(TextosChave { nome, locais, tabela_ref, referenciadas }) = fk {
            c.fk_nome.update(cx, |s, cx| s.set_value(nome, window, cx));
            c.fk_locais.update(cx, |s, cx| s.set_value(locais, window, cx));
            c.fk_tabela.update(cx, |s, cx| s.set_value(tabela_ref, window, cx));
            c.fk_refs.update(cx, |s, cx| s.set_value(referenciadas, window, cx));
        }
    }

    /// Um campo mudou: copia para o rascunho o que é do item da aba ativa. Só grava o que é
    /// diferente do que já está, para que abrir um item (que preenche os campos) não suje a edição.
    fn campo_mudou(&mut self, cx: &mut Context<Self>) {
        let Some(e) = &mut self.edicao else { return };
        let c = &self.campos;
        let text = |i: &Entity<InputState>| i.read(cx).value().to_string();
        let (nome, motor, conjunto, collation, comentario) =
            (text(&c.nome), text(&c.motor), text(&c.conjunto), text(&c.collation), text(&c.comentario));
        let r = &e.rascunho;
        if r.nome != nome
            || r.engine != motor
            || r.charset != conjunto
            || r.collation != collation
            || r.comentario != comentario
        {
            e.editar_campo(|r| {
                r.nome = nome;
                r.engine = motor;
                r.charset = conjunto;
                r.collation = collation;
                r.comentario = comentario;
            });
        }
        match self.aba {
            Aba::Colunas => {
                if let Some(id) = self.coluna {
                    let (nome, tipo, padrao, comentario) =
                        (text(&c.col_nome), text(&c.col_tipo), text(&c.col_padrao), text(&c.col_comentario));
                    let atual = e
                        .rascunho
                        .coluna(id)
                        .map(|x| (x.coluna.nome.clone(), x.coluna.tipo.clone(), x.coluna.comentario.clone()));
                    if let Some((n, t, cm)) = atual {
                        if n != nome {
                            e.renomear_coluna(id, &nome);
                        }
                        if t != tipo || cm != comentario {
                            e.editar_campo(|r| {
                                if let Some(x) = r.colunas.iter_mut().find(|x| x.id == id) {
                                    x.coluna.tipo = tipo.clone();
                                    x.coluna.comentario = comentario.clone();
                                }
                            });
                        }
                    }
                    // padrão: só o texto, e só quando é texto ou expressão e o texto mudou. Expressão
                    // vazia também entra (fica marcada e a validação a recusa): nada digitado se perde.
                    // Texto e expressão nunca recusam aqui; só NULL recusa, e ele não tem campo.
                    match e.rascunho.coluna(id).map(|x| Escolha::de(&x.coluna)) {
                        Some(Escolha::Texto(atual)) if atual != padrao => {
                            _ = e.definir_padrao_campo(id, &Escolha::Texto(padrao));
                        }
                        Some(Escolha::Expressao(atual)) if atual != padrao => {
                            _ = e.definir_padrao_campo(id, &Escolha::Expressao(padrao));
                        }
                        _ => {}
                    }
                }
            }
            Aba::Indices => {
                if let Some(i) = self.indice {
                    let nome = text(&c.ix_nome);
                    let atual = e.rascunho.indices.get(i).map(|ix| ix.nome.clone());
                    if atual.as_deref().is_some_and(|a| a != nome) {
                        e.renomear_indice(i, &nome);
                    }
                }
            }
            Aba::Chaves => {
                if let Some(i) = self.chave {
                    let texto = TextosChave {
                        nome: text(&c.fk_nome),
                        locais: text(&c.fk_locais),
                        tabela_ref: text(&c.fk_tabela),
                        referenciadas: text(&c.fk_refs),
                    };
                    // o que já está no rascunho (ou digitado e pendente) não é edição nova
                    if e.rascunho.chave_texto(i).as_ref() != Some(&texto) {
                        _ = e.definir_chave(i, texto);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Os campos mostram o que está no rascunho (inclusive o digitado que ainda não resolve), então
    /// trocar de item ou de aba não descarta nada: quando a pessoa volta, o texto está lá.
    fn selecionar_coluna(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.coluna = Some(id);
        self.carregar_campos_item(window, cx);
        cx.notify();
    }

    fn selecionar_indice(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.indice = Some(i);
        self.carregar_campos_item(window, cx);
        cx.notify();
    }

    fn selecionar_chave(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.chave = Some(i);
        self.carregar_campos_item(window, cx);
        cx.notify();
    }

    fn trocar_aba(&mut self, aba: Aba, window: &mut Window, cx: &mut Context<Self>) {
        self.aba = aba;
        self.carregar_campos_item(window, cx);
        cx.notify();
    }

    /// Escolhe o padrão da coluna selecionada. Expressão sem texto fica marcada (a validação mostra
    /// o motivo ao lado do campo) e não se perde ao trocar de item.
    fn escolher_padrao(&mut self, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        let texto = self.campos.col_padrao.read(cx).value().to_string();
        let (Some(id), Some(e)) = (self.coluna, self.edicao.as_mut()) else { return };
        let escolha = match kind {
            "nenhum" => Escolha::Nenhum,
            "nulo" => Escolha::Nulo,
            "texto" => Escolha::Texto(texto),
            _ => Escolha::Expressao(texto),
        };
        let erro = e.definir_padrao(id, &escolha).err();
        if let Some(erro) = erro {
            self.dizer(true, erro.to_string(), cx);
        }
        self.carregar_campos_item(window, cx);
        cx.notify();
    }

    /// Mensagem de resultado para a barra de baixo. `erro` pinta de vermelho.
    fn dizer(&mut self, erro: bool, texto: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.mensagem = Some((erro, texto.into()));
        cx.notify();
    }

    fn alterar<T>(&mut self, f: impl FnOnce(&mut Edicao) -> T) -> Option<T> {
        self.edicao.as_mut().map(f)
    }

    /// Resumo atual, ou `None` antes de a tabela carregar.
    fn resumo(&self) -> Option<Resumo> {
        self.edicao.as_ref().map(Edicao::resumo)
    }

    /// Motivo que impede aplicar agora, ou `None`. Checado ao abrir a confirmação, de novo ao
    /// executar, e mostrado no rodapé.
    pub fn motivo_de_nao_aplicar(&self, cx: &App) -> Option<String> {
        if self.aplicando.is_some() {
            return Some("Já há uma aplicação em andamento.".into());
        }
        // o SQL que sairia errado é o primeiro a corrigir: vem antes das recusas de conexão
        if let Some(m) = self.bloqueio_do_sql() {
            return Some(m);
        }
        let conexao = self.connection.read(cx);
        if conexao.read_only {
            return Some("Conexão somente leitura: use Copiar SQL ou Abrir numa aba. Nada é executado.".into());
        }
        if !mesmo_destino(&self.info, &conexao.info) {
            return Some("A conexão mudou desde a abertura: feche e reabra o editor.".into());
        }
        if let Some(m) = (self.bloqueio_externo)(cx) {
            return Some(m.into());
        }
        if let Some(m) = &self.bloqueio_incerto {
            return Some(m.clone());
        }
        self.motivo_do_sql()
    }

    /// Motivo de o SQL sair errado: problema de validação ou bloqueio do modelo (perda que o editor não
    /// lê). Copiar, abrir e aplicar se recusam por ele, com o mesmo texto. `None` quando não há.
    fn bloqueio_do_sql(&self) -> Option<String> {
        let r = self.resumo()?;
        // o primeiro problema diz o campo e o motivo, para a pessoa achar sem procurar na tela
        if let Some(p) = r.problemas.first() {
            let onde = match p.onde {
                Onde::Coluna(id) if p.campo == CAMPO_PADRAO => {
                    let nome = self.edicao.as_ref().map(|e| e.rascunho.nome_coluna(id)).unwrap_or_default();
                    format!("o padrão da coluna `{nome}`")
                }
                _ => p.campo.clone(),
            };
            return Some(format!("corrija {onde}: {}", p.mensagem));
        }
        r.bloqueios.first().cloned()
    }

    /// Motivo de o SQL não sair: o bloqueio dele, ou não haver nada a gerar. `None` = o SQL está completo.
    fn motivo_do_sql(&self) -> Option<String> {
        let Some(r) = self.resumo() else {
            return Some("A tabela ainda não carregou.".into());
        };
        if let Some(b) = self.bloqueio_do_sql() {
            return Some(b);
        }
        if r.instrucoes.is_empty() {
            // rascunho sujo que não gera SQL não é "sem mudanças"
            return Some(if self.sujo() { SEM_SQL_COM_MUDANCA } else { SEM_MUDANCAS }.into());
        }
        None
    }

    fn e_producao(&self, cx: &App) -> bool {
        self.connection.read(cx).environment == mygui_db::state_file::Environment::Production
    }

    /// SQL inteiro para copiar ou abrir numa aba. `Err` com o motivo quando ele não sai completo.
    fn sql_para_copiar(&self) -> Result<String, String> {
        if let Some(motivo) = self.motivo_do_sql() {
            return Err(motivo);
        }
        Ok(self.resumo().and_then(|r| r.sql()).unwrap_or_default())
    }

    /// O plano do que está na tela agora (o que a confirmação mostra e a execução roda).
    fn plano_atual(&self) -> Option<Plano> {
        let r = self.resumo()?;
        let e = self.edicao.as_ref()?;
        Some(Plano {
            instrucoes: r.instrucoes.clone(),
            base: e.lida.clone(),
            atual: e.nome_atual().to_string(),
            aplicado: e.rascunho.clone(),
        })
    }

    /// Abre a confirmação. Mudança que perde dados pede uma confirmação própria antes.
    fn pedir_aplicacao(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(motivo) = self.motivo_de_nao_aplicar(cx) {
            self.dizer(true, motivo, cx);
            return;
        }
        // o que se confirma é o que o rascunho guarda: a chave digitada que agora resolve entra nele
        self.alterar(|e| e.resolver_pendentes());
        let Some(r) = self.resumo() else { return };
        let Some(plano) = self.plano_atual() else { return };
        if r.perde_dados() {
            let perdas: Vec<String> =
                r.mudancas.iter().filter(|m| m.perde_dados).map(|m| m.descricao.clone()).collect();
            let weak = cx.entity().downgrade();
            window.open_dialog(cx, move |dialog, _, cx| {
                let p = Palette::of(cx);
                let (weak, perdas, plano) = (weak.clone(), perdas.clone(), plano.clone());
                dialog
                    .title("Esta mudança apaga ou converte dados")
                    .w(px(520.))
                    .on_ok(|_, _, _| false)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .children(perdas.into_iter().map(|t| div().text_color(p.err).child(t))),
                    )
                    .footer(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                button("perda-cancel", &p)
                                    .child("Cancelar")
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(button("perda-ok", &p).child("Entendo, seguir").on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let plano = plano.clone();
                                _ = weak.update(cx, |t, cx| t.confirmar_sql(plano, window, cx));
                            })),
                    )
            });
        } else {
            self.confirmar_sql(plano, window, cx);
        }
    }

    /// Mostra o SQL inteiro e pede o clique em "Executar". Enter não confirma.
    fn confirmar_sql(&mut self, plano: Plano, window: &mut Window, cx: &mut Context<Self>) {
        let producao = self.e_producao(cx);
        let typed = producao.then(|| cx.new(|cx| InputState::new(window, cx).placeholder("Nome da tabela")));
        let erro: Entity<Option<SharedString>> = cx.new(|_| None);
        self.confirmacao_erro = Some(erro.clone());
        let weak = cx.entity().downgrade();
        let sql = plano.instrucoes.join("\n\n");
        let atual = plano.atual.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (weak, sql, atual, typed, plano, erro) =
                (weak.clone(), sql.clone(), atual.clone(), typed.clone(), plano.clone(), erro.clone());
            let motivo = erro.read(cx).clone();
            let mut corpo = div().flex().flex_col().gap_2().child(
                div()
                    .id("sql-confirmacao")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(p.line)
                    .bg(p.bg2)
                    .font_family(Palette::mono(cx))
                    .text_size(px(12.5))
                    .child(sql),
            );
            if let Some(input) = &typed {
                corpo = corpo
                    .child(div().child(format!("Produção: digite exatamente `{atual}` para confirmar.")))
                    .child(div().debug_selector(|| "sql-nome".into()).child(Input::new(input)));
            }
            // o erro fica dentro do diálogo: é ali que a pessoa está olhando
            if let Some(m) = motivo {
                corpo = corpo.child(div().debug_selector(|| "sql-erro".into()).text_color(p.err).child(m));
            }
            dialog
                .title(format!("Aplicar alteração em {atual}?"))
                .w(px(620.))
                .on_ok(|_, _, _| false)
                .child(corpo)
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            button("sql-cancel", &p)
                                .child("Cancelar")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            primary("sql-run", &p).debug_selector(|| "sql-executar".into()).child("Executar").on_click(
                                move |_, window, cx| {
                                    let digitado = typed.as_ref().map(|i| i.read(cx).value().to_string());
                                    let fechar = weak
                                        .update(cx, |t, cx| {
                                            t.executar_se_confere(plano.clone(), digitado.as_deref(), window, cx)
                                        })
                                        .unwrap_or(false);
                                    if fechar {
                                        window.close_dialog(cx);
                                    }
                                },
                            ),
                        ),
                )
        });
    }

    /// Clique em "Executar" da confirmação. Em Produção, o nome digitado tem de ser o da tabela: se
    /// não for, o motivo vai para dentro do diálogo (que continua aberto) e nada roda. Devolve se o
    /// diálogo deve fechar.
    fn executar_se_confere(
        &mut self,
        plano: Plano,
        digitado: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let motivo = conferir_nome(digitado, &plano.atual);
        if let Some(erro) = &self.confirmacao_erro {
            erro.update(cx, |e, cx| {
                *e = motivo.clone().map(Into::into);
                cx.notify();
            });
        }
        if motivo.is_some() {
            window.refresh();
            return false;
        }
        self.executar_confirmado(plano, window, cx);
        true
    }

    /// Roda o plano confirmado. Confere de novo o destino e se o SQL ainda é o confirmado.
    fn executar_confirmado(&mut self, plano: Plano, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(motivo) = self.motivo_de_nao_aplicar(cx) {
            self.dizer(true, motivo, cx);
            return;
        }
        let Some(e) = &self.edicao else { return };
        let mudou = self.resumo().map(|r| r.instrucoes) != Some(plano.instrucoes.clone()) || e.lida != plano.base;
        if mudou {
            self.dizer(true, "O SQL mudou depois que a confirmação abriu. Confira de novo antes de aplicar.", cx);
            return;
        }
        let nome_novo = e.rascunho.nome.clone();
        let cancel = Arc::new(Cancelamento::default());
        self.aplicando = Some(cancel.clone());
        self.dizer(false, "Aplicando…", cx);
        let destino = Servidor { info: (*self.info).clone(), db: self.db.clone(), cancel };
        let work = cx.background_spawn(async move {
            let mut destino = destino;
            let inicio = Instant::now();
            let d = aplicar(&mut destino, plano.base.as_ref(), &nome_novo, &plano.instrucoes);
            (d, inicio.elapsed().as_millis() as u64, plano.instrucoes, plano.aplicado)
        });
        self._tarefa = cx.spawn_in(window, async move |this, cx| {
            let (d, ms, instrucoes, aplicado) = work.await;
            _ = this.update_in(cx, |this, window, cx| this.concluir(d, ms, &instrucoes, &aplicado, window, cx));
        });
        cx.notify();
    }

    /// Cancela a aplicação em andamento: `KILL QUERY` na conexão de execução, fora da thread da interface.
    fn cancelar_aplicacao(&mut self, cx: &mut Context<Self>) {
        let Some(cancel) = self.aplicando.clone() else { return };
        let info = self.info.clone();
        cx.background_spawn(async move { cancel.cancelar(&info) }).detach();
    }

    /// Põe a tabela relida como base do rascunho e segue a coluna selecionada para o id novo.
    /// `completo`: a aplicação terminou toda (senão o rascunho só é rebaseado, sem trocar).
    fn adotar(&mut self, t: &LeituraTabela, aplicado: &Rascunho, completo: bool) {
        let Some(e) = &mut self.edicao else { return };
        let mapa =
            if completo { e.depois_de_aplicar(t.clone(), aplicado) } else { e.depois_de_parar(t.clone(), aplicado) };
        if let Some(id) = self.coluna {
            self.coluna = mapa.iter().find(|(antes, _)| *antes == id).map(|(_, depois)| *depois);
        }
    }

    /// Conclui a aplicação. `aplicado` é o rascunho que gerou `instrucoes`.
    fn concluir(
        &mut self,
        d: Desfecho,
        ms: u64,
        instrucoes: &[String],
        aplicado: &Rascunho,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.aplicando = None;
        let alias = self.connection.read(cx).alias.clone().unwrap_or_default();
        let db = self.db.clone();
        // criando e nada foi criado: a tabela de mesmo nome (se existir) não é desta edição
        let criando = self.edicao.as_ref().is_some_and(|e| e.lida.is_none());
        let mut executadas = 0usize;
        match &d {
            Desfecho::Aplicada { tabela } => {
                executadas = instrucoes.len();
                match tabela {
                    Ok(Some(t)) => {
                        self.bloqueio_incerto = None;
                        self.adotar(t, aplicado, true);
                        self.dizer(false, "Alteração aplicada. A tabela foi relida.", cx);
                    }
                    Ok(None) => self.dizer(true, "Aplicada, mas a tabela não foi encontrada ao relê-la.", cx),
                    Err(e) => self.dizer(true, format!("Aplicada, mas não consegui reler a tabela: {e}"), cx),
                }
            }
            Desfecho::MudouPorFora { atual } => {
                self.recarregar_oferecido = atual.is_some();
                let texto = if atual.is_some() {
                    "A tabela mudou desde que foi aberta. Nada foi executado. Recarregar traz o estado atual (pede confirmação, porque descarta o rascunho)."
                } else {
                    "A tabela não existe mais. Nada foi executado."
                };
                self.dizer(true, texto, cx);
            }
            Desfecho::Parou { aplicadas, mensagem, cancelada, incerta, tabela } => {
                executadas = *aplicadas + usize::from(!cancelada);
                let total = instrucoes.len();
                let quem = if *cancelada { "Cancelado" } else { "Parou com erro" };
                let instrucao = aplicadas + 1;
                let texto = if *incerta {
                    format!(
                        "A conexão caiu na instrução {instrucao} de {total}: não se sabe se ela foi aplicada. {mensagem}"
                    )
                } else if *aplicadas == 0 {
                    let estado = if criando { "a tabela não foi criada." } else { "nada foi aplicado." };
                    format!("{quem} na primeira instrução: {estado} {mensagem}")
                } else {
                    format!(
                        "{quem} na instrução {instrucao} de {total}: as {aplicadas} anteriores já estão aplicadas. {mensagem}"
                    )
                };
                // criar que falhou logo, sem conexão caída: não relê, o nome pode ser de outra tabela
                let sem_reler = criando && !incerta && *aplicadas == 0;
                // criar com conexão caída: a tabela com o nome pode ser a que a aplicação criou ou
                // de outra pessoa, e o rascunho não a descreve. Não se adota.
                let criacao_incerta = criando && *incerta && *aplicadas == 0;
                let mut bloquear = false;
                if sem_reler {
                    self.dizer(true, texto, cx);
                } else {
                    match tabela {
                        Ok(Some(t)) if !criacao_incerta => {
                            let parada_no_lugar =
                                *incerta && self.edicao.as_ref().and_then(|e| e.lida.as_ref()) == Some(t);
                            self.bloqueio_incerto = None;
                            self.adotar(t, aplicado, false);
                            let nota = if parada_no_lugar {
                                " A tabela ainda está como antes: o servidor pode estar executando a instrução."
                            } else {
                                ""
                            };
                            self.dizer(
                                true,
                                format!("{texto} A tabela foi relida; o rascunho continua aberto.{nota}"),
                                cx,
                            );
                        }
                        Ok(Some(t)) => {
                            bloquear = true;
                            self.dizer(
                                true,
                                format!(
                                    "{texto} Existe uma tabela `{}` no banco, mas não se sabe se foi esta aplicação que a criou: não a adotei.",
                                    t.tabela.nome
                                ),
                                cx,
                            );
                        }
                        Ok(None) if criacao_incerta => self.dizer(true, "A tabela não existe agora.", cx),
                        Ok(None) => {
                            bloquear = *incerta;
                            self.dizer(true, format!("{texto} A tabela não foi encontrada ao relê-la."), cx);
                        }
                        Err(e) => {
                            bloquear = *incerta;
                            self.dizer(
                                true,
                                format!("{texto} Não consegui reler a tabela ({e}): releia antes de continuar."),
                                cx,
                            );
                        }
                    }
                }
                if bloquear {
                    self.bloqueio_incerto = Some(
                        "A conexão caiu numa instrução e a tabela não pôde ser conferida: Recarregar antes de aplicar de novo."
                            .into(),
                    );
                    self.recarregar_oferecido = true;
                }
            }
            Desfecho::NaoConferiu(e) => {
                self.dizer(true, format!("Não consegui conferir a tabela, nada foi executado: {e}"), cx)
            }
        }
        // histórico: as instruções que rodaram (ou a que falhou) entram como as outras execuções
        for (i, sql) in instrucoes.iter().enumerate().take(executadas) {
            let outcome = match &d {
                Desfecho::Parou { aplicadas, mensagem, .. } if i == *aplicadas => Outcome::Error(mensagem.clone()),
                _ => Outcome::Ok { ms, rows: None },
            };
            cx.emit(EditorEvent::Executou { sql: sql.clone(), outcome, alias: alias.clone(), db: db.clone() });
        }
        if matches!(d, Desfecho::Aplicada { .. } | Desfecho::Parou { .. }) {
            self.connection.update(cx, |c, cx| c.reload(cx));
        }
        self.carregar_campos_tabela(window, cx);
        self.carregar_campos_item(window, cx);
    }

    /// Recarregar. Com rascunho, pede confirmação: a tabela mudou por fora, e aplicar o rascunho
    /// por cima apagaria o que foi acrescentado (o rascunho não sabe dessas colunas).
    fn recarregar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.aplicando.is_some() {
            self.dizer(true, "Espere a aplicação terminar.", cx);
            return;
        }
        // criar: só confere se o nome ficou livre; nunca descarta o rascunho
        if self.edicao.as_ref().is_some_and(|e| e.lida.is_none()) {
            self.conferir_nome_criado(window, cx);
            return;
        }
        if !self.sujo() {
            self.recarregar_sem_rascunho(window, cx);
            return;
        }
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let weak = weak.clone();
            dialog
                .title("Descartar o rascunho e recarregar a tabela?")
                .w(px(480.))
                .on_ok(|_, _, _| false)
                .child(
                    div().child(
                        "Recarregar descarta as mudanças do rascunho e traz o estado atual da tabela no servidor.",
                    ),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            button("reload-manter", &p)
                                .child("Manter o rascunho")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(button("reload-descartar", &p).child("Descartar e recarregar").on_click(
                            move |_, window, cx| {
                                window.close_dialog(cx);
                                _ = weak.update(cx, |t, cx| t.recarregar_sem_rascunho(window, cx));
                            },
                        )),
                )
        });
    }

    /// Criar, depois de uma conexão caída: vê se o nome está livre. Não adota tabela nenhuma (ela
    /// pode não ser desta edição); só libera a aplicação quando o nome não existe.
    fn conferir_nome_criado(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((db, nome)) = self.edicao.as_ref().map(|e| (e.db.clone(), e.nome_atual().to_string())) else {
            return;
        };
        let info = self.info.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info).map_err(|e| e.to_string())?;
            s.ler_tabela(&db, &nome).map(|t| t.is_some()).map_err(|e| e.to_string())
        });
        self._tarefa = cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            _ = this.update_in(cx, |this, _, cx| match r {
                Ok(false) => {
                    this.bloqueio_incerto = None;
                    this.recarregar_oferecido = false;
                    this.dizer(false, "Nenhuma tabela com esse nome: a aplicação pode ser feita de novo.", cx);
                }
                Ok(true) => this.dizer(
                    true,
                    "Existe uma tabela com esse nome, mas não se sabe se foi esta aplicação que a criou: não a adotei. Troque o nome ou confira no servidor.",
                    cx,
                ),
                Err(e) => this.dizer(true, format!("Não consegui conferir o nome: {e}"), cx),
            });
        });
    }

    /// Relê a tabela e começa um rascunho novo a partir dela.
    fn recarregar_sem_rascunho(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((db, nome, novo, versao)) = self
            .edicao
            .as_ref()
            .filter(|e| e.lida.is_some())
            .map(|e| (e.db.clone(), e.nome_atual().to_string(), e.rascunho.nome.clone(), e.versao))
        else {
            return;
        };
        // com a conexão caída numa instrução, o RENAME pode ter passado: o nome antigo sumiu e a
        // tabela está com o nome do rascunho (o mesmo critério de `aplicar`)
        let tentar_novo = self.bloqueio_incerto.is_some();
        let info = self.info.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info).map_err(|e| e.to_string())?;
            let lida = s.ler_tabela(&db, &nome).map_err(|e| e.to_string())?;
            match lida {
                None if tentar_novo && novo != nome => s.ler_tabela(&db, &novo).map_err(|e| e.to_string()),
                outro => Ok(outro),
            }
        });
        self._tarefa = cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            _ = this.update_in(cx, |this, window, cx| match r {
                Ok(Some(lida)) => {
                    let db = this.db.clone();
                    this.edicao = Some(Edicao::de(&db, lida, versao));
                    this.recarregar_oferecido = false;
                    this.bloqueio_incerto = None;
                    this.coluna = None;
                    this.indice = None;
                    this.chave = None;
                    this.carregar_campos_tabela(window, cx);
                    this.carregar_campos_item(window, cx);
                    this.dizer(false, "Tabela recarregada. O rascunho anterior foi descartado.", cx);
                }
                Ok(None) => this.dizer(true, "A tabela não existe mais.", cx),
                Err(e) => this.dizer(true, format!("Não consegui recarregar: {e}"), cx),
            });
        });
    }

    /// Foco da tela: a janela o dá quando a tela cobre a aba, e os testes conferem que ele está com a tela.
    pub fn foco(&self) -> FocusHandle {
        self.foco.clone()
    }

    /// Recado da janela (um pedido recusado, por exemplo) na própria tela, que cobre a aba.
    pub(crate) fn avisar(&mut self, texto: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.dizer(true, texto, cx);
    }

    /// Fechar (botão, Esc ou Ctrl+W). Com rascunho pendente, pergunta antes; com aplicação em
    /// andamento, não fecha.
    pub fn pedir_fechar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.aplicando.is_some() {
            self.dizer(true, "Há uma aplicação em andamento: espere terminar ou cancele-a.", cx);
            return;
        }
        if !self.sujo() {
            cx.emit(EditorEvent::Fechar);
            return;
        }
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let weak = weak.clone();
            dialog
                .title("Descartar as alterações da tabela?")
                .w(px(460.))
                .on_ok(|_, _, _| false)
                .child(div().child("O rascunho ainda não foi aplicado. Fechar agora descarta as mudanças."))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            button("fechar-seguir", &p)
                                .child("Continuar editando")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(button("fechar-descartar", &p).child("Descartar").on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            _ = weak.update(cx, |_, cx| cx.emit(EditorEvent::Fechar));
                        })),
                )
        });
    }

    /// Abre o SQL atual numa aba nova, sem executar. Recusa, com o motivo, se o SQL não sai completo.
    fn abrir_sql(&mut self, cx: &mut Context<Self>) {
        match self.sql_para_copiar() {
            Ok(sql) => cx.emit(EditorEvent::Sql(sql)),
            Err(motivo) => self.dizer(true, motivo, cx),
        }
    }

    /// Copia o SQL atual. Recusa, com o motivo, se o SQL não sai completo.
    fn copiar_sql(&mut self, cx: &mut Context<Self>) {
        match self.sql_para_copiar() {
            Ok(sql) => cx.write_to_clipboard(ClipboardItem::new_string(sql)),
            Err(motivo) => self.dizer(true, motivo, cx),
        }
    }

    /// Há rascunho a guardar: mudança na tabela ou texto inválido ainda digitado num campo.
    pub fn sujo(&self) -> bool {
        self.edicao.as_ref().is_some_and(|e| e.sujo())
    }

    /// Há uma aplicação rodando (a janela não deve fechar nem a tela sair).
    pub fn aplicando(&self) -> bool {
        self.aplicando.is_some()
    }
}

impl Render for TabelaEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // ao abrir, o teclado vai para a tela já desenhada (Tab e digitação sem clicar antes)
        if std::mem::take(&mut self.focar_ao_abrir) {
            window.focus(&self.foco, cx);
        }
        let p = Palette::of(cx);
        let db = self.edicao.as_ref().map_or(self.db.as_str(), |e| e.db.as_str());
        let titulo = match &self.tabela {
            Some(t) => format!("Editar estrutura · {db}.{t}"),
            None => format!("Criar tabela · {db}"),
        };
        let pronta = matches!(self.carga, Carga::Pronta);
        let falha = match &self.carga {
            Carga::Falhou(e) => Some(e.clone()),
            _ => None,
        };
        let corpo: AnyElement = if pronta {
            self.corpo_pronto(&p, cx)
        } else {
            let texto = falha.clone().unwrap_or_else(|| "Lendo a tabela…".into());
            let cor = if falha.is_some() { p.err } else { p.mut_ };
            div().p_4().text_color(cor).child(texto).into_any_element()
        };
        let tentar = falha.is_some().then(|| {
            button("tentar-de-novo", &p).child("Tentar de novo").on_click(cx.listener(|this, _, window, cx| {
                this.info = this.connection.read(cx).info.clone();
                this.carregar(window, cx);
                cx.notify();
            }))
        });
        div()
            .id("editor-tabela")
            .track_focus(&self.foco)
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg)
            .text_color(p.fg)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    this.pedir_fechar(window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(p.line)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(titulo))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_color(p.mut_).child(self.estado_texto()))
                            .children(tentar)
                            .child(
                                button("fechar-editor", &p)
                                    .child("Fechar")
                                    .on_click(cx.listener(|this, _, window, cx| this.pedir_fechar(window, cx))),
                            ),
                    ),
            )
            .child(corpo)
    }
}

impl TabelaEditor {
    /// Cabeçalho: quantas instruções saem, ou por que não saem. "Sem mudanças" só quando não há edição
    /// nenhuma: rascunho sujo que não sai diz o problema.
    fn estado_texto(&self) -> String {
        let Some(r) = self.resumo() else { return String::new() };
        if r.sql().is_some() {
            return format!("{} instrução(ões) no ALTER", r.instrucoes.len());
        }
        if !self.sujo() {
            return "sem mudanças".into();
        }
        if !r.problemas.is_empty() {
            "mudanças com erro".into()
        } else if !r.bloqueios.is_empty() {
            "mudanças bloqueadas".into()
        } else {
            "mudanças sem SQL".into()
        }
    }

    /// Caixa de SQL do painel: o SQL quando ele sai completo; senão, o motivo (nunca o SQL incompleto).
    fn texto_sql_painel(&self, r: &Resumo) -> String {
        if let Some(sql) = r.sql() {
            return sql;
        }
        if !self.sujo() {
            return "-- sem mudanças".into();
        }
        format!("-- {}", self.motivo_do_sql().unwrap_or_default())
    }

    fn corpo_pronto(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(resumo) = self.resumo() else { return div().into_any_element() };
        let campos = self.campos.clone();
        let tabs = div().flex().gap_1().px_3().py_1().children(
            [(Aba::Colunas, "Colunas"), (Aba::Indices, "Índices"), (Aba::Chaves, "Chaves estrangeiras")]
                .into_iter()
                .enumerate()
                .map(|(i, (aba, rotulo))| {
                    let ativa = self.aba == aba;
                    button(("aba", i), p)
                        .px_2()
                        .py_1()
                        .debug_selector(move || format!("aba-{i}"))
                        .when(ativa, |b| b.font_weight(FontWeight::SEMIBOLD).text_color(p.fg))
                        .on_click(cx.listener(move |this, _, window, cx| this.trocar_aba(aba, window, cx)))
                        .child(rotulo)
                }),
        );
        let conteudo = match self.aba {
            Aba::Colunas => self.aba_colunas(p, &campos, cx),
            Aba::Indices => self.aba_indices(p, &campos, cx),
            Aba::Chaves => self.aba_chaves(p, &campos, cx),
        };
        // os erros da tabela ficam ao lado do campo que os causou (o nome, o motor…)
        let erros_da_tabela =
            |campo: &str| mensagens(&resumo.problemas, |pr| pr.onde == Onde::Tabela && pr.campo == campo);
        let campos_tabela = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .px_3()
            .py_2()
            .child(campo_com_erros("Nome", &campos.nome, p, &erros_da_tabela("tabela")))
            .child(campo_com_erros("Motor", &campos.motor, p, &erros_da_tabela("motor")))
            .child(campo_com_erros("Conjunto", &campos.conjunto, p, &erros_da_tabela("conjunto de caracteres")))
            .child(campo_com_erros("Collation", &campos.collation, p, &erros_da_tabela("collation")))
            .child(campo_texto("Comentário", &campos.comentario, p));
        let painel = self.painel_lateral(&resumo, p, cx);
        let rodape = self.rodape(p, cx);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(campos_tabela)
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap_3()
                    .px_3()
                    .child(div().flex_1().min_w_0().min_h_0().flex().flex_col().child(conteudo))
                    .debug_selector(|| "editor-corpo".into())
                    .child(painel),
            )
            .child(rodape)
            .into_any_element()
    }

    fn aba_colunas(&mut self, p: &Palette, campos: &Campos, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = &self.edicao else { return div().into_any_element() };
        let problemas = e.resumo().problemas;
        // colunas com problema pintam o nome de vermelho; o problema da lista toda vai junto dela
        let com_erro: Vec<usize> = problemas
            .iter()
            .filter_map(|pr| match pr.onde {
                Onde::Coluna(id) => Some(id),
                _ => None,
            })
            .collect();
        let geral = mensagens(&problemas, |pr| pr.onde == Onde::Colunas);
        let linhas: Vec<(usize, String, String, bool, bool, bool, bool)> = e
            .rascunho
            .colunas
            .iter()
            .map(|c| {
                (
                    c.id,
                    c.coluna.nome.clone(),
                    c.coluna.tipo.clone(),
                    c.coluna.nulo,
                    tem_ai(&c.coluna.extra),
                    c.coluna.gerada.is_some(),
                    com_erro.contains(&c.id),
                )
            })
            .collect();
        let selecionada = self.coluna;
        let total = linhas.len();
        let lista = uniform_list(
            "colunas-editor",
            total,
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                let p = Palette::of(cx);
                #[cfg(test)]
                LINHAS_DESENHADAS.with(|c| c.set(c.get().max(range.len())));
                range
                    .map(|i| {
                        let (id, nome, tipo, nulo, ai, gerada, erro) = linhas[i].clone();
                        let sel = selecionada == Some(id);
                        div()
                            .id(("col", i))
                            .h(px(24.))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .cursor_pointer()
                            .when(sel, |d| d.bg(p.bg3))
                            .on_click(cx.listener(move |this, _, window, cx| this.selecionar_coluna(id, window, cx)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(erro, |d| d.text_color(p.err))
                                    .child(nome)
                                    .debug_selector(move || format!("col-nome-{i}")),
                            )
                            // o tipo tem a sua largura fixa, e as marcas (`AI`, `gerada`) ficam reservadas à
                            // direita dele, com ou sem marca: a linha com marca não empurra a nulidade dela
                            .child(
                                div()
                                    .w(px(160.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .debug_selector(move || format!("col-tipo-{i}"))
                                    .child(div().flex_1().min_w_0().truncate().text_color(p.mut_).child(tipo))
                                    .child(
                                        div()
                                            .w(px(LARGURA_MARCAS))
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .debug_selector(move || format!("col-marcas-{i}"))
                                            .children(ai.then(|| div().text_color(p.ok).child("AI")))
                                            .children(gerada.then(|| div().text_color(p.warn).child("gerada"))),
                                    ),
                            )
                            // "NOT NULL" é a palavra mais larga: largura fixa e sem quebra de linha
                            .child(
                                div()
                                    .w(px(80.))
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_color(p.mut_)
                                    .child(if nulo { "NULL" } else { "NOT NULL" })
                                    .debug_selector(move || format!("col-nulo-{i}")),
                            )
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h(px(120.))
        .border_1()
        .border_color(p.line)
        .rounded(px(6.));

        let pode_desfazer = self.edicao.as_ref().is_some_and(|e| e.pode_desfazer());
        let acoes = div()
            .flex()
            .gap_2()
            .py_1()
            .child(button("col-add", p).child("＋ Coluna").on_click(cx.listener(|this, _, window, cx| {
                if let Some(id) = this.alterar(|e| e.adicionar_coluna()) {
                    this.selecionar_coluna(id, window, cx);
                }
            })))
            .child(button("col-up", p).child("↑").on_click(cx.listener(|this, _, window, cx| {
                if let Some(id) = this.coluna {
                    this.alterar(|e| e.mover_coluna(id, -1));
                    this.carregar_campos_item(window, cx);
                    cx.notify();
                }
            })))
            .child(button("col-down", p).child("↓").on_click(cx.listener(|this, _, window, cx| {
                if let Some(id) = this.coluna {
                    this.alterar(|e| e.mover_coluna(id, 1));
                    this.carregar_campos_item(window, cx);
                    cx.notify();
                }
            })))
            .child(button("col-remove", p).child("Remover").on_click(cx.listener(|this, _, window, cx| {
                if let Some(id) = this.coluna.take() {
                    this.alterar(|e| e.remover_coluna(id));
                    this.carregar_campos_item(window, cx);
                    cx.notify();
                }
            })))
            .child(button("undo", p).when(!pode_desfazer, |b| b.opacity(0.5)).child("Desfazer").on_click(cx.listener(
                |this, _, window, cx| {
                    this.alterar(|e| e.desfazer());
                    this.carregar_campos_tabela(window, cx);
                    this.carregar_campos_item(window, cx);
                    cx.notify();
                },
            )));

        // lista e formulário dividem a altura que sobra; o formulário rola sozinho, e o rodapé
        // (fora desta área) nunca é coberto
        let formulario = self.formulario_coluna(p, campos, cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(acoes)
            .child(lista)
            .children(geral.into_iter().map(|t| div().text_color(p.err).child(t)))
            .child(
                div()
                    .id("coluna-formulario")
                    .debug_selector(|| "coluna-formulario".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(formulario),
            )
            .into_any_element()
    }

    fn formulario_coluna(&mut self, p: &Palette, campos: &Campos, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.coluna else {
            return div().text_color(p.mut_).child("Selecione uma coluna para editar.").into_any_element();
        };
        let Some(e) = &self.edicao else { return div().into_any_element() };
        let Some(c) = e.rascunho.coluna(id) else {
            return div().text_color(p.mut_).child("A coluna não existe mais.").into_any_element();
        };
        let escolha = Escolha::de(&c.coluna);
        let nulo = c.coluna.nulo;
        let ai = tem_ai(&c.coluna.extra);
        let gerada = c.coluna.gerada.is_some();
        let problemas: Vec<Problema> =
            e.resumo().problemas.into_iter().filter(|pr| pr.onde == Onde::Coluna(id)).collect();
        // o erro do padrão fica ao lado do campo do valor; o da coluna (nome, tipo…) fica no fim
        let erros_padrao = mensagens(&problemas, |pr| pr.campo == CAMPO_PADRAO);
        let erros_coluna = mensagens(&problemas, |pr| pr.campo != CAMPO_PADRAO);
        let kind = |k: &'static str| {
            matches!(
                (k, &escolha),
                ("nenhum", Escolha::Nenhum)
                    | ("nulo", Escolha::Nulo)
                    | ("texto", Escolha::Texto(_))
                    | ("expr", Escolha::Expressao(_))
            )
        };
        // NULL e "Nenhum" são o mesmo no servidor (sem padrão): só mostra o que faz sentido para a coluna
        let opcoes = [("nenhum", "Nenhum"), ("nulo", "NULL"), ("texto", "Texto"), ("expr", "Expressão")]
            .into_iter()
            .filter(|(k, _)| if nulo { *k != "nenhum" } else { *k != "nulo" });
        let padrao_botoes = div().flex().gap_1().children(opcoes.map(|(k, r)| {
            button(k, p)
                .px_2()
                .debug_selector(move || format!("padrao-{k}"))
                .when(kind(k), |b| b.font_weight(FontWeight::SEMIBOLD))
                .when(gerada, |b| b.opacity(0.5).cursor_default())
                .when(!gerada, |b| {
                    b.on_click(cx.listener(move |this, _, window, cx| this.escolher_padrao(k, window, cx)))
                })
                .child(r)
        }));
        // sem padrão (NULL ou Nenhum), não há texto para digitar: o campo do valor só existe com texto ou expressão
        let mostra_valor = matches!(escolha, Escolha::Texto(_) | Escolha::Expressao(_));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .border_1()
            .border_color(p.line)
            .rounded(px(6.))
            .child(div().debug_selector(|| "campo-col-nome".into()).child(campo_texto(
                "Nome da coluna",
                &campos.col_nome,
                p,
            )))
            .child(div().debug_selector(|| "campo-col-tipo".into()).child(campo_texto("Tipo", &campos.col_tipo, p)))
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .child(Checkbox::new("col-nulo").label("Aceita NULL").checked(nulo).on_click(cx.listener(
                        |this, checked: &bool, _, cx| {
                            if let Some(id) = this.coluna {
                                this.alterar(|e| {
                                    e.editar(|r| {
                                        if let Some(c) = r.colunas.iter_mut().find(|c| c.id == id) {
                                            c.coluna.nulo = *checked;
                                        }
                                    })
                                });
                                cx.notify();
                            }
                        },
                    )))
                    .child(Checkbox::new("col-ai").label("AUTO_INCREMENT").checked(ai).on_click(cx.listener(
                        |this, checked: &bool, _, cx| {
                            if let Some(id) = this.coluna {
                                this.alterar(|e| e.definir_auto_increment(id, *checked));
                                cx.notify();
                            }
                        },
                    ))),
            )
            .child(div().flex().flex_col().gap_1().child(div().text_color(p.mut_).child("Padrão")).child(padrao_botoes))
            .children(mostra_valor.then(|| {
                div().debug_selector(|| "campo-col-padrao".into()).child(campo_com_erros(
                    "Valor do padrão (texto ou expressão)",
                    &campos.col_padrao,
                    p,
                    &erros_padrao,
                ))
            }))
            .child(campo_texto("Comentário", &campos.col_comentario, p))
            .children(gerada.then(|| div().text_color(p.mut_).child("Coluna gerada: a expressão não é editada aqui.")))
            .children(erros_coluna.into_iter().map(|t| div().text_color(p.err).child(t)))
            .into_any_element()
    }

    fn aba_indices(&mut self, p: &Palette, campos: &Campos, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = &self.edicao else { return div().into_any_element() };
        let indices: Vec<(usize, String, usize)> =
            e.rascunho.indices.iter().enumerate().map(|(i, ix)| (i, ix.nome.clone(), ix.colunas.len())).collect();
        let com_erro = posicoes(&e.resumo().problemas, |o| match o {
            Onde::Indice(i) => Some(i),
            _ => None,
        });
        let lista = div().flex().flex_col().gap_1().children(indices.into_iter().map(|(i, nome, n)| {
            let sel = self.indice == Some(i);
            div()
                .id(("ix", i))
                .px_2()
                .py_1()
                .cursor_pointer()
                .when(sel, |d| d.bg(p.bg3))
                .when(com_erro.contains(&i), |d| d.text_color(p.err))
                .on_click(cx.listener(move |this, _, window, cx| this.selecionar_indice(i, window, cx)))
                .child(format!("{nome} ({n} coluna(s))"))
        }));
        let acoes = div()
            .flex()
            .gap_2()
            .child(button("ix-add", p).child("＋ Índice").on_click(cx.listener(|this, _, window, cx| {
                this.alterar(|e| e.adicionar_indice());
                let n = this.edicao.as_ref().map_or(0, |e| e.rascunho.indices.len());
                if n > 0 {
                    this.selecionar_indice(n - 1, window, cx);
                }
            })))
            .child(button("ix-remove", p).child("Remover").on_click(cx.listener(|this, _, window, cx| {
                if let Some(i) = this.indice.take() {
                    this.alterar(|e| e.remover_indice(i));
                    this.carregar_campos_item(window, cx);
                    cx.notify();
                }
            })));
        let detalhe = match self
            .indice
            .and_then(|i| self.edicao.as_ref().and_then(|e| e.rascunho.indices.get(i).map(|ix| (i, ix.clone()))))
        {
            None => div().text_color(p.mut_).child("Selecione um índice.").into_any_element(),
            Some((i, ix)) => {
                let unico = ix.unico;
                let (escolhidas, disponiveis): (ListaColunas, ListaColunas) = match &self.edicao {
                    Some(e) => (
                        ix.colunas.iter().map(|c| (c.coluna, e.rascunho.nome_coluna(c.coluna))).collect(),
                        e.rascunho
                            .colunas
                            .iter()
                            .filter(|c| !ix.colunas.iter().any(|x| x.coluna == c.id))
                            .map(|c| (c.id, c.coluna.nome.clone()))
                            .collect(),
                    ),
                    None => (Vec::new(), Vec::new()),
                };
                let total = escolhidas.len();
                let ordem = div().flex().flex_col().gap_1().children(escolhidas.into_iter().enumerate().map(
                    |(pos, (id, nome))| {
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().child(format!("{}. {nome}", pos + 1)))
                            .child(
                                button(("ixc-up", pos), p)
                                    .px_1()
                                    .when(pos == 0, |b| b.opacity(0.4))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.alterar(|e| e.mover_coluna_indice(i, pos, -1));
                                        cx.notify();
                                    }))
                                    .child("↑"),
                            )
                            .child(
                                button(("ixc-down", pos), p)
                                    .px_1()
                                    .when(pos + 1 == total, |b| b.opacity(0.4))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.alterar(|e| e.mover_coluna_indice(i, pos, 1));
                                        cx.notify();
                                    }))
                                    .child("↓"),
                            )
                            .child(
                                button(("ixc-rm", pos), p)
                                    .px_1()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.alterar(|e| e.alternar_coluna_indice(i, id));
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            )
                    },
                ));
                // colunas que ainda não estão no índice: lista virtualizada (a tabela pode ter 500)
                let n_disp = disponiveis.len();
                let picker = uniform_list(
                    "ix-colunas",
                    n_disp,
                    cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                        let p = Palette::of(cx);
                        range
                            .map(|k| {
                                let (id, nome) = disponiveis[k].clone();
                                div()
                                    .id(("ixp", k))
                                    .h(px(22.))
                                    .px_2()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.bg3))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.alterar(|e| e.alternar_coluna_indice(i, id));
                                        cx.notify();
                                    }))
                                    .child(format!("＋ {nome}"))
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .h(px(140.))
                .border_1()
                .border_color(p.line)
                .rounded(px(6.));
                let problemas: Vec<String> = self
                    .edicao
                    .as_ref()
                    .map(|e| {
                        e.resumo()
                            .problemas
                            .into_iter()
                            .filter(|pr| pr.onde == Onde::Indice(i))
                            .map(|pr| pr.mensagem)
                            .collect()
                    })
                    .unwrap_or_default();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(campo_texto("Nome do índice", &campos.ix_nome, p))
                    .child(Checkbox::new("ix-unico").label("Único").checked(unico).on_click(cx.listener(
                        move |this, checked: &bool, _, cx| {
                            this.alterar(|e| e.definir_unico(i, *checked));
                            cx.notify();
                        },
                    )))
                    .child(div().text_color(p.mut_).child("Ordem das colunas"))
                    .child(ordem)
                    .child(div().text_color(p.mut_).child("Adicionar coluna"))
                    .child(picker)
                    .children(problemas.into_iter().map(|t| div().text_color(p.err).child(t)))
                    .into_any_element()
            }
        };
        // a lista tem altura limitada; o detalhe rola dentro da altura que sobra (o rodapé não é coberto)
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(acoes)
            .child(div().id("lista-itens").max_h(px(160.)).overflow_y_scroll().child(lista))
            .child(div().id("detalhe-item").flex_1().min_h_0().overflow_y_scroll().child(detalhe))
            .into_any_element()
    }

    fn aba_chaves(&mut self, p: &Palette, campos: &Campos, cx: &mut Context<Self>) -> AnyElement {
        let Some(e) = &self.edicao else { return div().into_any_element() };
        // o nome que aparece é o digitado, se a chave tem texto pendente
        let chaves: Vec<(usize, String)> = (0..e.rascunho.chaves.len())
            .map(|i| (i, e.rascunho.chave_texto(i).map(|t| t.nome).unwrap_or_default()))
            .collect();
        let com_erro = posicoes(&e.resumo().problemas, |o| match o {
            Onde::Chave(i) => Some(i),
            _ => None,
        });
        let lista = div().flex().flex_col().gap_1().children(chaves.into_iter().map(|(i, nome)| {
            let sel = self.chave == Some(i);
            div()
                .id(("fk", i))
                .px_2()
                .py_1()
                .cursor_pointer()
                .when(sel, |d| d.bg(p.bg3))
                .when(com_erro.contains(&i), |d| d.text_color(p.err))
                .debug_selector(move || format!("fk-item-{i}"))
                .on_click(cx.listener(move |this, _, window, cx| this.selecionar_chave(i, window, cx)))
                .child(nome)
        }));
        let acoes = div()
            .flex()
            .gap_2()
            .child(button("fk-add", p).debug_selector(|| "fk-add".into()).child("＋ Chave").on_click(cx.listener(
                |this, _, window, cx| {
                    this.alterar(|e| e.adicionar_chave());
                    let n = this.edicao.as_ref().map_or(0, |e| e.rascunho.chaves.len());
                    if n > 0 {
                        this.selecionar_chave(n - 1, window, cx);
                    }
                },
            )))
            .child(button("fk-remove", p).debug_selector(|| "fk-remove".into()).child("Remover").on_click(
                cx.listener(|this, _, window, cx| {
                    if let Some(i) = this.chave.take() {
                        this.alterar(|e| e.remover_chave(i));
                        this.carregar_campos_item(window, cx);
                        cx.notify();
                    }
                }),
            ));
        let detalhe = match self.chave {
            Some(i) if i < e.rascunho.chaves.len() => {
                let f = &e.rascunho.chaves[i];
                let acao = |delete: bool, atual: &str| {
                    let mut botoes = div().flex().gap_1();
                    for (k, rotulo) in ["", "CASCADE", "SET NULL", "RESTRICT", "NO ACTION"].into_iter().enumerate() {
                        let marcado = atual.eq_ignore_ascii_case(rotulo);
                        botoes = botoes.child(
                            button(("acao", (i * 2 + usize::from(delete)) * 10 + k), p)
                                .px_1()
                                .when(marcado, |b| b.font_weight(FontWeight::SEMIBOLD))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.alterar(|e| e.definir_acao_chave(i, delete, rotulo));
                                    cx.notify();
                                }))
                                .child(if rotulo.is_empty() { "padrão" } else { rotulo }),
                        );
                    }
                    botoes
                };
                let problemas: Vec<String> = e
                    .resumo()
                    .problemas
                    .into_iter()
                    .filter(|pr| pr.onde == Onde::Chave(i))
                    .map(|pr| pr.mensagem)
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(campo_texto("Nome", &campos.fk_nome, p))
                    .child(campo_texto("Colunas locais (separadas por vírgula)", &campos.fk_locais, p))
                    .child(campo_texto("Tabela referenciada", &campos.fk_tabela, p))
                    .child(campo_texto("Colunas referenciadas (separadas por vírgula)", &campos.fk_refs, p))
                    .child(div().text_color(p.mut_).child("ON DELETE"))
                    .child(acao(true, &f.on_delete))
                    .child(div().text_color(p.mut_).child("ON UPDATE"))
                    .child(acao(false, &f.on_update))
                    .children(problemas.into_iter().map(|t| div().text_color(p.err).child(t)))
                    .into_any_element()
            }
            _ => div().text_color(p.mut_).child("Selecione uma chave estrangeira.").into_any_element(),
        };
        // a lista tem altura limitada; o detalhe rola dentro da altura que sobra (o rodapé não é coberto)
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(acoes)
            .child(div().id("lista-itens").max_h(px(160.)).overflow_y_scroll().child(lista))
            .child(div().id("detalhe-item").flex_1().min_h_0().overflow_y_scroll().child(detalhe))
            .into_any_element()
    }

    /// Painel da direita: bloqueios, problemas, avisos, mudanças, algoritmo e o SQL.
    fn painel_lateral(&self, r: &Resumo, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let bloqueios = r.bloqueios.iter().map(|b| div().text_color(p.err).child(b.clone()));
        // uma mensagem que vale para mais de um campo (AUTO_INCREMENT nas duas colunas) aparece uma vez só
        let mut vistas: Vec<String> = Vec::new();
        for pr in &r.problemas {
            if !vistas.contains(&pr.mensagem) {
                vistas.push(pr.mensagem.clone());
            }
        }
        let problemas = vistas.into_iter().map(|m| div().text_color(p.err).child(m));
        let avisos = r.avisos.iter().map(|a| div().text_color(p.warn).child(a.clone()));
        let mudancas = r.mudancas.iter().map(|m| {
            div().text_color(if m.perde_dados { p.err } else { p.fg }).child(format!(
                "{}{}",
                if m.perde_dados { "⚠ " } else { "" },
                m.descricao
            ))
        });
        let motivo = r.algoritmo.as_ref().map(|a| a.motivo.clone()).unwrap_or_default();
        let copia = r.copia_tabela().then(|| {
            div()
                .text_color(p.warn)
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("Esta alteração vai copiar a tabela inteira (ALGORITHM=COPY): {motivo}"))
        });
        let pode_copiar = r.pode_copiar_tabela().then(|| {
            div().text_color(p.warn).font_weight(FontWeight::SEMIBOLD).child(format!(
                "Esta alteração pode copiar a tabela inteira, e não se sabe se o servidor evita a cópia: {motivo}"
            ))
        });
        // o banner acima já diz do algoritmo: a linha de baixo não repete
        let destaque = copia.is_some() || pode_copiar.is_some();
        let algoritmo = r.algoritmo.as_ref().filter(|_| !destaque).map(|a| {
            if a.nivel == Nivel::Instantaneo {
                div().text_color(p.ok).child(format!("{}: {}", rotulo_algoritmo(a), a.motivo))
            } else {
                div().text_color(p.warn).child(aviso_nao_instantaneo(a))
            }
        });
        let sql = self.texto_sql_painel(r);
        div()
            .id("painel-editor")
            .w(px(360.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .overflow_y_scroll()
            .children(bloqueios)
            .children(problemas)
            .children(copia)
            .children(pode_copiar)
            .children(avisos)
            .children(mudancas)
            .children(algoritmo)
            .child(
                div()
                    .id("sql-editor")
                    .flex_1()
                    .min_h(px(120.))
                    .overflow_y_scroll()
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(p.line)
                    .bg(p.bg2)
                    .font_family(Palette::mono(cx))
                    .text_size(px(12.5))
                    .child(sql),
            )
            .into_any_element()
    }

    fn rodape(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let aplicando = self.aplicando.is_some();
        let motivo = self.motivo_de_nao_aplicar(cx);
        let pode = motivo.is_none();
        // Copiar e Abrir ficam juntos: o SQL sai completo ou nenhum dos dois sai (o motivo vai no painel)
        let pode_sql = self.motivo_do_sql().is_none();
        let mensagem = self.mensagem.clone();
        let recarregar = self.recarregar_oferecido && !aplicando;
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(p.line)
            .debug_selector(|| "editor-rodape".into())
            .children(mensagem.map(|(erro, t)| div().text_color(if erro { p.err } else { p.mut_ }).child(t)))
            // "sem mudanças" não é erro: cor neutra, e aparece uma vez só (o painel não repete)
            .children(motivo.filter(|_| !aplicando).map(|m| {
                let neutro = m == SEM_MUDANCAS || m == SEM_SQL_COM_MUDANCA;
                div().text_color(if neutro { p.mut_ } else { p.warn }).child(m)
            }))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .children(recarregar.then(|| {
                        button("recarregar", p)
                            .child("Recarregar")
                            .on_click(cx.listener(|this, _, window, cx| this.recarregar(window, cx)))
                    }))
                    .children(aplicando.then(|| {
                        button("cancelar-aplicacao", p)
                            .child("Cancelar execução")
                            .on_click(cx.listener(|this, _, _, cx| this.cancelar_aplicacao(cx)))
                    }))
                    .child(
                        button("abrir-sql", p)
                            .debug_selector(|| "abrir-sql".into())
                            .when(!pode_sql, |b| b.opacity(0.5).cursor_default())
                            .when(pode_sql, |b| b.on_click(cx.listener(|this, _, _, cx| this.abrir_sql(cx))))
                            .child("Abrir numa aba"),
                    )
                    .child(
                        button("copiar-sql", p)
                            .debug_selector(|| "copiar-sql".into())
                            .when(!pode_sql, |b| b.opacity(0.5).cursor_default())
                            .when(pode_sql, |b| b.on_click(cx.listener(|this, _, _, cx| this.copiar_sql(cx))))
                            .child("Copiar SQL"),
                    )
                    .child(
                        primary("aplicar-editor", p)
                            .child("Aplicar…")
                            .when(!pode || aplicando, |b| b.opacity(0.5).cursor_default())
                            .when(pode && !aplicando, |b| {
                                b.on_click(cx.listener(|this, _, window, cx| this.pedir_aplicacao(window, cx)))
                            }),
                    ),
            )
            .into_any_element()
    }
}

/// Rótulo acima de um campo de texto, com os erros dele logo abaixo (em vermelho).
fn campo_com_erros(rotulo: &str, input: &Entity<InputState>, p: &Palette, erros: &[String]) -> AnyElement {
    // com erro, o rótulo também fica vermelho: o campo está destacado, e a mensagem vem logo abaixo
    let cor_rotulo = if erros.is_empty() { p.mut_ } else { p.err };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w(px(160.))
        .flex_1()
        .child(div().text_size(px(12.5)).text_color(cor_rotulo).child(rotulo.to_string()))
        .child(Input::new(input))
        .children(erros.iter().map(|t| {
            div().debug_selector(|| "erro-campo".into()).text_size(px(12.5)).text_color(p.err).child(t.clone())
        }))
        .into_any_element()
}

/// Rótulo acima de um campo de texto.
fn campo_texto(rotulo: &str, input: &Entity<InputState>, p: &Palette) -> AnyElement {
    campo_com_erros(rotulo, input, p, &[])
}

/// Gancho dos testes de janela: põe uma tabela lida (ou nenhuma, ao criar) sem falar com servidor.
#[cfg(test)]
impl TabelaEditor {
    pub(crate) fn teste_injetar(&mut self, lida: Option<LeituraTabela>, window: &mut Window, cx: &mut Context<Self>) {
        // a leitura real pode ainda estar em voo: solta a tarefa para não sobrescrever o teste
        self._tarefa = Task::ready(());
        let versao = mygui_core::table_edit::Versao::mysql(8, 0, 0);
        let db = self.db.clone();
        self.edicao = Some(match lida {
            Some(l) => Edicao::de(&db, l, versao),
            None => Edicao::nova(&db, versao),
        });
        self.carga = Carga::Pronta;
        self.carregar_campos_tabela(window, cx);
        cx.notify();
    }

    pub(crate) fn teste_sql(&self) -> String {
        self.sql_para_copiar().unwrap_or_default()
    }

    /// Copiar e Abrir como os botões chamam (a recusa vai para a barra de baixo).
    pub(crate) fn teste_copiar(&mut self, cx: &mut Context<Self>) {
        self.copiar_sql(cx);
    }

    pub(crate) fn teste_abrir(&mut self, cx: &mut Context<Self>) {
        self.abrir_sql(cx);
    }

    /// Cabeçalho do editor (o texto que a pessoa lê no topo).
    pub(crate) fn teste_estado_texto(&self) -> String {
        self.estado_texto()
    }

    /// Caixa de SQL do painel: o SQL, ou o motivo de ele não sair.
    pub(crate) fn teste_texto_sql_painel(&self) -> String {
        self.resumo().map(|r| self.texto_sql_painel(&r)).unwrap_or_default()
    }

    /// Marca uma aplicação em andamento (sem executar nada), como a da execução real.
    pub(crate) fn teste_aplicando(&mut self) {
        self.aplicando = Some(Arc::new(Cancelamento::default()));
    }

    /// Liga ou desliga UNIQUE do índice `i`, como o campo do índice faz.
    pub(crate) fn teste_definir_unico(&mut self, i: usize, unico: bool, cx: &mut Context<Self>) {
        self.alterar(|e| e.definir_unico(i, unico));
        cx.notify();
    }

    pub(crate) fn teste_motivo(&self, cx: &App) -> Option<String> {
        self.motivo_de_nao_aplicar(cx)
    }

    pub(crate) fn teste_selecionar_coluna(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selecionar_coluna(id, window, cx);
    }

    pub(crate) fn teste_adicionar_coluna(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.alterar(|e| e.adicionar_coluna()) {
            self.selecionar_coluna(id, window, cx);
        }
    }

    /// Digita no campo "Nome" da tabela (passa pelo `InputState`, como a pessoa faz).
    pub(crate) fn teste_digitar_nome(&mut self, texto: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.campos.nome.update(cx, |s, cx| s.set_value(texto.to_string(), window, cx));
    }

    /// Digita no "Nome da coluna" do item selecionado.
    pub(crate) fn teste_digitar_coluna_nome(&mut self, texto: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.campos.col_nome.update(cx, |s, cx| s.set_value(texto.to_string(), window, cx));
    }

    /// Digita no "Tipo" da coluna selecionada.
    pub(crate) fn teste_digitar_coluna_tipo(&mut self, texto: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.campos.col_tipo.update(cx, |s, cx| s.set_value(texto.to_string(), window, cx));
    }

    /// Liga ou desliga "somente leitura" na conexão da tela.
    pub(crate) fn teste_somente_leitura(&self, ligado: bool, cx: &mut App) {
        self.connection.update(cx, |c, _| c.read_only = ligado);
    }

    /// Remove a coluna `id` como o botão "Remover" faz (sem a seleção, que é do teste).
    pub(crate) fn teste_remover_coluna(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.alterar(|e| e.remover_coluna(id));
        self.carregar_campos_item(window, cx);
        cx.notify();
    }

    /// Clica em "Aplicar…".
    pub(crate) fn teste_pedir_aplicacao(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pedir_aplicacao(window, cx);
    }

    /// Clica em "Executar" no SQL já mostrado, sem passar pelo diálogo de perda.
    pub(crate) fn teste_confirmar_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plano) = self.plano_atual() else { return };
        self.confirmar_sql(plano, window, cx);
    }

    /// Campo de texto pelo nome que os testes de janela usam: o valor do padrão e os da chave.
    fn teste_campo(&self, campo: &str) -> Option<&Entity<InputState>> {
        let c = &self.campos;
        match campo {
            "nome" => Some(&c.nome),
            "motor" => Some(&c.motor),
            "valor_padrao" => Some(&c.col_padrao),
            "fk_nome" => Some(&c.fk_nome),
            "fk_locais" => Some(&c.fk_locais),
            "fk_tabela" => Some(&c.fk_tabela),
            "fk_refs" => Some(&c.fk_refs),
            _ => None,
        }
    }

    /// Foco do campo `campo` (ver `teste_campo`): a janela de teste digita nele com `simulate_input`.
    pub(crate) fn teste_foco_campo(&self, campo: &str, cx: &App) -> Option<FocusHandle> {
        use gpui_kit::Focusable as _;
        self.teste_campo(campo).map(|i| i.read(cx).focus_handle(cx))
    }

    /// Texto que o campo mostra agora: o que a pessoa vê, que é o do rascunho ou o digitado pendente.
    pub(crate) fn teste_texto_campo(&self, campo: &str, cx: &App) -> Option<String> {
        self.teste_campo(campo).map(|i| i.read(cx).value().to_string())
    }

    /// Foco dos campos da tabela (Nome, Motor, Conjunto, Collation, Comentário), na ordem da tela.
    pub(crate) fn teste_foco_campos_tabela(&self, cx: &App) -> Vec<FocusHandle> {
        use gpui_kit::Focusable as _;
        [&self.campos.nome, &self.campos.motor, &self.campos.conjunto, &self.campos.collation, &self.campos.comentario]
            .into_iter()
            .map(|i| i.read(cx).focus_handle(cx))
            .collect()
    }

    /// Mensagem da barra de baixo (o que a última ação disse).
    pub(crate) fn teste_mensagem(&self) -> Option<String> {
        self.mensagem.as_ref().map(|(_, t)| t.to_string())
    }

    /// Erro mostrado dentro da confirmação de Produção, se houver.
    pub(crate) fn teste_erro_confirmacao(&self, cx: &App) -> Option<String> {
        self.confirmacao_erro.as_ref().and_then(|e| e.read(cx).as_ref().map(|s| s.to_string()))
    }

    /// Liga o ambiente de Produção na conexão da tela.
    pub(crate) fn teste_producao(&self, cx: &mut App) {
        self.connection.update(cx, |c, _| c.environment = mygui_db::state_file::Environment::Production);
    }

    /// O rascunho atual, como o que gerou o SQL da tela (os testes de conclusão não aplicam de verdade).
    pub(crate) fn teste_aplicado(&self) -> Rascunho {
        self.edicao.as_ref().map(|e| e.rascunho.clone()).unwrap_or_else(|| Rascunho::nova(""))
    }

    /// Clica em "Recarregar".
    pub(crate) fn teste_recarregar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recarregar(window, cx);
    }

    /// Chega à conclusão com a tabela mudada por fora (`atual` é o estado que a tabela tem agora).
    pub(crate) fn teste_concluir_mudou(
        &mut self,
        atual: Option<LeituraTabela>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let instrucoes = vec![self.teste_sql()];
        let aplicado = self.teste_aplicado();
        self.concluir(Desfecho::MudouPorFora { atual }, 0, &instrucoes, &aplicado, window, cx);
    }

    /// Chega à conclusão com a conexão caída na primeira instrução, e a releitura `relida`.
    pub(crate) fn teste_concluir_conexao_caida(
        &mut self,
        relida: Result<Option<LeituraTabela>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let instrucoes = vec![self.teste_sql()];
        let aplicado = self.teste_aplicado();
        let d = Desfecho::Parou {
            aplicadas: 0,
            mensagem: "conexão perdida".into(),
            cancelada: false,
            incerta: true,
            tabela: relida,
        };
        self.concluir(d, 0, &instrucoes, &aplicado, window, cx);
    }

    pub(crate) fn teste_bloqueio_incerto(&self) -> bool {
        self.bloqueio_incerto.is_some()
    }

    pub(crate) fn teste_zerar_linhas_desenhadas() {
        LINHAS_DESENHADAS.with(|c| c.set(0));
    }

    /// Maior número de linhas da lista de colunas desenhado desde o último zerar.
    pub(crate) fn teste_linhas_desenhadas() -> usize {
        LINHAS_DESENHADAS.with(|c| c.get())
    }

    pub(crate) fn teste_recarregar_oferecido(&self) -> bool {
        self.recarregar_oferecido
    }

    pub(crate) fn teste_perde_dados(&self) -> bool {
        self.resumo().is_some_and(|r| r.perde_dados())
    }
}
