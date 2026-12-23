//! Assistente de IA sobre o editor (#40): "Gerar SQL" (Ctrl+I), "Explicar com IA" e "Documentar
//! com IA" (✨ na linha da tabela da lateral). "Perguntar ao resultado" é o único que manda linhas: as
//! já carregadas na grade, só com permissão por conexão (`mygui-db::ai_grant`) e fora de Produção; a
//! trava é relida em segundo plano antes do envio.
//!
//! Cada pedido fixa o que o usuário viu: o texto do editor e o trecho que a resposta troca. O
//! contexto é só schema (nomes e tipos das tabelas citadas e das vizinhas por FK; nunca linhas,
//! host, usuário ou senha) e é lido fora da thread da interface. "Ver contexto" e "Enviar" usam
//! o mesmo `Prompt`, montado por `prepare`. A resposta é só sugestão: "Aplicar" troca o trecho
//! se o editor não mudou desde o envio, e nada é executado. Fechar o painel, pedir outra coisa ou
//! fechar a aba cancela o que está em curso (`Drop`).
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::input::{EditorState, Input, InputEvent, InputState};
use gpui_kit::component::text::TextView;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Div, Entity, Focusable as _, FontWeight, Global,
    ImageSource, InteractiveElement as _, IntoElement, ParentElement, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Task, TestSupportExt as _, Window, div, px,
};
use mygui_ai::{
    AiError, Cancel, Config, MAX_SCHEMA_BYTES, Prompt, ResultSample, TableSchema, ask_result, cited_tables,
    context_preview, document_table, explain_query, extract_sql, recusa_linhas, schema_text, selected_context, stream,
    stream_com_linhas, table_comments, text_to_sql,
};
use mygui_core::sql::{ColumnSpec, Document, column_specs, comment_alter};
use mygui_db::ai_grant::{self, Acesso, AskOrigin};
use mygui_db::objects::ObjectKind;
use mygui_db::{ConnInfo, DbError, Schema, Session, saved, state_file};

use super::Tab;
use super::ai::{enabled, muda_runtime};
use super::output::Output;
use super::{ExplainStatement, FecharPedido, FormatSql, RunScript, RunStatement};
use crate::connection::Status;
use crate::theme::Palette;
use crate::widgets::button;
use crate::window::{AiRuntime, read_ai_secret};

/// Quantas tabelas citadas entram no contexto, e quantas vizinhas por FK.
const MAX_TABLES: usize = 20;
const MAX_NEIGHBORS: usize = 10;

const DESLIGADO: &str = "Assistente de IA desligado: configure em ⚙ Configurações → ✨ Assistente de IA";

/// O que o pedido faz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Gerar,
    Explicar,
    Documentar,
    Perguntar,
}

/// Como o pedido começa: envia logo, mostra o contexto, ou só monta e espera "Enviar".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Start {
    Send,
    Preview,
    Prepare,
}

/// Estado do pedido em curso.
enum Stage {
    /// Lendo o contexto em segundo plano.
    Montando,
    /// Contexto pronto, nada enviado: "Ver contexto" e "Enviar".
    Pronto,
    /// Streaming em curso.
    Enviando,
    /// A resposta chegou inteira (no `text`).
    Concluido,
    /// "Perguntar": a conexão não tem permissão para mandar linhas. Nada foi enviado; "Permitir" segue.
    Permissao,
    Falhou(SharedString),
}

/// Mensagens da trava de "Perguntar ao resultado": as mesmas na montagem, no pedido de permissão e no envio.
const MSG_PRODUCAO: &str = "Conexão de Produção: as linhas do resultado não saem do app para a IA, nem com permissão.";
const MSG_SEM_PERMISSAO: &str = "Sem permissão para esta conexão: nada foi enviado. Pergunte de novo para conceder.";

/// As permissões que `ai_grant::decide` lê: de onde veio o resultado e onde estão o `state.json` e o
/// `~/.myclirc` (`None` sem pasta pessoal: a trava recusa). A trava de envio relê isso em segundo plano.
#[derive(Clone)]
pub(super) struct Gate {
    origin: AskOrigin,
    state: Option<PathBuf>,
    myclirc: Option<PathBuf>,
}

/// O que um pedido novo pede: o tipo, o texto digitado, a tabela (Documentar), como começa e a
/// pergunta (só em "Perguntar").
struct Inicio {
    kind: Kind,
    request: String,
    table: String,
    start: Start,
    pergunta: Option<Pergunta>,
}

/// A pergunta, as linhas da grade e a trava (com as conexões sem alias permitidas nesta sessão).
pub(super) struct Pergunta {
    question: String,
    sample: ResultSample,
    gate: Gate,
    session: HashSet<String>,
}

/// As conexões sem alias permitidas para linhas, nesta sessão (até fechar o app). Os donos `usuário@host:porta`.
#[derive(Default)]
pub(crate) struct AskSession(pub(crate) HashSet<String>);

impl Global for AskSession {}

/// A montagem de um pedido: o `Prompt` (o que a prévia mostra e o envio usa), os dados de Documentar, a
/// trava (só em "Perguntar") e a contagem de linhas que a tela mostra.
pub(super) struct Montagem {
    prompt: Prompt,
    doc: Option<DocInfo>,
    acesso: Option<Acesso>,
    /// A contagem de linhas antes do envio ("Serão enviadas…") e depois que ele começou ("Linhas enviadas…").
    nota_antes: SharedString,
    nota_depois: SharedString,
}

impl Montagem {
    fn simples(prompt: Prompt, doc: Option<DocInfo>) -> Self {
        Self { prompt, doc, acesso: None, nota_antes: SharedString::default(), nota_depois: SharedString::default() }
    }
}

/// A trava de "Perguntar": lê o `state.json` e o `~/.myclirc` agora. Produção recusa sempre; a
/// permissão ausente devolve `Pedir`; a leitura que falha recusa com a mensagem.
fn acesso_liberado(gate: &Gate, session: &HashSet<String>) -> Result<Acesso, String> {
    let Some(state) = gate.state.as_deref() else {
        return Err("Não há pasta pessoal (HOME): não sei onde fica o state.json, então nada foi enviado.".into());
    };
    match ai_grant::decide(state, gate.myclirc.as_deref(), &gate.origin, session)? {
        Acesso::Producao => Err(MSG_PRODUCAO.into()),
        outro => Ok(outro),
    }
}

/// Colunas da tabela documentada e a definição do servidor (`SHOW CREATE`), para o ALTER.
struct DocInfo {
    db: Option<String>,
    table: TableSchema,
    specs: Vec<ColumnSpec>,
    /// A conexão de onde a definição foi lida: o ALTER só abre se a aba ainda for ela.
    info: ConnInfo,
}

/// O campo de pedido de "Gerar SQL". A assinatura do Enter fica com ele.
pub(super) struct AssistInput {
    pub entity: Entity<InputState>,
    _sub: Subscription,
}

pub(super) struct Assist {
    kind: Kind,
    /// Texto do editor e o trecho que a resposta troca, fixados quando o pedido começou.
    snapshot: String,
    target: Range<usize>,
    /// A tabela (Documentar).
    table: String,
    cfg: Option<Config>,
    destination: SharedString,
    stage: Stage,
    prompt: Option<Prompt>,
    doc: Option<DocInfo>,
    /// A trava de "Perguntar" (só nesse pedido), relida antes do envio.
    gate: Option<Gate>,
    /// A contagem de linhas que a tela mostra, antes e depois do envio (`nota` escolhe pelo estágio).
    nota_antes: SharedString,
    nota_depois: SharedString,
    preview: bool,
    text: Arc<Mutex<String>>,
    cancel: Arc<Cancel>,
    _task: Task<()>,
    _tick: Task<()>,
}

impl Drop for Assist {
    /// Fechar o painel, pedir outra coisa ou fechar a aba encerra a chamada (ou o processo do CLI).
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// O trecho que a resposta troca: a seleção (se não for só espaço), senão a instrução sob o
/// cursor, senão o cursor (inserção). Função pura.
pub(super) fn target_range(
    text: &str,
    selection: Range<usize>,
    statement: Option<Range<usize>>,
    cursor: usize,
) -> Range<usize> {
    let has_text = |r: &Range<usize>| text.get(r.clone()).is_some_and(|s| !s.trim().is_empty());
    if !selection.is_empty() && has_text(&selection) {
        return selection;
    }
    match statement {
        Some(st) if has_text(&st) => st,
        _ => cursor..cursor,
    }
}

/// O SQL que entra no lugar do trecho: sem `;` repetido quando o texto depois já tem um.
pub(super) fn fit_replacement(sql: &str, after: &str) -> String {
    let sql = sql.trim();
    if sql.ends_with(';') && after.trim_start().starts_with(';') {
        sql.trim_end_matches(';').trim_end().to_string()
    } else {
        sql.to_string()
    }
}

/// As vizinhas por FK das tabelas citadas, nos dois sentidos. `ligacoes` são pares (tabela que
/// aponta, tabela apontada), de FKs declaradas: `compras.cliente_id` entra quando se cita `clientes`.
/// Sem repetir e sem as próprias citadas. Função pura.
pub(super) fn vizinhas(citadas: &[String], ligacoes: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (de, para) in ligacoes {
        for (citada, vizinha) in [(de, para), (para, de)] {
            if citadas.contains(citada) && !citadas.contains(vizinha) && !out.contains(vizinha) {
                out.push(vizinha.clone());
            }
        }
    }
    out
}

/// "Aplicar" só troca o trecho se o editor ainda tem o texto que foi enviado: senão a posição
/// guardada não vale mais, e a troca seria às cegas.
pub(super) fn pode_aplicar(enviado: &str, atual: &str) -> bool {
    enviado == atual
}

/// "Remover" nas Configurações: tira a permissão de `owner` desta sessão (sempre) e, se a origem é uma
/// conexão salva (`alias`), também a gravada no `state.json`. A próxima pergunta dessa conexão pede de novo.
pub(crate) fn tirar_permissao(
    session: &mut HashSet<String>,
    state: Option<&Path>,
    alias: Option<&str>,
    owner: &str,
) -> Result<(), String> {
    session.remove(owner);
    let Some(alias) = alias else { return Ok(()) };
    let Some(state) = state else {
        return Err("Sem pasta pessoal: não sei onde fica a permissão.".into());
    };
    ai_grant::revoke(state, alias, owner).map_err(|e| format!("Não deu para tirar a permissão: {e}"))
}

/// Troca `trecho` por `sql` como uma operação só (um Ctrl+Z desfaz) e deixa o SQL novo selecionado.
pub(super) fn substituir_trecho(
    editor: &Entity<EditorState>,
    trecho: Range<usize>,
    sql: String,
    window: &mut Window,
    cx: &mut App,
) {
    let (start, len) = (trecho.start, sql.len());
    editor.update(cx, |state, cx| {
        state.set_selected_range(trecho, cx);
        state.replace(sql, window, cx);
        state.set_selected_range(start..start + len, cx);
        state.focus(window, cx);
    });
}

/// O que um pedido lê antes de enviar. Roda em segundo plano.
struct Ask {
    kind: Kind,
    /// O trecho do editor (com os marcadores `:nome`, nunca os valores digitados).
    sql: String,
    request: String,
    table: String,
    server: String,
    info: Arc<ConnInfo>,
    schema: Arc<Schema>,
    /// Só em "Perguntar": a pergunta e as linhas da grade (já na memória; nenhuma consulta nova).
    pergunta: Option<Pergunta>,
}

/// Para a montagem se o painel foi fechado (o `Drop` cancela): nenhuma consulta a mais.
fn parar_se_cancelado(cancel: &Cancel) -> Result<(), String> {
    if cancel.is_cancelled() { Err("Montagem cancelada".into()) } else { Ok(()) }
}

/// O sentido de uma FK em relação à tabela lida: a que ela aponta, ou a que aponta para ela.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sentido {
    Saem,
    Entram,
}

/// Os pares (tabela que aponta, tabela apontada) das FKs das tabelas citadas, nos dois sentidos.
/// `ler` devolve, para uma tabela e um sentido, os nomes do outro lado. Por tabela: primeiro as que
/// ela aponta, depois as que apontam para ela. Confere `cancel` antes de cada leitura.
fn ligacoes_das_citadas<F>(names: &[String], cancel: &Cancel, mut ler: F) -> Result<Vec<(String, String)>, String>
where
    F: FnMut(&str, Sentido) -> Vec<String>,
{
    let mut ligacoes = Vec::new();
    for name in names {
        parar_se_cancelado(cancel)?;
        for para in ler(name, Sentido::Saem) {
            ligacoes.push((name.clone(), para));
        }
        parar_se_cancelado(cancel)?;
        for de in ler(name, Sentido::Entram) {
            ligacoes.push((de, name.clone()));
        }
    }
    Ok(ligacoes)
}

/// Monta o `Prompt` e, em Documentar, lê a tabela e a definição dela. Lê só o catálogo, o
/// `information_schema` e o `SHOW CREATE`; nunca linhas. Em Gerar e Explicar, sem conexão segue
/// só com o que o catálogo já sabe. Em "Perguntar" não conecta: usa só as linhas já na grade.
/// Fechar o painel (`cancel`) para a montagem antes de cada consulta.
fn prepare(ask: &Ask, cancel: &Cancel) -> Result<Montagem, String> {
    prepare_com(ask, cancel, Session::connect)
}

/// `prepare` com a conexão injetada: o teste prova que, já cancelado, nada chega a conectar.
fn prepare_com(
    ask: &Ask,
    cancel: &Cancel,
    conectar: impl Fn(&ConnInfo) -> Result<Session, DbError>,
) -> Result<Montagem, String> {
    parar_se_cancelado(cancel)?;
    if ask.kind == Kind::Perguntar {
        let pergunta = ask.pergunta.as_ref().ok_or("Pedido de pergunta sem resultado")?;
        return prepare_pergunta(pergunta, cancel);
    }
    let db = ask.schema.db.clone();
    if ask.kind == Kind::Documentar {
        let mut session = conectar(&ask.info).map_err(|e| format!("Não deu para ler a tabela: {e}"))?;
        let table_name = ask.table.clone();
        parar_se_cancelado(cancel)?;
        let rows = session.columns(&db, std::slice::from_ref(&table_name)).map_err(|e| e.to_string())?;
        let columns =
            rows.into_iter().filter(|(name, _)| name == &table_name).map(|(_, c)| (c.name, c.ty)).collect::<Vec<_>>();
        let table = TableSchema { name: table_name.clone(), columns };
        parar_se_cancelado(cancel)?;
        let ddl = session.object_definition(&db, ObjectKind::Table, &table_name).map_err(|e| e.to_string())?;
        let prompt = document_table(&table_name, &schema_text(std::slice::from_ref(&table), MAX_SCHEMA_BYTES));
        let specs = column_specs(&ddl).unwrap_or_default();
        let db = (!db.is_empty()).then_some(db);
        return Ok(Montagem::simples(prompt, Some(DocInfo { db, table, specs, info: (*ask.info).clone() })));
    }

    let mut session = conectar(&ask.info).ok();
    // tabelas citadas no pedido ou no trecho, na ordem em que aparecem (até o teto)
    let mut names =
        cited_tables(&format!("{} {}", ask.request, ask.sql), ask.schema.tables.iter().map(|t| t.name.as_str()));
    names.truncate(MAX_TABLES);
    let known = |name: &str| -> Option<TableSchema> {
        let table = ask.schema.table(name)?;
        let columns = table.columns.iter().map(|c| (c.name.clone(), c.ty.clone())).collect();
        Some(TableSchema { name: name.to_string(), columns })
    };
    // colunas que o catálogo ainda não leu
    let missing = ask.schema.missing_columns(names.iter().map(String::as_str));
    parar_se_cancelado(cancel)?;
    let fetched = match session.as_mut() {
        Some(s) if !missing.is_empty() => s.columns(&db, &missing).unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut tables = Vec::new();
    for name in &names {
        if let Some(mut table) = known(name.as_str()) {
            if table.columns.is_empty() {
                table.columns =
                    fetched.iter().filter(|(n, _)| n == name).map(|(_, c)| (c.name.clone(), c.ty.clone())).collect();
            }
            tables.push(table);
        }
    }
    // vizinhas por FK declarada, nos dois sentidos: as que as citadas apontam e as que apontam para elas
    let ligacoes = match session.as_mut() {
        Some(s) => ligacoes_das_citadas(&names, cancel, |name, sentido| match sentido {
            Sentido::Saem => s
                .foreign_keys(&db, name)
                .unwrap_or_default()
                .into_iter()
                .filter(|fk| fk.ref_db == db)
                .map(|fk| fk.ref_table)
                .collect(),
            Sentido::Entram => s
                .incoming_foreign_keys(&db, name)
                .unwrap_or_default()
                .into_iter()
                .filter(|i| i.db == db)
                .map(|i| i.table)
                .collect(),
        })?,
        None => Vec::new(),
    };
    let mut targets = vizinhas(&names, &ligacoes);
    targets.truncate(MAX_NEIGHBORS);
    let mut neighbors = Vec::new();
    if !targets.is_empty()
        && let Some(s) = session.as_mut()
    {
        parar_se_cancelado(cancel)?;
        let rows = s.columns(&db, &targets).unwrap_or_default();
        for name in &targets {
            let columns = rows.iter().filter(|(n, _)| n == name).map(|(_, c)| (c.name.clone(), c.ty.clone())).collect();
            neighbors.push(TableSchema { name: name.clone(), columns });
        }
    }
    let context = selected_context(&ask.request, &ask.sql, &tables, &neighbors);
    let prompt = match ask.kind {
        Kind::Gerar => text_to_sql(&ask.request, &ask.sql, &context, &db, &ask.server),
        _ => explain_query(&ask.sql, &context),
    };
    Ok(Montagem::simples(prompt, None))
}

/// "Perguntar ao resultado": a trava (Produção e permissão) e o pedido sobre as linhas da grade. Não
/// conecta ao banco; a trava lê os arquivos de configuração, em segundo plano.
fn prepare_pergunta(pergunta: &Pergunta, cancel: &Cancel) -> Result<Montagem, String> {
    parar_se_cancelado(cancel)?;
    let acesso = acesso_liberado(&pergunta.gate, &pergunta.session)?;
    let pedido = ask_result(&pergunta.question, &pergunta.sample).map_err(|e| e.to_string())?;
    let (nota_antes, nota_depois) = (pedido.nota_antes(), pedido.nota_depois());
    Ok(Montagem {
        prompt: pedido.prompt,
        doc: None,
        acesso: Some(acesso),
        nota_antes: nota_antes.into(),
        nota_depois: nota_depois.into(),
    })
}

impl Tab {
    /// Ctrl+I e "Gerar SQL com IA…": abre o campo de pedido junto do editor. Enter envia.
    pub(crate) fn open_gerar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !enabled(cx) {
            self.toast(DESLIGADO, window, cx);
            return;
        }
        let entity = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Descreva a consulta, ex.: clientes que compraram em novembro e não voltaram")
        });
        let sub = cx.subscribe_in(&entity, window, |this: &mut Self, _, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                this.pedido_gerar(Start::Send, window, cx);
            }
        });
        window.focus(&entity.read(cx).focus_handle(cx), cx);
        self.assist_input = Some(AssistInput { entity, _sub: sub });
        self.assist = None;
        cx.notify();
    }

    /// Enter ("Enviar") ou "Ver contexto" no campo de pedido.
    fn pedido_gerar(&mut self, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.assist_input.as_ref().map(|i| i.entity.clone()) else { return };
        let request = input.read(cx).value().trim().to_string();
        if request.is_empty() {
            self.toast("Descreva a consulta antes de enviar", window, cx);
            return;
        }
        self.iniciar(Inicio { kind: Kind::Gerar, request, table: String::new(), start, pergunta: None }, window, cx);
    }

    /// "Explicar com IA" (paleta e botão ao lado de "Mapa da consulta"): usa a seleção ou a
    /// instrução sob o cursor. Abre o painel já com o contexto pronto; "Enviar" manda.
    pub(crate) fn explicar_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !enabled(cx) {
            self.toast(DESLIGADO, window, cx);
            return;
        }
        let inicio = Inicio {
            kind: Kind::Explicar,
            request: String::new(),
            table: String::new(),
            start: Start::Prepare,
            pergunta: None,
        };
        self.iniciar(inicio, window, cx);
    }

    /// ✨ na linha da tabela (lateral): monta o contexto da tabela. Não executa nada.
    pub(crate) fn documentar_ai(&mut self, table: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !enabled(cx) {
            self.toast(DESLIGADO, window, cx);
            return;
        }
        let inicio = Inicio {
            kind: Kind::Documentar,
            request: String::new(),
            table: table.to_string(),
            start: Start::Prepare,
            pergunta: None,
        };
        self.iniciar(inicio, window, cx);
    }

    /// "Perguntar ao resultado" (paleta e o botão "✨ Perguntar…" da barra do resultado): abre o campo da
    /// pergunta, com sugestões. Só com a IA ligada e um resultado em grade; Enter envia, Esc fecha.
    pub(crate) fn open_perguntar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !enabled(cx) {
            self.toast(DESLIGADO, window, cx);
            return;
        }
        let Output::Grid(g) = &self.output else {
            self.toast("Perguntar ao resultado precisa de um resultado em grade", window, cx);
            return;
        };
        if let Some(motivo) = g.table.read(cx).delegate().pergunta_recusada() {
            self.toast(motivo, window, cx);
            return;
        }
        let gate = Gate {
            origin: AskOrigin::new(g.origin_alias.clone(), &g.origin),
            state: state_file::path(),
            myclirc: saved::myclirc_path(),
        };
        self.checa_abertura_pergunta(gate, window, cx);
    }

    /// Produção e permissão são checadas já na abertura, em segundo plano; o envio checa de novo.
    fn checa_abertura_pergunta(&mut self, gate: Gate, window: &mut Window, cx: &mut Context<Self>) {
        let session = cx.try_global::<AskSession>().map(|s| s.0.clone()).unwrap_or_default();
        let work = cx.background_spawn(async move { acesso_liberado(&gate, &session) });
        self.pergunta_abrir = cx.spawn_in(window, async move |this, cx| {
            let r = work.await;
            _ = this.update_in(cx, |t, window, cx| t.abre_pergunta(r, window, cx));
        });
    }

    /// A checagem de abertura voltou: com Produção (ou estado ilegível) o campo não abre e o motivo vai
    /// ao aviso; caso contrário, o campo abre com o foco.
    fn abre_pergunta(&mut self, r: Result<Acesso, String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(msg) = r {
            self.toast(msg, window, cx);
            return;
        }
        let entity = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Pergunte sobre o resultado, ex.: há valores fora do padrão?")
        });
        let sub = cx.subscribe_in(&entity, window, |this: &mut Self, _, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                this.pedido_pergunta(Start::Send, window, cx);
            }
        });
        window.focus(&entity.read(cx).focus_handle(cx), cx);
        self.pergunta_input = Some(AssistInput { entity, _sub: sub });
        self.assist_input = None;
        cx.notify();
    }

    /// Se o botão "✨ Perguntar…" e o comando da paleta aparecem: a IA ligada e um resultado em grade.
    pub(crate) fn can_perguntar(&self, cx: &App) -> bool {
        enabled(cx) && matches!(self.output, Output::Grid(_))
    }

    /// Enter (ou "Ver contexto") no campo da pergunta: monta a amostra da grade e a trava, e segue como
    /// os outros pedidos. Sem linhas na tela, ou com resultado sob demanda, recusa com a mensagem.
    fn pedido_pergunta(&mut self, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.pergunta_input.as_ref().map(|i| i.entity.clone()) else { return };
        let question = input.read(cx).value().trim().to_string();
        if question.is_empty() {
            self.toast("Escreva a pergunta antes de enviar", window, cx);
            return;
        }
        let Output::Grid(g) = &self.output else {
            self.toast("O resultado saiu da grade: rode a consulta de novo", window, cx);
            return;
        };
        let amostra = g.table.read(cx).delegate().ask_sample();
        let gate = Gate {
            origin: AskOrigin::new(g.origin_alias.clone(), &g.origin),
            state: state_file::path(),
            myclirc: saved::myclirc_path(),
        };
        let sample = match amostra {
            Ok(sample) => sample,
            Err(msg) => {
                self.toast(msg, window, cx);
                return;
            }
        };
        let session = cx.try_global::<AskSession>().map(|s| s.0.clone()).unwrap_or_default();
        let pergunta = Pergunta { question, sample, gate, session };
        let inicio = Inicio {
            kind: Kind::Perguntar,
            request: String::new(),
            table: String::new(),
            start,
            pergunta: Some(pergunta),
        };
        self.iniciar(inicio, window, cx);
    }

    /// "Permitir nesta conexão": grava a permissão de uma conexão salva ou a guarda nesta sessão, se a
    /// conexão não tem alias. A gravação é na thread da interface, como as outras do `state.json` (sessão,
    /// preferências, marcas): em segundo plano, duas gravações regravavam o mesmo `state.json.tmp` e uma
    /// apagava a outra. Não envia: a prévia e o "Enviar" ficam para o usuário.
    pub(crate) fn permitir_pergunta(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.assist.as_mut() else { return };
        let Some(gate) = a.gate.clone() else { return };
        let token = a.cancel.clone();
        match gate.origin.alias.clone() {
            None => {
                cx.default_global::<AskSession>().0.insert(gate.origin.owner.clone());
                self.permissao_concedida(&token, Ok(()), cx);
            }
            Some(alias) => {
                let Some(state) = gate.state.clone() else {
                    self.permissao_concedida(
                        &token,
                        Err("Sem pasta pessoal: não sei onde gravar a permissão.".into()),
                        cx,
                    );
                    return;
                };
                let owner = gate.origin.owner.clone();
                let r = ai_grant::grant(&state, &alias, &owner).map_err(|e| e.to_string());
                self.permissao_concedida(&token, r, cx);
            }
        }
        cx.notify();
    }

    /// A permissão foi gravada (ou falhou): o pedido vai à prévia, com "Enviar".
    fn permissao_concedida(&mut self, cancel: &Arc<Cancel>, r: Result<(), String>, cx: &mut Context<Self>) {
        if !self.e_atual(cancel) {
            return;
        }
        if let Some(a) = self.assist.as_mut() {
            match r {
                Ok(()) => {
                    a.stage = Stage::Pronto;
                    a.preview = true;
                }
                Err(e) => a.stage = Stage::Falhou(e.into()),
            }
        }
        cx.notify();
    }

    /// Fixa o alvo e o texto do editor, abre o painel e monta o contexto em segundo plano. A
    /// chave do cofre (se o provedor usa uma) é lida antes, sem travar a interface.
    fn iniciar(&mut self, inicio: Inicio, window: &mut Window, cx: &mut Context<Self>) {
        let Inicio { kind, request, table, start, pergunta } = inicio;
        let runtime = cx.try_global::<AiRuntime>().cloned().unwrap_or_default();
        let (snapshot, target, sql) = {
            let state = self.editor.read(cx);
            let text = state.value().to_string();
            let statement =
                Document::new(&text).statement_at(state.cursor()).ok().flatten().map(|s| s.from..s.body_end);
            let target = target_range(&text, state.selected_range(), statement, state.cursor());
            let sql = text.get(target.clone()).unwrap_or("").trim().to_string();
            (text, target, sql)
        };
        if kind == Kind::Explicar && sql.is_empty() {
            self.toast("Coloque o cursor numa instrução ou selecione o SQL", window, cx);
            return;
        }
        // um pedido novo encerra a correção de erro em curso (o `Drop` cancela a chamada), e só
        // "Gerar" mantém o campo de pedido; Explicar e Documentar fecham a barra
        self.ai = None;
        if kind != Kind::Gerar {
            self.assist_input = None;
        }
        self.pergunta_input = None;
        let conn = self.connection.read(cx);
        let server = match &conn.status {
            Status::Connected { version, .. } => version.to_string(),
            _ => String::new(),
        };
        let (info, schema) = (conn.info.clone(), conn.schema.clone());
        let cancel = Arc::new(Cancel::new());
        let text: Arc<Mutex<String>> = Arc::default();
        self.assist = Some(Assist {
            kind,
            snapshot,
            target,
            table: table.clone(),
            cfg: None,
            destination: SharedString::default(),
            stage: Stage::Montando,
            prompt: None,
            doc: None,
            gate: pergunta.as_ref().map(|p| p.gate.clone()),
            nota_antes: SharedString::default(),
            nota_depois: SharedString::default(),
            preview: false,
            text,
            cancel: cancel.clone(),
            _task: Task::ready(()),
            _tick: Task::ready(()),
        });
        let vault = runtime.vault_lookup_needed();
        let read = vault.map(|p| (p, read_ai_secret(p, cx)));
        let task_cancel = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut runtime = runtime;
            if let Some((provider, read)) = read {
                match read.await {
                    Ok(key) => {
                        runtime.record_vault_key(provider, key.clone());
                        _ = this.update(cx, |_, cx| {
                            muda_runtime(cx, |rt| rt.record_vault_key(provider, key));
                        });
                    }
                    Err(e) => {
                        // igual à correção de erro: sem a chave do cofre, vale a do ambiente, se houver
                        runtime.vault_checked.insert(provider);
                        _ = this.update(cx, |_, cx| {
                            muda_runtime(cx, |rt| {
                                rt.vault_checked.insert(provider);
                            });
                        });
                        if !matches!(runtime.resolve_config(), Ok(Some(_))) {
                            let msg = format!("Não deu para ler a chave da IA no cofre do sistema ({e}).");
                            _ = this.update(cx, |t, cx| t.assist_falhou(&task_cancel, msg, cx));
                            return;
                        }
                    }
                }
            }
            let cfg = match runtime.resolve_config() {
                Ok(Some(cfg)) => cfg,
                Ok(None) => {
                    _ = this.update(cx, |t, cx| t.assist_falhou(&task_cancel, DESLIGADO.into(), cx));
                    return;
                }
                Err(e) => {
                    _ = this.update(cx, |t, cx| t.assist_falhou(&task_cancel, e.to_string(), cx));
                    return;
                }
            };
            let ask = Ask { kind, sql, request, table, server, info, schema, pergunta };
            let montagem = task_cancel.clone();
            let work = cx.background_executor().spawn(async move { prepare(&ask, &montagem) });
            let result = work.await;
            _ = this.update(cx, |t, cx| t.assist_pronto(&task_cancel, cfg, start, result, cx));
        });
        if let Some(a) = self.assist.as_mut() {
            a._task = task;
        }
        cx.notify();
    }

    /// O painel do pedido `cancel` é o atual? Respostas de um pedido já trocado são descartadas.
    fn e_atual(&self, cancel: &Arc<Cancel>) -> bool {
        self.assist.as_ref().is_some_and(|a| Arc::ptr_eq(&a.cancel, cancel))
    }

    fn assist_falhou(&mut self, cancel: &Arc<Cancel>, msg: String, cx: &mut Context<Self>) {
        if !self.e_atual(cancel) {
            return;
        }
        if let Some(a) = self.assist.as_mut() {
            a.stage = Stage::Falhou(msg.into());
        }
        cx.notify();
    }

    fn assist_pronto(
        &mut self,
        cancel: &Arc<Cancel>,
        cfg: Config,
        start: Start,
        result: Result<Montagem, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.e_atual(cancel) {
            return;
        }
        // "Perguntar" só vai a provedores com o modo sem ferramentas: os outros recusam antes de qualquer envio
        if let Some(motivo) =
            recusa_linhas(cfg.provider).filter(|_| self.assist.as_ref().is_some_and(|a| a.kind == Kind::Perguntar))
        {
            self.assist_falhou(cancel, motivo, cx);
            return;
        }
        let envio = match result {
            Ok(m) => {
                let Some(a) = self.assist.as_mut() else { return };
                a.destination = format!("{} · {} · {}", cfg.provider.label(), cfg.model_label(), cfg.host()).into();
                a.cfg = Some(cfg);
                a.prompt = Some(m.prompt);
                a.doc = m.doc;
                a.nota_antes = m.nota_antes;
                a.nota_depois = m.nota_depois;
                a.preview = start == Start::Preview;
                // sem permissão, a tela pede a concessão: nada sai até "Permitir"
                let pede = m.acesso == Some(Acesso::Pedir);
                a.stage = if pede { Stage::Permissao } else { Stage::Pronto };
                start == Start::Send && !pede
            }
            Err(e) => {
                self.assist_falhou(cancel, e, cx);
                return;
            }
        };
        cx.notify();
        if envio {
            self.enviar_assist(cx);
        }
    }

    /// "Enviar": manda o `Prompt` que o "Ver contexto" mostrou (ou o que acabou de ser montado).
    pub(crate) fn enviar_assist(&mut self, cx: &mut Context<Self>) {
        let Some(a) = self.assist.as_mut() else { return };
        let (Some(cfg), Some(prompt)) = (a.cfg.clone(), a.prompt.take()) else { return };
        a.stage = Stage::Enviando;
        a.preview = false;
        if let Ok(mut s) = a.text.lock() {
            s.clear();
        }
        let (cancel, text) = (a.cancel.clone(), a.text.clone());
        let token = cancel.clone();
        let linhas = if a.kind == Kind::Perguntar { a.gate.clone() } else { None };
        let session = cx.try_global::<AskSession>().map(|s| s.0.clone()).unwrap_or_default();
        let perguntando = a.kind == Kind::Perguntar;
        let work = cx.background_spawn(async move {
            let on_text = |t: &str| {
                if let Ok(mut s) = text.lock() {
                    s.push_str(t);
                }
            };
            if !perguntando {
                return stream(&cfg, &prompt, &cancel, on_text);
            }
            // a trava relê o state.json e o ~/.myclirc agora: Produção marcada ou permissão removida valem
            // até o último instante, antes de qualquer byte sair
            let Some(gate) = linhas else {
                return Err(AiError::Recusado("Pedido sem a trava de envio: nada foi enviado.".into()));
            };
            match acesso_liberado(&gate, &session) {
                Ok(Acesso::Permitida) => stream_com_linhas(&cfg, &prompt, &cancel, on_text),
                Ok(_) => Err(AiError::Recusado(MSG_SEM_PERMISSAO.into())),
                Err(e) => Err(AiError::Recusado(e)),
            }
        });
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |t, cx| t.assist_concluido(&token, result, cx));
        });
        // redesenha o texto que chega a cada 0,1 s, enquanto o envio estiver em curso
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let running = this.update(cx, |t, cx| {
                    cx.notify();
                    t.assist.as_ref().is_some_and(|a| matches!(a.stage, Stage::Enviando))
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        });
        if let Some(a) = self.assist.as_mut() {
            a._task = task;
            a._tick = tick;
        }
        cx.notify();
    }

    fn assist_concluido(&mut self, cancel: &Arc<Cancel>, result: Result<String, AiError>, cx: &mut Context<Self>) {
        if !self.e_atual(cancel) {
            return;
        }
        match result {
            Ok(full) => {
                if let Some(a) = self.assist.as_mut() {
                    if let Ok(mut s) = a.text.lock() {
                        *s = full;
                    }
                    a.stage = Stage::Concluido;
                }
            }
            Err(AiError::Cancelled) => {}
            Err(e) => self.assist_falhou(cancel, e.to_string(), cx),
        }
        cx.notify();
    }

    /// "Ver contexto" (botão do painel): liga ou desliga a prévia do `Prompt` pronto.
    pub(crate) fn alternar_contexto(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = self.assist.as_mut().filter(|a| a.prompt.is_some()) {
            a.preview = !a.preview;
            cx.notify();
        }
    }

    /// Fecha o painel e o campo de pedido (Esc, "Fechar", ou nova ação). Cancela o que está em curso,
    /// inclusive a checagem de abertura da pergunta que ainda não voltou (ela não abre o campo depois).
    pub(crate) fn fechar_assist(&mut self, cx: &mut Context<Self>) {
        self.assist = None;
        self.assist_input = None;
        self.pergunta_input = None;
        self.pergunta_abrir = Task::ready(());
        cx.notify();
    }

    /// O texto do campo de pedido aberto, se houver (para provar onde o foco ficou nos testes).
    #[cfg(test)]
    pub(crate) fn texto_do_campo(&self, cx: &App) -> Option<String> {
        self.assist_input.as_ref().map(|i| i.entity.read(cx).value().to_string())
    }

    /// Fechar pelo próprio painel (Esc, Fechar, Cancelar, Descartar): além de fechar, devolve o foco
    /// ao editor, senão os atalhos da aba param até o usuário clicar.
    fn fechar_e_focar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fechar_assist(cx);
        let editor = self.editor.clone();
        editor.update(cx, |state, cx| state.focus(window, cx));
    }

    /// "Aplicar no editor": troca o trecho pela sugestão (uma operação só: Ctrl+Z desfaz). Se o
    /// texto mudou desde o envio, não troca às cegas.
    fn aplicar_assist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.assist.as_ref() else { return };
        let Some(sql) = extract_sql(&a.full_text()) else { return };
        let atual = self.editor.read(cx).value().to_string();
        if !pode_aplicar(&a.snapshot, &atual) {
            self.toast("O texto do editor mudou desde o envio: copie o SQL em vez de aplicar", window, cx);
            return;
        }
        let range = a.target.clone();
        let sql = fit_replacement(&sql, a.snapshot.get(range.end..).unwrap_or(""));
        let editor = self.editor.clone();
        substituir_trecho(&editor, range, sql, window, cx);
        self.fechar_assist(cx);
        self.toast("SQL aplicado no editor (Ctrl+Z desfaz); revise antes de executar", window, cx);
    }

    /// O painel do pedido, abaixo do editor (com "Ver contexto", "Enviar", a resposta e os botões).
    pub(super) fn assist_panel(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let a = self.assist.as_ref()?;
        let small = |id: &'static str| button(id, p).py(px(3.)).px(px(10.)).test_support();
        let title = match a.kind {
            Kind::Gerar => "✨ Gerar SQL".to_string(),
            Kind::Explicar => "✨ Explicar consulta".to_string(),
            Kind::Documentar => format!("✨ Documentar tabela {}", a.table),
            Kind::Perguntar => "✨ Perguntar ao resultado".to_string(),
        };
        // a linha de ações fica fora da área que rola: "Enviar" e "Ocultar contexto" ficam sempre à vista
        let mut actions = div().flex().flex_wrap().gap_2().flex_none();
        // sem botão nenhum na linha de ações (resultado de "Gerar" com SQL), ela não entra no painel
        let sem_acoes = matches!(a.stage, Stage::Concluido) && descarta_com_sql(a);
        let mut body: Div = div().flex().flex_col().gap_2();
        let nota = a.nota();
        if !nota.is_empty() {
            body = body.child(div().text_color(p.mut_).text_size(px(12.)).child(nota));
        }
        match &a.stage {
            Stage::Montando => {
                let quadro = if a.kind == Kind::Perguntar {
                    "Montando as linhas da grade (nenhuma consulta nova)…"
                } else {
                    "Montando o contexto (só o schema)…"
                };
                body = body.child(div().text_color(p.mut_).child(quadro));
                actions = actions.child(
                    small("ai-cancel")
                        .on_click(cx.listener(|t, _, window, cx| t.fechar_e_focar(window, cx)))
                        .child("Cancelar"),
                );
            }
            Stage::Pronto => {
                actions = actions
                    .child(
                        small("ai-preview")
                            .on_click(cx.listener(|t, _, _, cx| t.alternar_contexto(cx)))
                            .child(if a.preview { "Ocultar contexto" } else { "Ver contexto" }),
                    )
                    .child(
                        button("ai-send", p)
                            .py(px(3.))
                            .px(px(10.))
                            .test_support()
                            .on_click(cx.listener(|t, _, _, cx| t.enviar_assist(cx)))
                            .child("Enviar"),
                    );
                body = body.child(div().text_color(p.mut_).text_size(px(12.)).child("Nada foi enviado ainda."));
            }
            Stage::Permissao => {
                let destino =
                    a.cfg.as_ref().map(|c| format!("{} · {}", c.provider.label(), c.host())).unwrap_or_default();
                body = body.child(div().text_color(p.warn).text_size(px(12.5)).child(format!(
                    "As linhas do resultado sairão do app para {destino}. A permissão vale só para esta conexão."
                )));
                actions = actions
                    .child(
                        button("ai-permit", p)
                            .py(px(3.))
                            .px(px(10.))
                            .test_support()
                            .on_click(cx.listener(|t, _, _, cx| t.permitir_pergunta(cx)))
                            .child("Permitir nesta conexão"),
                    )
                    .child(
                        small("ai-cancel")
                            .on_click(cx.listener(|t, _, window, cx| t.fechar_e_focar(window, cx)))
                            .child("Cancelar"),
                    );
            }
            Stage::Enviando => {
                actions = actions.child(
                    small("ai-cancel")
                        .on_click(cx.listener(|t, _, window, cx| t.fechar_e_focar(window, cx)))
                        .child("Cancelar"),
                );
                let text = a.full_text();
                body = body.child(if text.is_empty() {
                    div().text_color(p.mut_).child("Pensando…")
                } else {
                    div().font_family(Palette::mono(cx)).text_size(px(13.)).child(SharedString::from(text))
                });
            }
            Stage::Concluido => {
                // com SQL sugerido, o fechar é "Descartar", na linha dos outros botões do resultado
                if !descarta_com_sql(a) {
                    actions = actions.child(
                        small("ai-close")
                            .on_click(cx.listener(|t, _, window, cx| t.fechar_e_focar(window, cx)))
                            .child("Fechar"),
                    );
                }
                body = self.assist_result(a, body, p, cx);
            }
            Stage::Falhou(msg) => {
                actions = actions.child(
                    small("ai-close")
                        .on_click(cx.listener(|t, _, window, cx| t.fechar_e_focar(window, cx)))
                        .child("Fechar"),
                );
                body = body.child(div().text_color(p.err).child(msg.clone()));
            }
        }
        if a.preview
            && let (Some(cfg), Some(prompt)) = (a.cfg.as_ref(), a.prompt.as_ref())
        {
            body = body.child(
                div()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(p.bg)
                    .border_1()
                    .border_color(p.line)
                    .font_family(Palette::mono(cx))
                    .text_size(px(12.))
                    .child(SharedString::from(context_preview(cfg, prompt))),
            );
        }
        // o painel tem no máximo 360 px: o corpo (resposta, prévia) rola dentro dele, e o cabeçalho e a
        // linha de ações ficam de fora da rolagem
        Some(
            div()
                .id("ai-assist")
                .test_support()
                .mx_3()
                .my_2()
                .px(px(14.))
                .py(px(10.))
                .flex()
                .flex_col()
                .min_h_0()
                .gap_2()
                .border_l_4()
                .border_color(p.acc)
                .bg(p.bg2)
                .max_h(px(360.))
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .justify_between()
                        .child(div().font_weight(FontWeight::BOLD).text_size(px(13.)).child(title))
                        .child(div().text_size(px(12.)).text_color(p.mut_).child(a.destination.clone())),
                )
                .child(div().id("ai-corpo").test_support().min_h_0().overflow_y_scroll().child(body))
                .children((!sem_acoes).then_some(actions))
                .into_any_element(),
        )
    }

    /// O resultado pronto, de acordo com o pedido.
    fn assist_result(&self, a: &Assist, body: Div, p: &Palette, cx: &mut Context<Self>) -> Div {
        let text = a.full_text();
        match a.kind {
            Kind::Gerar => {
                let current = self.editor.read(cx).value().to_string();
                let stale = current != a.snapshot;
                let depois = extract_sql(&text);
                let antes = a.snapshot.get(a.target.clone()).unwrap_or("").trim().to_string();
                let antes = if antes.is_empty() { "(nada: o SQL entra no cursor)".to_string() } else { antes };
                let mut out = body
                    .child(div().text_size(px(12.)).text_color(p.mut_).child("Antes"))
                    .child(div().font_family(Palette::mono(cx)).text_size(px(13.)).child(SharedString::from(antes)))
                    .child(div().text_size(px(12.)).text_color(p.mut_).child("Depois (sugestão)"));
                match depois {
                    Some(sql) => {
                        out = out.child(
                            div()
                                .font_family(Palette::mono(cx))
                                .text_size(px(13.))
                                .child(SharedString::from(sql.clone())),
                        );
                        let copy = sql.clone();
                        let mut row = div().flex().flex_wrap().gap_2();
                        if stale {
                            out = out.child(div().text_color(p.warn).text_size(px(12.5)).child(
                                "O texto do editor mudou desde o envio: não troco às cegas. Copie o SQL ou descarte.",
                            ));
                        } else {
                            row = row.child(
                                button("ai-apply", p)
                                    .py(px(3.))
                                    .px(px(10.))
                                    .test_support()
                                    .on_click(cx.listener(|t, _, window, cx| t.aplicar_assist(window, cx)))
                                    .child("Aplicar no editor"),
                            );
                        }
                        let row = row
                            .child(
                                button("ai-copy", p)
                                    .py(px(3.))
                                    .px(px(10.))
                                    .test_support()
                                    .on_click(cx.listener(move |t, _, window, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                        t.toast("SQL copiado", window, cx);
                                    }))
                                    .child("Copiar SQL"),
                            )
                            .child(
                                button("ai-discard", p)
                                    .py(px(3.))
                                    .px(px(10.))
                                    .test_support()
                                    .on_click(cx.listener(|t, _, window, cx| t.fechar_e_focar(window, cx)))
                                    .child("Descartar"),
                            );
                        out.child(row)
                    }
                    // sem bloco ```sql: o texto recebido fica à vista, para o usuário ver o que veio
                    None => out
                        .child(div().text_color(p.warn).child("A resposta não trouxe um bloco de SQL. Veja o texto:"))
                        .child(div().font_family(Palette::mono(cx)).text_size(px(13.)).child(SharedString::from(text))),
                }
            }
            Kind::Explicar => body.child(
                TextView::markdown("ai-explain", text)
                    // a resposta do modelo pode trazer URLs: renderizar não deve abrir nenhuma
                    .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
                    .selectable(true)
                    .scrollable(false)
                    .w_full()
                    .min_w_0()
                    .flex_none(),
            ),
            // a resposta é texto: sem "Aplicar" nem execução; SQL que aparecer nela é só texto para copiar
            Kind::Perguntar => {
                let copia = text.clone();
                body.child(
                    TextView::markdown("ai-pergunta", text)
                        .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
                        .selectable(true)
                        .scrollable(false)
                        .w_full()
                        .min_w_0()
                        .flex_none(),
                )
                .child(
                    div().flex().flex_wrap().gap_2().child(
                        button("ai-copy", p)
                            .py(px(3.))
                            .px(px(10.))
                            .test_support()
                            .on_click(cx.listener(move |t, _, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copia.clone()));
                                t.toast("Resposta copiada", window, cx);
                            }))
                            .child("Copiar"),
                    ),
                )
            }
            Kind::Documentar => {
                let Some(doc) = a.doc.as_ref() else { return body };
                match table_comments(&text, &doc.table) {
                    Err(e) => body.child(div().text_color(p.err).child(e.to_string())),
                    // `{}` ou só colunas que não são desta tabela: a definição das colunas não tem culpa
                    Ok(comments) if comments.is_empty() => body.child(
                        div()
                            .id("doc-sem-comentario")
                            .test_support()
                            .text_color(p.warn)
                            .text_size(px(12.5))
                            .child("A resposta não trouxe comentário para nenhuma coluna desta tabela."),
                    ),
                    Ok(comments) => {
                        let mut out = body;
                        for (i, (col, comment)) in comments.iter().enumerate() {
                            let copy = comment.clone();
                            out = out.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_family(Palette::mono(cx))
                                            .text_size(px(12.5))
                                            .child(format!("{col} → {comment}")),
                                    )
                                    .child(
                                        button(("doc-copy", i), p)
                                            .py(px(2.))
                                            .px(px(8.))
                                            .on_click(cx.listener(move |t, _, window, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                                t.toast("Comentário copiado", window, cx);
                                            }))
                                            .child("Copiar"),
                                    ),
                            );
                        }
                        match comment_alter(doc.db.as_deref(), &doc.table.name, &doc.specs, &comments) {
                            Some(alter) => {
                                let lida = doc.info.clone();
                                out.child(
                                    button("doc-alter", p)
                                        .py(px(3.))
                                        .px(px(10.))
                                        .on_click(cx.listener(move |t, _, window, cx| {
                                            // a aba pode ter trocado de servidor ou de banco desde a leitura
                                            if *t.connection.read(cx).info != lida {
                                                t.toast("A conexão da aba mudou desde a leitura: documente de novo", window, cx);
                                                return;
                                            }
                                            // sem `report`, a janela só abre uma aba com o texto: não executa nem pede o plano
                                            cx.emit(super::TabEvent::OpenPlan { sql: alter.clone(), report: None });
                                        }))
                                        .child("Abrir ALTER em nova aba (não executa)"),
                                )
                            }
                            None => out.child(
                                div()
                                    .id("doc-sem-alter")
                                    .test_support()
                                    .text_color(p.warn)
                                    .text_size(px(12.5))
                                    .child(
                                        "Sem ALTER: a definição de alguma coluna não pode ser reconstruída com segurança. Copie os comentários.",
                                    ),
                            ),
                        }
                    }
                }
            }
        }
    }

    /// O campo de pedido de "Gerar SQL", no topo do editor (em linha própria). Enter envia; Esc fecha.
    pub(super) fn assist_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let input = self.assist_input.as_ref()?;
        Some(
            div()
                // o contexto faz o Esc fechar o campo (e não "Cancelar execução", da aba), e as
                // teclas de executar e formatar, que valem para o editor, não fazem nada aqui
                .key_context("AssistPedido")
                // o clique na barra não chega ao editor (senão moveria o cursor ou a seleção do trecho)
                .occlude()
                .on_action(cx.listener(|t, _: &FecharPedido, window, cx| t.fechar_e_focar(window, cx)))
                .on_action(|_: &RunStatement, _, cx| cx.stop_propagation())
                .on_action(|_: &RunScript, _, cx| cx.stop_propagation())
                .on_action(|_: &ExplainStatement, _, cx| cx.stop_propagation())
                .on_action(|_: &FormatSql, _, cx| cx.stop_propagation())
                // no fluxo do painel, acima do editor: ocupa a própria altura e não cobre o SQL
                .id("ai-barra")
                .test_support()
                .w_full()
                .flex_none()
                .px(px(10.))
                .py(px(6.))
                .flex()
                .items_center()
                .gap_2()
                .bg(p.bg2)
                .border_b_1()
                .border_color(p.line)
                .text_size(px(12.5))
                .child(div().flex_1().min_w_0().child(Input::new(&input.entity)))
                .child(
                    button("ai-gerar-ver", p)
                        .py(px(3.))
                        .px(px(10.))
                        .on_click(cx.listener(|t, _, window, cx| t.pedido_gerar(Start::Preview, window, cx)))
                        .child("Ver contexto"),
                )
                .child(
                    button("ai-gerar-fechar", p)
                        .py(px(3.))
                        .px(px(10.))
                        .on_click(cx.listener(|t, _, window, cx| t.fechar_e_focar(window, cx)))
                        .child("Fechar"),
                )
                .into_any_element(),
        )
    }
}

impl Tab {
    /// O campo da pergunta sobre o resultado, em linha própria no topo do editor, com as sugestões
    /// clicáveis. Enter envia; Esc fecha (o contexto é o mesmo do campo de "Gerar SQL").
    pub(super) fn pergunta_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let input = self.pergunta_input.as_ref()?;
        Some(
            div()
                .key_context("AssistPedido")
                .occlude()
                .on_action(cx.listener(|t, _: &FecharPedido, window, cx| t.fechar_e_focar(window, cx)))
                .on_action(|_: &RunStatement, _, cx| cx.stop_propagation())
                .on_action(|_: &RunScript, _, cx| cx.stop_propagation())
                .on_action(|_: &ExplainStatement, _, cx| cx.stop_propagation())
                .on_action(|_: &FormatSql, _, cx| cx.stop_propagation())
                .id("pergunta-barra")
                .test_support()
                .w_full()
                .flex_none()
                .px(px(10.))
                .py(px(6.))
                .flex()
                .flex_col()
                .gap_2()
                .bg(p.bg2)
                .border_b_1()
                .border_color(p.line)
                .text_size(px(12.5))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(Input::new(&input.entity)))
                        .child(
                            button("pergunta-ver", p)
                                .py(px(3.))
                                .px(px(10.))
                                .on_click(cx.listener(|t, _, window, cx| t.pedido_pergunta(Start::Preview, window, cx)))
                                .child("Ver contexto"),
                        )
                        .child(
                            button("pergunta-fechar", p)
                                .py(px(3.))
                                .px(px(10.))
                                .on_click(cx.listener(|t, _, window, cx| t.fechar_e_focar(window, cx)))
                                .child("Fechar"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(sugestao("pergunta-resuma", "Resuma", p, cx))
                        .child(sugestao("pergunta-fora", "Há valores fora do padrão?", p, cx)),
                )
                .into_any_element(),
        )
    }
}

/// Uma sugestão da pergunta: clicar preenche o campo, sem enviar (o usuário confirma com Enter).
fn sugestao(id: &'static str, texto: &'static str, p: &Palette, cx: &mut Context<Tab>) -> impl IntoElement {
    button(id, p)
        .py(px(2.))
        .px(px(8.))
        .text_size(px(12.))
        .on_click(cx.listener(move |t, _, window, cx| {
            if let Some(campo) = t.pergunta_input.as_ref().map(|i| i.entity.clone()) {
                campo.update(cx, |s, cx| s.set_value(texto, window, cx));
            }
        }))
        .child(texto)
}

impl Assist {
    /// O texto recebido até agora (ou o completo, quando concluído).
    fn full_text(&self) -> String {
        self.text.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// A contagem de linhas que a tela mostra, pelo estágio: antes do envio diz o que vai ("Serão
    /// enviadas…"); depois que o envio começou, o que foi ("Linhas enviadas…"); montando e falha, nenhuma
    /// (a trava pode recusar depois de "Enviando", e a contagem não afirmaria nada).
    fn nota(&self) -> SharedString {
        match self.stage {
            Stage::Pronto | Stage::Permissao => self.nota_antes.clone(),
            Stage::Enviando | Stage::Concluido => self.nota_depois.clone(),
            Stage::Montando | Stage::Falhou(_) => SharedString::default(),
        }
    }
}

#[cfg(test)]
impl Tab {
    /// Põe `pergunta` no campo e envia (como o Enter), sem clicar. Para o teste de janela, que confere o
    /// histórico e a sessão depois do envio.
    pub(crate) fn pergunta_para_teste(&mut self, pergunta: &str, window: &mut Window, cx: &mut Context<Self>) {
        let entity = cx.new(|cx| InputState::new(window, cx));
        entity.update(cx, |s, cx| s.set_value(pergunta, window, cx));
        let sub = cx.subscribe_in(&entity, window, |this: &mut Self, _, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                this.pedido_pergunta(Start::Send, window, cx);
            }
        });
        self.pergunta_input = Some(AssistInput { entity, _sub: sub });
        self.pedido_pergunta(Start::Send, window, cx);
    }

    /// A resposta da pergunta: se já terminou e o texto completo.
    pub(crate) fn resposta_para_teste(&self) -> Option<(bool, String)> {
        self.assist.as_ref().map(|a| (matches!(a.stage, Stage::Concluido), a.full_text()))
    }
}

/// "Gerar" com SQL sugerido: o botão de fechar é "Descartar" (na linha de "Aplicar" e "Copiar").
/// Sem SQL, e nos outros pedidos, o botão é "Fechar".
fn descarta_com_sql(a: &Assist) -> bool {
    a.kind == Kind::Gerar && extract_sql(&a.full_text()).is_some()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use gpui_kit::component::input::Editor;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, Bounds, Render, TestAppContext, WindowBounds, WindowOptions, point, px, size};
    use mygui_ai::{AiSettings, ProviderChoice};
    use mygui_core::sql::ParamValue;
    use mygui_db::TableInfo;

    use crate::connection::Connection;
    use crate::tab::params::Remembered;
    use crate::tab::teste_casa::{
        self, LINHA_SENTINELA, PERGUNTA_SENTINELA, RESPOSTA_SENTINELA, RESPOSTA_SSE, achados_em, liga_ia_em,
        servidor_que_grava,
    };

    use super::*;

    #[test]
    fn alvo_e_a_selecao_depois_a_instrucao_depois_o_cursor() {
        let sql = "SELECT 1;\nSELECT 2";
        // seleção com texto vence
        assert_eq!(target_range(sql, 0..6, Some(10..18), 12), 0..6);
        // seleção só de espaço não conta: vale a instrução
        assert_eq!(target_range("  \nSELECT 2", 0..3, Some(3..11), 5), 3..11);
        // sem seleção nem instrução: inserção no cursor
        assert_eq!(target_range("", 0..0, None, 0), 0..0);
        assert_eq!(target_range(sql, 4..4, None, 4), 4..4);
    }

    #[test]
    fn sem_ia_configurada_o_assistente_fica_desligado() {
        // sem configuração nem variável: nada de botão, nem rede (o comando da paleta só avisa)
        assert!(!AiRuntime::default().is_enabled_with(|_| None));
        let ui = AiSettings { provider: ProviderChoice::Ollama, model: "m".into(), ..Default::default() };
        let ligado = AiRuntime { ui: Some(ui), ui_session_override: true, ..Default::default() };
        assert!(ligado.is_enabled_with(|_| None));
    }

    #[test]
    fn sem_ponto_e_virgula_duplicado_ao_trocar() {
        assert_eq!(fit_replacement("SELECT 1;\n", ";\nSELECT 2"), "SELECT 1");
        assert_eq!(fit_replacement("SELECT 1;", " SELECT 2"), "SELECT 1;");
        assert_eq!(fit_replacement("  SELECT 1  ", ""), "SELECT 1");
    }

    #[test]
    fn vizinhas_seguem_fk_declarada_nos_dois_sentidos() {
        let citadas = vec!["clientes".to_string()];
        // (tabela que aponta, tabela apontada)
        let ligacoes = [
            // entrada: `compras` aponta para `clientes`
            ("compras".to_string(), "clientes".to_string()),
            // saída: `clientes` aponta para `cidades`
            ("clientes".to_string(), "cidades".to_string()),
            // nenhuma das citadas: fica de fora
            ("logs".to_string(), "usuarios".to_string()),
        ];
        assert_eq!(vizinhas(&citadas, &ligacoes), ["compras", "cidades"]);
        // uma citada que também é vizinha não entra como vizinha
        let duas = vec!["clientes".to_string(), "compras".to_string()];
        assert_eq!(vizinhas(&duas, &ligacoes), ["cidades"]);
    }

    /// Editor de teste com o texto dado, focado e renderizado (como na aba).
    struct Holder(Entity<EditorState>);

    impl Render for Holder {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Editor::new(&self.0).size_full()
        }
    }

    fn editor_com(cx: &mut TestAppContext, texto: &str) -> (AnyWindowHandle, Entity<EditorState>) {
        let (window, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::editor::Preferences::default());
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Holder(cx.new(|cx| EditorState::new(window, cx).language("sql"))))
            })
            .unwrap()
        });
        let editor = cx.read(|cx| view.read(cx).0.clone());
        cx.update_window(window, |_, window, cx| {
            window.activate_window();
            editor.update(cx, |state, cx| {
                state.set_value(texto.to_string(), window, cx);
                state.focus(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        (window, editor)
    }

    #[gpui_kit::test]
    fn trocar_o_trecho_e_uma_operacao_so_de_ctrl_z(cx: &mut TestAppContext) {
        let original = "SELECT 1;\nSELECT 2";
        let (window, editor) = editor_com(cx, original);
        cx.update_window(window, |_, window, cx| {
            substituir_trecho(&editor, 0..8, "SELECT 10".into(), window, cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| editor.read(cx).value().to_string()), "SELECT 10;\nSELECT 2");
        cx.simulate_keystrokes(window, "ctrl-z");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| editor.read(cx).value().to_string()), original);
    }

    #[test]
    fn aplicar_so_troca_o_texto_que_foi_enviado() {
        assert!(pode_aplicar("SELECT 1", "SELECT 1"));
        assert!(!pode_aplicar("SELECT 1", "SELECT 1 -- editado depois do envio"));
    }

    #[test]
    fn explicar_envia_o_sql_com_marcadores_e_nao_valores() {
        // o pedido só carrega o texto do editor: `:id` vai como marcador, e o valor digitado nunca entra
        let schema = Schema {
            db: "app".into(),
            tables: vec![TableInfo { name: "clientes".into(), view: false, loaded: true, columns: vec![] }],
        };
        let ask = Ask {
            kind: Kind::Explicar,
            sql: "SELECT nome FROM clientes WHERE id = :id".into(),
            request: String::new(),
            table: String::new(),
            server: String::new(),
            info: Arc::new(ConnInfo::from_url("mysql://test@127.0.0.1:1/app").unwrap()),
            schema: Arc::new(schema),
            pergunta: None,
        };
        let m = prepare(&ask, &Cancel::new()).unwrap();
        assert!(m.doc.is_none());
        assert!(m.prompt.user.contains("WHERE id = :id"));
    }

    impl Tab {
        /// Põe um pedido de ajuda em curso, com o `cancel` dado, para o teste de `encerrar_ia` na janela.
        pub(crate) fn pedido_em_curso_para_teste(&mut self, cancel: Arc<Cancel>) {
            self.assist = Some(pedido(Stage::Enviando, "SELECT 1", 0..0, cancel, ""));
        }
    }

    /// Um pedido "Gerar" no estado dado, sobre o trecho `target` de `snapshot`, com a resposta `text`.
    fn pedido(stage: Stage, snapshot: &str, target: Range<usize>, cancel: Arc<Cancel>, text: &str) -> Assist {
        Assist {
            kind: Kind::Gerar,
            snapshot: snapshot.into(),
            target,
            table: String::new(),
            cfg: None,
            destination: SharedString::default(),
            stage,
            prompt: None,
            doc: None,
            gate: None,
            nota_antes: SharedString::default(),
            nota_depois: SharedString::default(),
            preview: false,
            text: Arc::new(Mutex::new(text.into())),
            cancel,
            _task: Task::ready(()),
            _tick: Task::ready(()),
        }
    }

    #[test]
    fn descartar_o_pedido_cancela_a_chamada() {
        let cancel = Arc::new(Cancel::new());
        let descartado = pedido(Stage::Enviando, "", 0..0, cancel.clone(), "");
        assert!(!cancel.is_cancelled());
        drop(descartado);
        assert!(cancel.is_cancelled());
    }

    /// Aba numa janela, com o editor focado. A conexão aponta para a porta 1, que recusa na hora:
    /// nenhum teste sai da máquina nem usa chave.
    fn aba(cx: &mut TestAppContext, sql: &str) -> (AnyWindowHandle, Entity<Tab>) {
        aba_em(cx, sql, 900., 650.)
    }

    /// Como [`aba`], numa janela de `largura` x `altura` px.
    fn aba_em(cx: &mut TestAppContext, sql: &str, largura: f32, altura: f32) -> (AnyWindowHandle, Entity<Tab>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(largura), px(altura)),
            ))),
            ..Default::default()
        };
        let sql = sql.to_string();
        let (handle, tab) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::init(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/demo").unwrap();
                let connection = cx.new(|cx| Connection::new(info, None, cx));
                cx.new(|cx| Tab::new(&sql, &connection, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.editor.update(cx, |e, cx| e.focus(window, cx)));
        })
        .unwrap();
        cx.run_until_parked();
        (handle, tab)
    }

    /// Depois de a janela apontar a aba para a conexão com `outro` (`UseDb`), a próxima execução usa o runner
    /// desse banco: o runner antigo fecha e o novo tem `outro` como banco (o handshake é conferido em `runner`).
    #[gpui_kit::test]
    fn conexao_com_outro_banco_vira_o_runner_da_proxima_execucao(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, _, cx| {
            tab.update(cx, |t, cx| {
                assert_eq!(t.runner_db().as_deref(), Some("demo"));
                let outro = cx
                    .new(|cx| Connection::new(ConnInfo::from_url("mysql://test@127.0.0.1:1/outro").unwrap(), None, cx));
                t.set_connection(outro, cx);
                assert!(t.sync_runner(cx));
                assert_eq!(t.runner_db().as_deref(), Some("outro"));
            })
        })
        .unwrap();
    }

    /// O assistente ligado (sem chamar provedor algum: os testes não enviam nada).
    fn liga_ia(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(AiRuntime {
                ui: Some(AiSettings {
                    provider: ProviderChoice::Ollama,
                    model: "modelo-teste".into(),
                    ..Default::default()
                }),
                ui_session_override: true,
                ..Default::default()
            })
        });
    }

    fn texto(cx: &mut TestAppContext, tab: &Entity<Tab>) -> String {
        cx.read(|cx| tab.read(cx).editor.read(cx).value().to_string())
    }

    #[gpui_kit::test]
    fn aplicar_com_o_editor_mudado_nao_troca_e_mantem_o_painel(cx: &mut TestAppContext) {
        let original = "SELECT 1;\nSELECT 2";
        let (handle, tab) = aba(cx, original);
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.editor.update(cx, |e, cx| e.set_value("SELECT 1;\nSELECT 2 -- editado".to_string(), window, cx));
                t.assist =
                    Some(pedido(Stage::Concluido, original, 0..8, Arc::new(Cancel::new()), "```sql\nSELECT 10\n```"));
                t.aplicar_assist(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(texto(cx, &tab), "SELECT 1;\nSELECT 2 -- editado", "o editor não foi trocado às cegas");
        assert!(cx.read(|cx| tab.read(cx).assist.is_some()), "o painel continua para copiar o SQL");
    }

    #[gpui_kit::test]
    fn aplicar_com_o_texto_enviado_troca_o_trecho_e_um_ctrl_z_desfaz(cx: &mut TestAppContext) {
        let original = "SELECT 1;\nSELECT 2";
        let (handle, tab) = aba(cx, original);
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.assist =
                    Some(pedido(Stage::Concluido, original, 0..8, Arc::new(Cancel::new()), "```sql\nSELECT 10\n```"));
                t.aplicar_assist(window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(texto(cx, &tab), "SELECT 10;\nSELECT 2");
        assert!(cx.read(|cx| tab.read(cx).assist.is_none()), "aplicado: o painel fecha");
        cx.simulate_keystrokes(handle, "ctrl-z");
        cx.run_until_parked();
        assert_eq!(texto(cx, &tab), original, "um Ctrl+Z desfaz a troca inteira");
    }

    #[gpui_kit::test]
    fn resposta_de_pedido_trocado_nao_mexe_no_pedido_atual(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        let antigo = Arc::new(Cancel::new());
        cx.update_window(handle, |_, _, cx| {
            tab.update(cx, |t, cx| {
                t.assist = Some(pedido(Stage::Enviando, "SELECT 1", 0..0, Arc::new(Cancel::new()), "parcial"));
                t.assist_concluido(&antigo, Ok("resposta de outro pedido".into()), cx);
                t.assist_falhou(&antigo, "erro de outro pedido".into(), cx);
            });
        })
        .unwrap();
        let (enviando, text) = cx.read(|cx| {
            let a = tab.read(cx).assist.as_ref().expect("o pedido atual continua");
            (matches!(a.stage, Stage::Enviando), a.full_text())
        });
        assert!(enviando, "a etapa do pedido atual não muda");
        assert_eq!(text, "parcial", "a resposta do pedido antigo não entra no atual");
    }

    #[gpui_kit::test]
    fn sem_ia_configurada_os_pedidos_nao_abrem(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update(|cx| cx.set_global(AiRuntime { ui: None, ui_session_override: true, ..Default::default() }));
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.open_gerar(window, cx);
                assert!(t.assist_input.is_none(), "Gerar: sem campo");
                t.explicar_ai(window, cx);
                t.documentar_ai("clientes", window, cx);
                assert!(t.assist.is_none(), "Explicar e Documentar: sem pedido");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn ctrl_i_abre_o_campo_esc_fecha_e_o_foco_volta_ao_editor(cx: &mut TestAppContext) {
        liga_ia(cx);
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.simulate_keystrokes(handle, "ctrl-i");
        cx.run_until_parked();
        assert!(cx.read(|cx| tab.read(cx).assist_input.is_some()), "Ctrl+I abre o campo");
        cx.simulate_keystrokes(handle, "escape");
        cx.run_until_parked();
        assert!(cx.read(|cx| tab.read(cx).assist_input.is_none()), "Esc fecha o campo");
        cx.simulate_keystrokes(handle, "x");
        cx.run_until_parked();
        assert!(texto(cx, &tab).contains('x'), "o foco voltou ao editor: o que se digita entra nele");
    }

    /// Um pedido sobre `sql`, com a tabela `clientes` (no catálogo) e uma conexão que recusa na hora.
    fn pedido_de(kind: Kind, sql: &str) -> Ask {
        let schema = Schema {
            db: "app".into(),
            tables: vec![TableInfo { name: "clientes".into(), view: false, loaded: true, columns: vec![] }],
        };
        Ask {
            kind,
            sql: sql.into(),
            request: String::new(),
            table: "clientes".into(),
            server: String::new(),
            info: Arc::new(ConnInfo::from_url("mysql://test@127.0.0.1:1/app").unwrap()),
            schema: Arc::new(schema),
            pergunta: None,
        }
    }

    #[test]
    fn cancelado_antes_de_comecar_nao_conecta() {
        let chamadas = Cell::new(0);
        let conecta = |info: &ConnInfo| {
            chamadas.set(chamadas.get() + 1);
            Session::connect(info)
        };
        let cancel = Cancel::new();
        cancel.cancel();
        assert!(prepare_com(&pedido_de(Kind::Explicar, "SELECT 1"), &cancel, conecta).is_err());
        assert!(prepare_com(&pedido_de(Kind::Documentar, ""), &cancel, conecta).is_err());
        assert_eq!(chamadas.get(), 0, "cancelado: nenhuma conexão");
        // sem cancelar, a mesma montagem chega à conexão (prova que a injeção é a usada)
        assert!(prepare_com(&pedido_de(Kind::Explicar, "SELECT 1"), &Cancel::new(), conecta).is_ok());
        assert_eq!(chamadas.get(), 1);
    }

    #[test]
    fn laco_de_fks_para_na_primeira_leitura_cancelada() {
        let nomes = ["clientes".to_string(), "compras".to_string()];
        let cancel = Cancel::new();
        let leituras = Cell::new(0);
        let resultado = ligacoes_das_citadas(&nomes, &cancel, |_, _| {
            leituras.set(leituras.get() + 1);
            cancel.cancel();
            Vec::new()
        });
        assert!(resultado.is_err(), "cancelado no meio: a montagem para");
        assert_eq!(leituras.get(), 1, "nenhuma leitura depois do cancelamento");
    }

    #[test]
    fn laco_de_fks_le_os_dois_sentidos_de_cada_tabela_na_ordem() {
        let nomes = ["clientes".to_string(), "compras".to_string()];
        let leituras = Cell::new(0);
        let ligacoes = ligacoes_das_citadas(&nomes, &Cancel::new(), |nome, sentido| {
            leituras.set(leituras.get() + 1);
            match (nome, sentido) {
                ("clientes", Sentido::Saem) => vec!["cidades".to_string()],
                ("clientes", Sentido::Entram) => vec!["compras".to_string()],
                ("compras", Sentido::Saem) => vec!["clientes".to_string()],
                _ => Vec::new(),
            }
        })
        .unwrap();
        assert_eq!(leituras.get(), 4, "duas tabelas, dois sentidos cada");
        assert_eq!(
            ligacoes,
            [("clientes", "cidades"), ("compras", "clientes"), ("compras", "clientes")]
                .map(|(de, para)| (de.to_string(), para.to_string()))
                .to_vec()
        );
    }

    /// Um pedido de Documentar concluído com a resposta `texto` (a tabela `clientes`, coluna `id`).
    fn documentacao(texto: &str) -> Assist {
        let mut a = pedido(Stage::Concluido, "", 0..0, Arc::new(Cancel::new()), texto);
        a.kind = Kind::Documentar;
        a.table = "clientes".into();
        a.doc = Some(DocInfo {
            db: None,
            table: TableSchema { name: "clientes".into(), columns: vec![("id".into(), "int".into())] },
            specs: vec![],
            info: ConnInfo::from_url("mysql://test@127.0.0.1:1/demo").unwrap(),
        });
        a
    }

    #[gpui_kit::test]
    fn documentar_sem_comentario_diz_isso_sem_culpar_a_definicao(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        for resposta in ["{}", r#"{"outra":"x"}"#] {
            cx.update_window(handle, |_, window, cx| {
                tab.update(cx, |t, _| t.assist = Some(documentacao(resposta)));
                window.render_frame(cx);
                assert!(window.try_find("doc-sem-comentario").is_some(), "{resposta}: o aviso aparece");
                assert!(window.try_find("doc-sem-alter").is_none(), "{resposta}: não culpa a definição");
                assert!(window.try_find("doc-alter").is_none(), "{resposta}: sem ALTER");
            })
            .unwrap();
        }
        // comentário que não vira ALTER (a coluna não tem definição): a mensagem de antes, sem o aviso novo
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, _| t.assist = Some(documentacao(r#"{"id":"Identificador"}"#)));
            window.render_frame(cx);
            assert!(window.try_find("doc-sem-comentario").is_none());
            assert!(window.try_find("doc-sem-alter").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn gerar_com_sql_fecha_so_por_descartar(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        for (resposta, com_sql) in [("```sql\nSELECT 2\n```", true), ("sem bloco de SQL", false)] {
            cx.update_window(handle, |_, window, cx| {
                let a = pedido(Stage::Concluido, "SELECT 1", 0..0, Arc::new(Cancel::new()), resposta);
                tab.update(cx, |t, _| t.assist = Some(a));
                window.render_frame(cx);
                assert_eq!(window.try_find("ai-discard").is_some(), com_sql, "{resposta:?}: Descartar");
                assert_eq!(window.try_find("ai-close").is_some(), !com_sql, "{resposta:?}: Fechar");
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn montando_tem_cancelar(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, window, cx| {
            let a = pedido(Stage::Montando, "SELECT 1", 0..0, Arc::new(Cancel::new()), "");
            tab.update(cx, |t, _| t.assist = Some(a));
            window.render_frame(cx);
            assert!(window.try_find("ai-cancel").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn barra_do_pedido_tem_linha_propria_e_o_editor_fica_com_o_resto(cx: &mut TestAppContext) {
        liga_ia(cx);
        let (handle, tab) = aba(cx, "SELECT 1");
        let editor = cx.read(|cx| tab.read(cx).editor.entity_id());
        let sem_barra = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.find(("input", editor)).bounds()
            })
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.open_gerar(window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        let (barra, com_barra) = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                (window.find("ai-barra").bounds(), window.find(("input", editor)).bounds())
            })
            .unwrap();
        assert!(com_barra.origin.y >= barra.origin.y + barra.size.height, "o editor começa abaixo da barra");
        let soma = f32::from(com_barra.size.height + barra.size.height);
        assert!((soma - f32::from(sem_barra.size.height)).abs() < 1.0, "barra + editor = editor sem barra");
    }

    #[gpui_kit::test]
    fn valor_digitado_no_formulario_nao_vai_ao_prompt_da_ia(cx: &mut TestAppContext) {
        liga_ia(cx);
        let sql = "SELECT nome FROM clientes WHERE id = :id";
        let (handle, tab) = aba(cx, sql);
        // o valor é digitado no formulário de parâmetros e confirmado com Enter
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.execute(sql.into(), false, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.simulate_input(handle, "987654");
        cx.simulate_keystrokes(handle, "enter");
        cx.run_until_parked();
        let lembrado = cx.update(|cx| cx.try_global::<Remembered>().and_then(|m| m.0.get("id").cloned()));
        assert_eq!(lembrado, Some(ParamValue::Text("987654".into())), "o formulário recebeu o valor");
        // Explicar pelo caminho real: o editor ainda tem o marcador `:id`, e só o marcador vai à IA
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.explicar_ai(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let (system, user) = cx.read(|cx| {
            let a = tab.read(cx).assist.as_ref().expect("o pedido de Explicar abriu");
            let p = a.prompt.as_ref().expect("o contexto ficou pronto, sem enviar");
            (p.system.clone(), p.user.clone())
        });
        assert!(user.contains("WHERE id = :id"), "o prompt leva o marcador");
        assert!(!user.contains("987654") && !system.contains("987654"), "o valor não vai à IA");
    }

    /// Servidor HTTP falso que só conta conexões que chegam: zero quando nada sai.
    fn servidor_contador() -> (std::net::TcpListener, String) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());
        (listener, url)
    }

    fn conexoes(listener: &std::net::TcpListener) -> usize {
        let mut n = 0;
        while listener.accept().is_ok() {
            n += 1;
        }
        n
    }

    /// Um `state.json` (com `conteudo`) e um `~/.myclirc` temporários, só com dados sintéticos.
    fn arquivos(nome: &str, conteudo: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("mygui-ui-pergunta-{}-{nome}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let state = d.join("state.json");
        std::fs::write(&state, conteudo).unwrap();
        let rc = d.join("myclirc");
        std::fs::write(&rc, "[alias_dsn]\nlocal = mysql://root:segredo@127.0.0.1:3398/demo\n").unwrap();
        (state, rc)
    }

    fn ollama(url: &str) -> Config {
        Config::from_vars(|k| match k {
            "MYGUI_AI_PROVIDER" => Some("ollama".into()),
            "MYGUI_AI_MODEL" => Some("modelo-teste".into()),
            "MYGUI_AI_URL" => Some(url.into()),
            _ => None,
        })
        .unwrap()
        .unwrap()
    }

    fn montagem(acesso: Acesso) -> Montagem {
        Montagem {
            prompt: Prompt { system: "instruções".into(), user: "Pergunta:\n<DADOS>\nResuma\n</DADOS>".into() },
            doc: None,
            acesso: Some(acesso),
            nota_antes: "Serão enviadas 1 de 1 linhas".into(),
            nota_depois: "Linhas enviadas: 1 de 1".into(),
        }
    }

    /// Um pedido de "Perguntar" com a trava `gate`, já montado (no estágio `stage`).
    fn perguntar(stage: Stage, gate: Gate) -> Assist {
        let mut a = pedido(stage, "", 0..0, Arc::new(Cancel::new()), "");
        a.kind = Kind::Perguntar;
        a.gate = Some(gate);
        a
    }

    #[gpui_kit::test]
    fn sem_permissao_pede_a_concessao_e_nada_sai(cx: &mut TestAppContext) {
        let (listener, url) = servidor_contador();
        let (handle, tab) = aba(cx, "SELECT 1");
        // conexão sem alias: a permissão ainda não existe nesta sessão, então a trava pede
        let gate = Gate {
            origin: origem_de(None, "mysql://ana@127.0.0.1:3398"),
            state: Some(std::env::temp_dir().join("mygui-ui-nao-existe").join("state.json")),
            myclirc: None,
        };
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                let a = perguntar(Stage::Montando, gate);
                let cancel = a.cancel.clone();
                t.assist = Some(a);
                t.assist_pronto(&cancel, ollama(&url), Start::Send, Ok(montagem(Acesso::Pedir)), cx);
                assert!(matches!(t.assist.as_ref().map(|a| &a.stage), Some(Stage::Permissao)), "pede a concessão");
            });
            window.render_frame(cx);
            assert!(window.try_find("ai-permit").is_some(), "o botão Permitir nesta conexão aparece");
        })
        .unwrap();
        // mesmo que o envio seja pedido à força, a trava recusa e nenhuma conexão sai
        cx.update_window(handle, |_, _, cx| tab.update(cx, |t, cx| t.enviar_assist(cx))).unwrap();
        cx.run_until_parked();
        let falhou = cx.read(|cx| match &tab.read(cx).assist.as_ref().map(|a| &a.stage) {
            Some(Stage::Falhou(msg)) => msg.to_string(),
            _ => String::new(),
        });
        assert_eq!(falhou, MSG_SEM_PERMISSAO);
        assert_eq!(conexoes(&listener), 0, "sem permissão, o servidor não recebeu nada");
        // controle: o servidor falso conta quando alguém conecta de verdade
        let _ = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert_eq!(conexoes(&listener), 1);
    }

    #[gpui_kit::test]
    fn conceder_nesta_sessao_mostra_a_previa_e_nao_envia(cx: &mut TestAppContext) {
        let (listener, url) = servidor_contador();
        let (handle, tab) = aba(cx, "SELECT 1");
        let owner = "ana@127.0.0.1:3398";
        let gate = Gate { origin: origem_de(None, "mysql://ana@127.0.0.1:3398"), state: None, myclirc: None };
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                let a = perguntar(Stage::Permissao, gate);
                t.assist = Some(a);
                t.assist.as_mut().unwrap().cfg = Some(ollama(&url));
                t.assist.as_mut().unwrap().prompt = Some(montagem(Acesso::Pedir).prompt);
                t.permitir_pergunta(cx);
                assert!(matches!(t.assist.as_ref().map(|a| &a.stage), Some(Stage::Pronto)), "concedida: vai à prévia");
                assert!(t.assist.as_ref().is_some_and(|a| a.preview), "a prévia aparece");
            });
            window.render_frame(cx);
            assert!(window.try_find("ai-send").is_some(), "o botão Enviar aparece");
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.try_global::<AskSession>().is_some_and(|s| s.0.contains(owner))));
        assert_eq!(conexoes(&listener), 0, "conceder não envia");
    }

    /// Conceder com uma gravação de sessão e de Produção já pendente na fila da interface: a permissão já
    /// está no disco antes de a fila andar (gravada na hora), e as duas gravações pendentes depois não a apagam.
    #[gpui_kit::test]
    fn conceder_com_gravacao_pendente_mantem_as_duas(cx: &mut TestAppContext) {
        let (state, rc) = arquivos("concede-pendente", "{}");
        let (handle, tab) = aba(cx, "SELECT 1");
        let gate = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398"),
            state: Some(state.clone()),
            myclirc: Some(rc),
        };
        let pendente = state.clone();
        cx.update_window(handle, |_, _, cx| {
            tab.update(cx, |t, cx| {
                t.assist = Some(perguntar(Stage::Permissao, gate));
                // gravações da interface que ainda não rodaram quando a permissão é concedida
                cx.spawn(async move |_, _| {
                    let sessao = mygui_core::session::Session { alias: "sessao-pendente".into(), ..Default::default() };
                    state_file::save_session(&pendente, &sessao).unwrap();
                    state_file::set_protection(&pendente, None, "prod", false, state_file::Environment::Production)
                        .unwrap();
                })
                .detach();
                t.permitir_pergunta(cx);
                assert!(matches!(t.assist.as_ref().map(|a| &a.stage), Some(Stage::Pronto)), "concedida: vai à prévia");
            });
        })
        .unwrap();
        // a permissão já está no disco: não depende da fila
        assert_eq!(ai_grant::grants(&state_file::load(&state)).len(), 1, "gravada antes da fila andar");
        cx.run_until_parked();
        let doc = state_file::load(&state);
        assert_eq!(ai_grant::grants(&doc).len(), 1, "a permissão segue depois das gravações pendentes");
        assert_eq!(state_file::load_session(&state).alias, "sessao-pendente", "a sessão pendente foi gravada");
        assert_eq!(
            state_file::environments(&doc).get("prod"),
            Some(&state_file::Environment::Production),
            "a marca de Produção pendente foi gravada"
        );
    }

    /// `state.json` ilegível: a concessão falha com a mensagem e não grava permissão nenhuma.
    #[gpui_kit::test]
    fn conceder_com_state_ilegivel_falha_sem_gravar(cx: &mut TestAppContext) {
        let (state, rc) = arquivos("concede-ilegivel", "{ truncado");
        let (handle, tab) = aba(cx, "SELECT 1");
        let gate = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398"),
            state: Some(state.clone()),
            myclirc: Some(rc),
        };
        cx.update_window(handle, |_, _, cx| {
            tab.update(cx, |t, cx| {
                t.assist = Some(perguntar(Stage::Permissao, gate));
                t.permitir_pergunta(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let falhou = cx.read(|cx| match tab.read(cx).assist.as_ref().map(|a| &a.stage) {
            Some(Stage::Falhou(msg)) => msg.to_string(),
            _ => String::new(),
        });
        assert!(falhou.contains("state.json"), "a mensagem diz o que falhou: {falhou}");
        assert_eq!(std::fs::read_to_string(&state).unwrap(), "{ truncado", "o arquivo não foi regravado");
    }

    /// "Permitir" numa conexão, com uma prévia de centenas de linhas (dados sintéticos), numa janela de
    /// `largura` x `altura`: em cada tipo de pedido, "Enviar" fica dentro do painel e o painel dentro da janela.
    /// `enche`: a prévia leva o painel ao máximo de 360 px (e o corpo tem de rolar).
    fn previa_longa_no_painel(cx: &mut TestAppContext, largura: f32, altura: f32, enche: bool) {
        let (listener, url) = servidor_contador();
        let (handle, tab) = aba_em(cx, "SELECT 1", largura, altura);
        let longo = (0..400).map(|i| format!("linha {i}: valor sintético")).collect::<Vec<_>>().join("\n");
        let gate = Gate { origin: origem_de(None, "mysql://ana@127.0.0.1:3398"), state: None, myclirc: None };
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                let mut a = perguntar(Stage::Permissao, gate);
                a.cfg = Some(ollama(&url));
                a.prompt = Some(Prompt {
                    system: "instruções".into(),
                    user: format!("Pergunta:\n<DADOS>\n{longo}\n</DADOS>"),
                });
                t.assist = Some(a);
                t.permitir_pergunta(cx);
            });
            // "Permitir" abre a prévia; depois, cada tipo de pedido que usa o painel
            for kind in [Kind::Perguntar, Kind::Gerar, Kind::Explicar, Kind::Documentar] {
                tab.update(cx, |t, _| {
                    if let Some(a) = t.assist.as_mut() {
                        a.kind = kind;
                    }
                });
                window.render_frame(cx);
                let painel = window.find("ai-assist").bounds();
                let corpo = window.find("ai-corpo").bounds();
                let envia = window.find("ai-send").bounds();
                let (topo, fundo) = (f32::from(painel.origin.y), f32::from(painel.origin.y + painel.size.height));
                if enche {
                    assert!(
                        (f32::from(painel.size.height) - 360.).abs() < 1.,
                        "a prévia longa enche o painel de 360 px"
                    );
                }
                assert!(f32::from(corpo.size.height) > 0., "o corpo rola, com altura");
                assert!(f32::from(envia.origin.y) >= topo, "Enviar começa dentro do painel");
                assert!(f32::from(envia.origin.y + envia.size.height) <= fundo, "Enviar termina dentro do painel");
                assert!(fundo <= altura, "o painel cabe na janela de {largura}x{altura}");
            }
            // sem a prévia, o painel é menor e o corpo continua com altura
            tab.update(cx, |t, cx| t.alternar_contexto(cx));
            window.render_frame(cx);
            let painel = window.find("ai-assist").bounds();
            assert!(f32::from(painel.size.height) < 360., "sem prévia, o painel não enche");
            assert!(f32::from(window.find("ai-corpo").bounds().size.height) > 0.);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(conexoes(&listener), 0, "conferir o painel não envia nada");
    }

    #[gpui_kit::test]
    fn previa_longa_deixa_enviar_visivel_dentro_do_painel(cx: &mut TestAppContext) {
        previa_longa_no_painel(cx, 1280., 800., true);
    }

    #[gpui_kit::test]
    fn previa_longa_em_janela_baixa_deixa_enviar_visivel(cx: &mut TestAppContext) {
        previa_longa_no_painel(cx, 900., 450., false);
    }

    #[gpui_kit::test]
    fn producao_marcada_entre_a_previa_e_o_envio_bloqueia(cx: &mut TestAppContext) {
        let (listener, url) = servidor_contador();
        // a prévia foi feita com a conexão permitida e fora de Produção
        let (state, rc) =
            arquivos("producao", r#"{"ai":{"result_grants":[{"alias":"local","owner":"root@127.0.0.1:3398"}]}}"#);
        let gate = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398"),
            state: Some(state.clone()),
            myclirc: Some(rc),
        };
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, _, cx| {
            tab.update(cx, |t, cx| {
                let a = perguntar(Stage::Pronto, gate);
                let cancel = a.cancel.clone();
                t.assist = Some(a);
                t.assist_pronto(&cancel, ollama(&url), Start::Preview, Ok(montagem(Acesso::Permitida)), cx);
            });
        })
        .unwrap();
        // depois da prévia, alguém marca a conexão como Produção: o envio relê e recusa
        std::fs::write(
            &state,
            r#"{"connections":{"local":{"environment":"production"}},"ai":{"result_grants":[{"alias":"local","owner":"root@127.0.0.1:3398"}]}}"#,
        )
        .unwrap();
        cx.update_window(handle, |_, _, cx| tab.update(cx, |t, cx| t.enviar_assist(cx))).unwrap();
        cx.run_until_parked();
        let falhou = cx.read(|cx| match &tab.read(cx).assist.as_ref().map(|a| &a.stage) {
            Some(Stage::Falhou(msg)) => msg.to_string(),
            _ => String::new(),
        });
        assert_eq!(falhou, MSG_PRODUCAO);
        assert_eq!(conexoes(&listener), 0, "Produção: o servidor não recebeu nada");
    }

    #[gpui_kit::test]
    fn a_previa_e_exatamente_o_que_sai_para_a_ia(cx: &mut TestAppContext) {
        use mygui_ai::request_body;
        let (state, rc) =
            arquivos("previa-igual", r#"{"ai":{"result_grants":[{"alias":"local","owner":"root@127.0.0.1:3398"}]}}"#);
        let (url, recebido) = servidor_que_grava("");
        let cfg = ollama(&url);
        let gate = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398"),
            state: Some(state),
            myclirc: Some(rc),
        };
        let (handle, tab) = aba(cx, "SELECT 1");
        let previsto = cx
            .update_window(handle, |_, _, cx| {
                tab.update(cx, |t, cx| {
                    let a = perguntar(Stage::Montando, gate);
                    let cancel = a.cancel.clone();
                    t.assist = Some(a);
                    t.assist_pronto(&cancel, cfg.clone(), Start::Preview, Ok(montagem(Acesso::Permitida)), cx);
                    // a prévia guarda o Prompt; o corpo que a IA recebe tem de ser o mesmo
                    let previsto = t
                        .assist
                        .as_ref()
                        .and_then(|a| a.prompt.as_ref())
                        .map(|p| request_body(&cfg, p))
                        .expect("a prévia tem o Prompt");
                    t.enviar_assist(cx);
                    previsto
                })
            })
            .unwrap();
        cx.run_until_parked();
        let corpo = recebido.recv_timeout(Duration::from_secs(5)).expect("o servidor recebe o envio");
        let enviado: serde_json::Value = serde_json::from_slice(&corpo).expect("corpo JSON");
        assert_eq!(enviado, previsto, "o que sai é o Prompt da prévia, byte a byte no JSON");
    }

    #[gpui_kit::test]
    fn producao_nao_abre_o_campo_da_pergunta(cx: &mut TestAppContext) {
        let (state, rc) = arquivos(
            "abre-producao",
            r#"{"connections":{"local":{"environment":"production"}},"ai":{"result_grants":[{"alias":"local","owner":"root@127.0.0.1:3398"}]}}"#,
        );
        let gate = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398"),
            state: Some(state),
            myclirc: Some(rc),
        };
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.checa_abertura_pergunta(gate, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| tab.read(cx).pergunta_input.is_none()), "Produção: o campo não abre");
    }

    #[gpui_kit::test]
    fn com_permissao_o_campo_da_pergunta_abre(cx: &mut TestAppContext) {
        let (state, rc) =
            arquivos("abre-permitida", r#"{"ai":{"result_grants":[{"alias":"local","owner":"root@127.0.0.1:3398"}]}}"#);
        let gate = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398"),
            state: Some(state),
            myclirc: Some(rc),
        };
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| t.checa_abertura_pergunta(gate, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(cx.read(|cx| tab.read(cx).pergunta_input.is_some()), "fora de Produção o campo abre");
    }

    #[gpui_kit::test]
    fn a_pergunta_usa_a_origem_do_resultado_nao_a_conexao_atual(cx: &mut TestAppContext) {
        // a trava lê o state.json e o ~/.myclirc: na casa temporária, nunca os desta máquina
        let Some(casa) = em_casa_temporaria("a_pergunta_usa_a_origem_do_resultado_nao_a_conexao_atual") else {
            return;
        };
        prepara_casa(&casa, false);
        liga_ia(cx);
        // a aba aponta para test@127.0.0.1:1; o resultado veio de root@127.0.0.1:3398, salvo como "local"
        let (handle, tab) = aba(cx, "SELECT 1");
        let origem = cx
            .update_window(handle, |_, window, cx| {
                tab.update(cx, |t, cx| {
                    t.begin_execution(&crate::tab::params::Prepared::plain("SELECT 1".into()), cx);
                    let set = mygui_db::ResultSet {
                        columns: vec!["id".into()],
                        numeric: vec![true],
                        rows: vec![vec![Some("1".into())].into_boxed_slice()],
                        ..Default::default()
                    };
                    t.show_result_for_test(set, window, cx);
                    if let Output::Grid(g) = &mut t.output {
                        let info = ConnInfo::from_url("mysql://root:senha-sintetica@127.0.0.1:3398/demo")
                            .expect("URL sintética");
                        g.origin = Arc::new(info);
                        g.origin_alias = Some("local".into());
                    }
                    let entity = cx.new(|cx| InputState::new(window, cx));
                    let sub = cx.subscribe_in(&entity, window, |_: &mut Tab, _, _: &InputEvent, _, _| {});
                    entity.update(cx, |s, cx| s.set_value("Resuma", window, cx));
                    t.pergunta_input = Some(AssistInput { entity, _sub: sub });
                    t.pedido_pergunta(Start::Preview, window, cx);
                    let origem = t
                        .assist
                        .as_ref()
                        .and_then(|a| a.gate.as_ref())
                        .map(|g| (g.origin.alias.clone(), g.origin.owner.clone()));
                    // nada de leitura de estado real: o pedido some aqui, sem rodar a trava
                    t.assist = None;
                    origem
                })
            })
            .unwrap();
        assert_eq!(origem, Some((Some("local".to_string()), "root@127.0.0.1:3398".to_string())));
    }

    #[gpui_kit::test]
    fn trocar_a_ia_interrompe_o_pedido_em_curso(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        let gate = Gate { origin: origem_de(None, "mysql://ana@127.0.0.1:3398"), state: None, myclirc: None };
        let cancel = cx
            .update_window(handle, |_, _, cx| {
                tab.update(cx, |t, cx| {
                    let a = perguntar(Stage::Enviando, gate);
                    let cancel = a.cancel.clone();
                    t.assist = Some(a);
                    // a troca de IA nas Configurações fecha o painel de todas as abas (`refresh_ai_tabs`)
                    t.fechar_assist(cx);
                    cancel
                })
            })
            .unwrap();
        assert!(cancel.is_cancelled(), "o envio em curso é cancelado");
        assert!(cx.read(|cx| tab.read(cx).assist.is_none()));
    }

    /// A casa temporária deste módulo de testes (ver `teste_casa::em_casa_temporaria`).
    fn em_casa_temporaria(teste: &str) -> Option<PathBuf> {
        teste_casa::em_casa_temporaria(&format!("tab::assist::tests::{teste}"))
    }

    /// A casa do teste: `~/.myclirc` com `local` (dados sintéticos) e, se `com_permissao`, a permissão de
    /// `local` gravada no `state.json`. Devolve o caminho do `state.json`.
    fn prepara_casa(casa: &Path, com_permissao: bool) -> PathBuf {
        std::fs::write(
            casa.join(".myclirc"),
            "[alias_dsn]\nlocal = mysql://root:senha-sintetica@127.0.0.1:3398/demo\n",
        )
        .unwrap();
        let state = casa.join(".config").join("my-gui").join("state.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        if com_permissao {
            ai_grant::grant(&state, "local", "root@127.0.0.1:3398").unwrap();
        }
        state
    }

    /// Uma origem a partir de uma URL sintética, com o alias dado (`None`: sem alias), pelo caminho do app.
    fn origem_de(alias: Option<&str>, url: &str) -> AskOrigin {
        AskOrigin::new(alias.map(String::from), &ConnInfo::from_url(url).unwrap())
    }

    /// Põe na aba um resultado de uma linha (`valor`, dado sintético) vindo da conexão `url`, com o alias dado.
    fn mostra_resultado(
        t: &mut Tab,
        window: &mut Window,
        cx: &mut Context<Tab>,
        alias: Option<&str>,
        url: &str,
        valor: &str,
    ) {
        t.begin_execution(&crate::tab::params::Prepared::plain("SELECT 1".into()), cx);
        let set = mygui_db::ResultSet {
            columns: vec!["valor".into()],
            numeric: vec![false],
            rows: vec![vec![Some(valor.into())].into_boxed_slice()],
            ..Default::default()
        };
        t.show_result_for_test(set, window, cx);
        if let Output::Grid(g) = &mut t.output {
            g.origin = Arc::new(ConnInfo::from_url(url).unwrap());
            g.origin_alias = alias.map(String::from);
        }
    }

    /// O campo da pergunta aberto com `pergunta` escrita, como se o usuário tivesse digitado.
    fn abre_campo_pergunta(t: &mut Tab, window: &mut Window, cx: &mut Context<Tab>, pergunta: &str) {
        let entity = cx.new(|cx| InputState::new(window, cx));
        let sub = cx.subscribe_in(&entity, window, |_: &mut Tab, _, _: &InputEvent, _, _| {});
        entity.update(cx, |s, cx| s.set_value(pergunta, window, cx));
        t.pergunta_input = Some(AssistInput { entity, _sub: sub });
    }

    /// Deixa o pedido andar até concluir ou falhar (no máximo uns 5 s): a chamada à IA roda em segundo plano.
    fn espera_pedido(cx: &mut TestAppContext, tab: &Entity<Tab>) {
        for _ in 0..500 {
            cx.run_until_parked();
            let fim = cx.read(|cx| {
                tab.read(cx).assist.as_ref().is_some_and(|a| matches!(a.stage, Stage::Concluido | Stage::Falhou(_)))
            });
            if fim {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui_kit::test]
    fn campo_aberto_com_resultado_novo_pergunta_com_a_origem_e_as_linhas_dele(cx: &mut TestAppContext) {
        let Some(casa) = em_casa_temporaria("campo_aberto_com_resultado_novo_pergunta_com_a_origem_e_as_linhas_dele")
        else {
            return;
        };
        prepara_casa(&casa, false);
        liga_ia(cx);
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                // o campo abre com o resultado A (alias `local`); depois chega o B (outra conexão, sem alias)
                mostra_resultado(
                    t,
                    window,
                    cx,
                    Some("local"),
                    "mysql://root:senha-sintetica@127.0.0.1:3398/demo",
                    "VALOR-A-1111",
                );
                abre_campo_pergunta(t, window, cx, "Resuma");
                mostra_resultado(t, window, cx, None, "mysql://ana@127.0.0.1:3399/outra", "VALOR-B-2222");
                assert!(t.pergunta_input.is_some(), "o resultado novo não fecha o campo");
                t.pedido_pergunta(Start::Preview, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let (origem, prompt, antes) = cx.read(|cx| {
            let a = tab.read(cx).assist.as_ref().expect("o pedido abriu");
            (a.gate.as_ref().map(|g| g.origin.clone()), a.prompt.as_ref().map(|p| p.user.clone()), a.nota_antes.clone())
        });
        assert_eq!(
            origem,
            Some(origem_de(None, "mysql://ana@127.0.0.1:3399/outra")),
            "a origem é a do resultado da amostra"
        );
        let prompt = prompt.expect("a prévia tem o pedido");
        assert!(
            prompt.contains("VALOR-B-2222") && !prompt.contains("VALOR-A-1111"),
            "as linhas são as do resultado novo"
        );
        assert_eq!(antes.to_string(), "Serão enviadas 1 de 1 linhas");
    }

    #[gpui_kit::test]
    fn previa_de_a_envia_com_a_permissao_e_a_origem_de_a(cx: &mut TestAppContext) {
        let Some(casa) = em_casa_temporaria("previa_de_a_envia_com_a_permissao_e_a_origem_de_a") else {
            return;
        };
        prepara_casa(&casa, true);
        let (url, recebido) = servidor_que_grava("");
        liga_ia_em(cx, &url);
        let (handle, tab) = aba(cx, "SELECT 1");
        // a prévia de A: montada com A na tela, A tem permissão
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                mostra_resultado(
                    t,
                    window,
                    cx,
                    Some("local"),
                    "mysql://root:senha-sintetica@127.0.0.1:3398/demo",
                    "VALOR-A-1111",
                );
                abre_campo_pergunta(t, window, cx, "Resuma");
                t.pedido_pergunta(Start::Preview, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(
            cx.read(|cx| matches!(tab.read(cx).assist.as_ref().map(|a| &a.stage), Some(Stage::Pronto))),
            "a prévia de A está pronta"
        );
        // chega o B (outra conexão, sem permissão) e a prévia de A segue na tela
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                mostra_resultado(t, window, cx, None, "mysql://ana@127.0.0.1:3399/outra", "VALOR-B-2222");
                t.enviar_assist(cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        // o envio é decidido por A: a permissão de A vale e as linhas que saem são as de A
        let corpo = recebido.recv_timeout(Duration::from_secs(5)).expect("o servidor recebe o envio de A");
        let corpo = String::from_utf8_lossy(&corpo).into_owned();
        assert!(corpo.contains("VALOR-A-1111") && !corpo.contains("VALOR-B-2222"), "saem só as linhas de A");
    }

    #[gpui_kit::test]
    fn resultado_de_250_linhas_manda_200_e_diz_o_motivo(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                t.begin_execution(&crate::tab::params::Prepared::plain("SELECT 1".into()), cx);
                let rows = (0..250).map(|i| vec![Some(i.to_string().into())].into_boxed_slice()).collect();
                let set =
                    mygui_db::ResultSet { columns: vec!["n".into()], numeric: vec![true], rows, ..Default::default() };
                t.show_result_for_test(set, window, cx);
                // a amostra que o "Perguntar" usa, pela grade de verdade
                let amostra = match &t.output {
                    Output::Grid(g) => g.table.read(cx).delegate().ask_sample(),
                    _ => Err("sem grade".into()),
                };
                let pedido = ask_result("Quantas?", &amostra.expect("resultado em grade")).unwrap();
                assert_eq!(pedido.nota_antes(), "Serão enviadas 200 de 250 linhas (limite de 200 linhas)");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn pergunta_copia_a_resposta_e_nao_tem_aplicar(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        let resposta = "Há 2 valores fora do padrão.\n\n```sql\nSELECT 2\n```";
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, _| {
                let mut a = pedido(Stage::Concluido, "SELECT 1", 0..0, Arc::new(Cancel::new()), resposta);
                a.kind = Kind::Perguntar;
                t.assist = Some(a);
            });
            window.render_frame(cx);
            assert!(window.try_find("ai-copy").is_some(), "Perguntar: Copiar");
            assert!(window.try_find("ai-apply").is_none(), "Perguntar não tem Aplicar, mesmo com SQL na resposta");
            window.click("ai-copy", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let copiado = cx.read(|cx| cx.read_from_clipboard()).and_then(|item| item.text());
        assert_eq!(copiado.as_deref(), Some(resposta), "Copiar leva a resposta inteira");
        // controle: "Gerar" com SQL na resposta tem Aplicar, senão a ausência acima não provaria nada
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, _| {
                t.assist = Some(pedido(Stage::Concluido, "SELECT 1", 0..0, Arc::new(Cancel::new()), resposta))
            });
            window.render_frame(cx);
            assert!(window.try_find("ai-apply").is_some(), "Gerar com SQL: Aplicar (controle)");
        })
        .unwrap();
    }

    #[test]
    fn nota_segue_o_estagio_do_envio() {
        let antes = "Serão enviadas 1 de 1 linhas";
        let depois = "Linhas enviadas: 1 de 1";
        let casos = [
            (Stage::Montando, ""),
            (Stage::Pronto, antes),
            (Stage::Permissao, antes),
            (Stage::Enviando, depois),
            (Stage::Concluido, depois),
            (Stage::Falhou("falhou".into()), ""),
        ];
        for (i, (stage, esperado)) in casos.into_iter().enumerate() {
            let mut a = pedido(stage, "", 0..0, Arc::new(Cancel::new()), "");
            a.nota_antes = antes.into();
            a.nota_depois = depois.into();
            assert_eq!(a.nota().to_string(), esperado, "estágio {i}");
        }
    }

    #[gpui_kit::test]
    fn resultado_guarda_a_conexao_do_inicio_da_execucao(cx: &mut TestAppContext) {
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                // a consulta começa com `local` (porta 1); no meio, a aba passa a `outra` (porta 2) e o runner
                // é trocado. O resultado tem de guardar a conexão que executou, não a atual. Portas que recusam.
                let a = cx.new(|cx| {
                    Connection::new(
                        ConnInfo::from_url("mysql://root@127.0.0.1:1/demo").unwrap(),
                        Some("local".into()),
                        cx,
                    )
                });
                let b = cx.new(|cx| {
                    Connection::new(
                        ConnInfo::from_url("mysql://ana@127.0.0.1:2/outra").unwrap(),
                        Some("outra".into()),
                        cx,
                    )
                });
                t.set_connection(a, cx);
                t.begin_execution(&crate::tab::params::Prepared::plain("SELECT 1".into()), cx);
                t.set_connection(b.clone(), cx);
                t.runner = Tab::runner_for(b.read(cx), None);
                let set = mygui_db::ResultSet {
                    columns: vec!["valor".into()],
                    numeric: vec![false],
                    rows: vec![vec![Some("1".into())].into_boxed_slice()],
                    ..Default::default()
                };
                t.show_result_for_test(set, window, cx);
                match &t.output {
                    Output::Grid(g) => {
                        assert_eq!(g.origin_alias.as_deref(), Some("local"), "o alias de quem executou");
                        assert_eq!(g.origin.port, 1, "a conexão de quem executou, não a da aba depois");
                    }
                    _ => panic!("o resultado está na grade"),
                }
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn botao_perguntar_e_o_comando_da_paleta_seguem_a_ia_e_a_grade(cx: &mut TestAppContext) {
        // (IA ligada, resultado em grade, aparece): o botão e o comando da paleta têm a mesma regra
        for (ia, com_grade, esperado) in
            [(false, false, false), (false, true, false), (true, false, false), (true, true, true)]
        {
            if ia {
                liga_ia(cx);
            } else {
                cx.update(|cx| cx.set_global(AiRuntime { ui: None, ui_session_override: true, ..Default::default() }));
            }
            let (handle, tab) = aba(cx, "SELECT 1");
            cx.update_window(handle, |_, window, cx| {
                tab.update(cx, |t, cx| {
                    if com_grade {
                        mostra_resultado(t, window, cx, Some("local"), "mysql://root@127.0.0.1:3398/demo", "VALOR-1");
                    }
                });
                window.render_frame(cx);
                let botao = window.try_find("ask").is_some();
                let paleta = tab.read(cx).can_perguntar(cx);
                assert_eq!((botao, paleta), (esperado, esperado), "IA {ia}, grade {com_grade}: botão e paleta");
            })
            .unwrap();
        }
    }

    #[test]
    fn remover_tira_a_permissao_salva_e_a_de_sessao_e_a_proxima_pergunta_pede_de_novo() {
        let (state, rc) =
            arquivos("remover", r#"{"ai":{"result_grants":[{"alias":"local","owner":"root@127.0.0.1:3398"}]}}"#);
        let salva = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398"),
            state: Some(state.clone()),
            myclirc: Some(rc.clone()),
        };
        let de_sessao = Gate {
            origin: origem_de(None, "mysql://ana@127.0.0.1:3398"),
            state: Some(state.clone()),
            myclirc: Some(rc.clone()),
        };
        let mut sessao: HashSet<String> = HashSet::from(["ana@127.0.0.1:3398".to_string()]);
        assert_eq!(acesso_liberado(&salva, &sessao), Ok(Acesso::Permitida));
        assert_eq!(acesso_liberado(&de_sessao, &sessao), Ok(Acesso::Permitida));
        // "Remover" nas Configurações: a linha salva e a linha desta sessão
        tirar_permissao(&mut sessao, Some(&state), Some("local"), "root@127.0.0.1:3398").unwrap();
        tirar_permissao(&mut sessao, Some(&state), None, "ana@127.0.0.1:3398").unwrap();
        assert!(ai_grant::grants(&state_file::load(&state)).is_empty(), "sai do state.json");
        assert!(sessao.is_empty(), "sai da sessão");
        assert_eq!(acesso_liberado(&salva, &sessao), Ok(Acesso::Pedir), "a próxima pergunta pede de novo");
        assert_eq!(acesso_liberado(&de_sessao, &sessao), Ok(Acesso::Pedir), "a próxima pergunta pede de novo");
    }

    #[test]
    fn remover_com_tunel_tira_so_o_caminho_do_tunel() {
        // o mesmo alias `local` com duas permissões: a direta e a do túnel `bastion-a` (dado sintético)
        let (state, rc) = arquivos(
            "remover-tunel",
            r#"{"ai":{"result_grants":[{"alias":"local","owner":"root@127.0.0.1:3398"},{"alias":"local","owner":"root@127.0.0.1:3398 via bastion-a"}]}}"#,
        );
        // o `~/.myclirc` com `local` direto (`rc`) e com `local` pelo túnel (`rc_via`): o alias é o mesmo
        let rc_via = state.with_file_name("myclirc-via");
        std::fs::write(&rc_via, "[alias_dsn]\nlocal = mysql://root:segredo@127.0.0.1:3398/demo?ssh_host=bastion-a\n")
            .unwrap();
        let direta = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398"),
            state: Some(state.clone()),
            myclirc: Some(rc.clone()),
        };
        let via_a = Gate {
            origin: origem_de(Some("local"), "mysql://root@127.0.0.1:3398/demo?ssh_host=bastion-a"),
            state: Some(state.clone()),
            myclirc: Some(rc_via.clone()),
        };
        let mut sessao = HashSet::new();
        assert_eq!(acesso_liberado(&direta, &sessao), Ok(Acesso::Permitida));
        assert_eq!(acesso_liberado(&via_a, &sessao), Ok(Acesso::Permitida));
        // "Remover" na linha do túnel: sai só ela do state.json, e a direta continua
        tirar_permissao(&mut sessao, Some(&state), Some("local"), "root@127.0.0.1:3398 via bastion-a").unwrap();
        let donos: Vec<String> = ai_grant::grants(&state_file::load(&state)).into_iter().map(|g| g.owner).collect();
        assert_eq!(donos, vec!["root@127.0.0.1:3398".to_string()], "só a direta fica no state.json");
        assert_eq!(acesso_liberado(&via_a, &sessao), Ok(Acesso::Pedir), "o túnel pede de novo");
        assert_eq!(acesso_liberado(&direta, &sessao), Ok(Acesso::Permitida), "a direta segue");

        // sessão, sem alias: "Remover" da linha do túnel tira só ela, e a direta desta sessão continua
        let sem_alias_direta = Gate {
            origin: origem_de(None, "mysql://ana@127.0.0.1:3398"),
            state: Some(state.clone()),
            myclirc: Some(rc.clone()),
        };
        let sem_alias_via = Gate {
            origin: origem_de(None, "mysql://ana@127.0.0.1:3398/x?ssh_host=bastion-a"),
            state: Some(state.clone()),
            myclirc: Some(rc.clone()),
        };
        let mut sessao =
            HashSet::from(["ana@127.0.0.1:3398".to_string(), "ana@127.0.0.1:3398 via bastion-a".to_string()]);
        assert_eq!(acesso_liberado(&sem_alias_via, &sessao), Ok(Acesso::Permitida));
        tirar_permissao(&mut sessao, Some(&state), None, "ana@127.0.0.1:3398 via bastion-a").unwrap();
        assert_eq!(acesso_liberado(&sem_alias_via, &sessao), Ok(Acesso::Pedir), "o túnel pede de novo");
        assert_eq!(acesso_liberado(&sem_alias_direta, &sessao), Ok(Acesso::Permitida), "a direta segue");
    }

    #[gpui_kit::test]
    fn pergunta_nao_grava_a_pergunta_a_linha_nem_a_resposta_em_arquivo(cx: &mut TestAppContext) {
        let Some(casa) = em_casa_temporaria("pergunta_nao_grava_a_pergunta_a_linha_nem_a_resposta_em_arquivo") else {
            return;
        };
        prepara_casa(&casa, true);
        let (url, recebido) = servidor_que_grava(RESPOSTA_SSE);
        liga_ia_em(cx, &url);
        let (handle, tab) = aba(cx, "SELECT 1");
        cx.update_window(handle, |_, window, cx| {
            tab.update(cx, |t, cx| {
                mostra_resultado(
                    t,
                    window,
                    cx,
                    Some("local"),
                    "mysql://root:senha-sintetica@127.0.0.1:3398/demo",
                    LINHA_SENTINELA,
                );
                abre_campo_pergunta(t, window, cx, PERGUNTA_SENTINELA);
                t.pedido_pergunta(Start::Send, window, cx);
            });
        })
        .unwrap();
        espera_pedido(cx, &tab);
        let (concluido, texto, depois) = cx.read(|cx| {
            let a = tab.read(cx).assist.as_ref().expect("o pedido está na tela");
            (matches!(a.stage, Stage::Concluido), a.full_text(), a.nota_depois.clone())
        });
        assert!(concluido && texto.contains(RESPOSTA_SENTINELA), "a resposta chegou à tela: {texto:?}");
        assert_eq!(depois.to_string(), "Linhas enviadas: 1 de 1", "depois do envio, a nota diz que foi enviado");
        // o envio levou a pergunta e a linha (controle de que o fluxo rodou de verdade)
        let enviado = recebido.recv_timeout(Duration::from_secs(5)).expect("o servidor recebeu o envio");
        let enviado = String::from_utf8_lossy(&enviado).into_owned();
        assert!(
            enviado.contains(PERGUNTA_SENTINELA) && enviado.contains(LINHA_SENTINELA),
            "o envio leva a pergunta e a linha"
        );
        // a busca acha um texto gravado de propósito na casa (senão a ausência abaixo não provaria nada)
        let log = casa.join(".cache").join("my-gui").join("v2.log");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, "linha de controle CONTROLE-SENTINELA-3150\n").unwrap();
        assert_eq!(achados_em(&casa, &["CONTROLE-SENTINELA-3150"]).len(), 1, "a busca acha o controle");
        // nem a pergunta, nem a linha, nem a resposta estão em nenhum arquivo da casa (state.json, log, ~/.myclirc)
        let vazou = achados_em(&casa, &[PERGUNTA_SENTINELA, LINHA_SENTINELA, RESPOSTA_SENTINELA]);
        assert!(vazou.is_empty(), "texto da pergunta, da linha ou da resposta gravado em arquivo: {vazou:?}");
    }
}
