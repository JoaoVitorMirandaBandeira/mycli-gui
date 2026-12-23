//! Instância única (#76): a primeira execução vira a janela principal e escuta um canal local; as seguintes
//! entregam o pedido (focar a janela e, com alias, abrir uma aba nele) e saem. O protocolo, os tetos e os prazos
//! são os mesmos nos dois transportes: `unix` (socket Unix `0600`) e `tcp` (Windows: TCP em `127.0.0.1`, com
//! segredo num arquivo privado e prova antes de qualquer pedido). Sem dependências além do `std` e dos crates que
//! o app já usa; uma execução que encontra um canal sem ninguém (processo que morreu) o assume.
//!
//! O protocolo é uma linha: `focus`, `open <alias>` ou `open-sql <json>`, respondida com `ok` (ou
//! `erro`, quando não entende o pedido; no `open-sql`, `erro <motivo>` se a janela recusar). O
//! `open-sql` leva alias, banco e SQL num JSON de uma linha só, para o SQL poder ter quebras de
//! linha e aspas (#41); a janela abre uma aba com o texto, sem executar. O canal só confirma o
//! `open-sql` depois de a janela dizer o resultado real, com teto de espera; pedido que estourou o
//! teto não abre a aba depois. A senha salva da conexão não passa por aqui. Quem só entrega um pedido
//! (o servidor MCP) usa [`deliver`], que não cria, não apaga nem assume o canal.
#[cfg(any(windows, test))]
pub mod tcp;
#[cfg(unix)]
mod unix;

#[cfg(windows)]
pub use tcp::{Claim, Guard, Primary, claim, default_socket_path, deliver};
#[cfg(unix)]
pub use unix::{Claim, Guard, Primary, claim, default_socket_path, deliver};

use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::mcp::MAX_OPEN_SQL;

/// Quanto o cliente espera o `ok` da janela existente antes de desistir e abrir a sua.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(1);
/// Quanto o servidor MCP espera a confirmação do `open-sql` (maior que [`OPEN_SQL_WAIT`]).
pub const OPEN_SQL_TIMEOUT: Duration = Duration::from_secs(5);
/// Teto para a janela abrir a aba do `open-sql` antes de o canal desistir e responder `erro`.
pub const OPEN_SQL_WAIT: Duration = Duration::from_secs(2);
/// Teto de um alias ou de um banco no protocolo, em bytes (o mesmo de `Request::open`).
const MAX_NAME: usize = 256;
/// A maior linha aceita. No pior caso o JSON escapa cada byte do SQL como `\u00XX` (6 bytes), e
/// ainda cabem o alias, o banco, as chaves e o `\n` final.
const MAX_LINE: u64 = (6 * (MAX_OPEN_SQL + 2 * MAX_NAME) + 128) as u64;
const OPEN_SQL: &str = "open-sql ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Focus,
    Open(String),
    /// Abre uma aba nova na conexão, com o SQL no editor, sem executá-lo (#41).
    OpenSql {
        alias: String,
        database: Option<String>,
        sql: String,
    },
}

impl Request {
    /// Pedido de abrir o alias; um nome que não cabe numa linha vira só "focar".
    pub fn open(alias: &str) -> Self {
        if nome_valido(alias) { Request::Open(alias.to_string()) } else { Request::Focus }
    }

    pub fn encode(&self) -> String {
        match self {
            Request::Focus => "focus\n".into(),
            Request::Open(alias) => format!("open {alias}\n"),
            // o `Value` nunca tem quebra de linha: o JSON escapa `\n` e as aspas
            Request::OpenSql { alias, database, sql } => {
                format!("{OPEN_SQL}{}\n", json!({ "alias": alias, "database": database, "sql": sql }))
            }
        }
    }

    pub fn decode(line: &str) -> Option<Self> {
        if let Some(json) = line.strip_prefix(OPEN_SQL) {
            // o JSON vem numa linha só, terminada por `\n`: sem ele, a linha chegou cortada
            return open_sql(json.strip_suffix('\n')?);
        }
        let line = line.trim_end_matches(['\n', '\r']);
        if line == "focus" {
            return Some(Request::Focus);
        }
        let alias = line.strip_prefix("open ")?;
        nome_valido(alias).then(|| Request::Open(alias.to_string()))
    }
}

/// Um alias ou banco que cabe numa linha: não vazio, até `MAX_NAME` bytes e sem caractere de controle.
fn nome_valido(nome: &str) -> bool {
    !nome.is_empty() && nome.len() <= MAX_NAME && !nome.chars().any(char::is_control)
}

/// O JSON de um `open-sql`: alias e SQL são obrigatórios, banco é opcional; cada um dentro do teto.
fn open_sql(json: &str) -> Option<Request> {
    let v: Value = serde_json::from_str(json).ok()?;
    let alias = v.get("alias")?.as_str()?;
    let database = match v.get("database") {
        None | Some(Value::Null) => None,
        Some(db) => Some(db.as_str()?),
    };
    let sql = v.get("sql")?.as_str()?;
    let cabe = nome_valido(alias) && database.is_none_or(nome_valido) && sql.len() <= MAX_OPEN_SQL;
    cabe.then(|| Request::OpenSql {
        alias: alias.to_string(),
        database: database.map(str::to_string),
        sql: sql.to_string(),
    })
}

/// Uma conexão do canal: o socket Unix ou o TCP local. O protocolo é o mesmo; o transporte só diz como
/// definir os prazos de leitura e de escrita.
pub(super) trait Conexao: Read + Write {
    /// Prazo de cada leitura, a partir de agora.
    fn prazo_leitura(&self, prazo: Duration) -> io::Result<()>;
    /// Prazo de cada escrita, a partir de agora.
    fn prazo_escrita(&self, prazo: Duration) -> io::Result<()>;
}

/// Por que [`deliver`] não entregou o pedido.
#[derive(Debug, thiserror::Error)]
pub enum DeliverError {
    /// Ninguém escuta o canal: o my-gui não está aberto.
    #[error("o my-gui não está aberto")]
    NoWindow,
    /// A janela respondeu `erro`: não entende o pedido (versão antiga, ou um campo recusado).
    #[error("a janela aberta não entendeu o pedido")]
    Refused,
    /// A janela respondeu `erro <motivo>`: recusou abrir a aba, ou desistiu por tempo.
    #[error("a janela recusou o pedido: {0}")]
    Denied(String),
    /// A janela fechou a conexão antes de responder.
    #[error("a janela fechou antes de responder")]
    Closed,
    /// Falha de E/S depois de conectar (timeout, ou a conexão caiu sem resposta).
    #[error("a janela aberta não respondeu: {0}")]
    Io(#[source] io::Error),
}

/// O estado de um `open-sql` na fila da janela: o canal só confirma depois que ela diz o
/// resultado, e um pedido já estourado no teto não pode virar aba depois.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    Waiting,
    Applying,
    Abandoned,
}

/// Um pedido que a thread do canal entrega à janela. Nos verbos antigos (`focus`, `open`), a
/// janela não responde: o canal já devolve `ok`. No `open-sql`, ela chama [`Delivery::begin`]
/// antes de aplicar e depois [`Delivery::accept`] ou [`Delivery::reject`].
pub struct Delivery {
    request: Request,
    reply: Option<SyncSender<Result<(), String>>>,
    gate: Arc<Mutex<Gate>>,
    deadline: Instant,
}

impl Delivery {
    fn new(request: Request, reply: Option<SyncSender<Result<(), String>>>, deadline: Instant) -> Self {
        Delivery { request, reply, gate: Arc::new(Mutex::new(Gate::Waiting)), deadline }
    }

    pub fn request(&self) -> &Request {
        &self.request
    }

    /// Reserva o pedido para abrir a aba; `false` se o cliente desistiu no teto ou a janela já o
    /// abandonou. Nesse caso a janela não pode aplicar o pedido.
    pub fn begin(&self) -> bool {
        let mut gate = lock_gate(&self.gate);
        if *gate == Gate::Waiting && Instant::now() <= self.deadline {
            *gate = Gate::Applying;
            true
        } else {
            false
        }
    }

    /// Confirma que a aba foi aberta.
    pub fn accept(self) {
        self.finish(Ok(()));
    }

    /// Recusa o pedido, com o motivo que volta ao MCP.
    pub fn reject(self, motivo: impl Into<String>) {
        self.finish(Err(motivo.into()));
    }

    fn finish(self, result: Result<(), String>) {
        if let Some(reply) = self.reply {
            _ = reply.send(result);
        }
    }
}

fn lock_gate(gate: &Mutex<Gate>) -> MutexGuard<'_, Gate> {
    gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Quanto esperar o resultado do `open-sql` (parametrizado para testes).
fn wait_result(rx: &mpsc::Receiver<Result<(), String>>, gate: &Mutex<Gate>, wait: Duration) -> Result<(), String> {
    match rx.recv_timeout(wait) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => {
            Err("a janela do my-gui fechou antes de abrir a aba. Nada foi aberto nem executado.".into())
        }
        Err(RecvTimeoutError::Timeout) => {
            let mut state = lock_gate(gate);
            if *state == Gate::Waiting {
                *state = Gate::Abandoned;
                return Err(format!(
                    "a janela do my-gui não abriu a aba em {} s (pedido cancelado). Nada foi aberto nem executado.",
                    wait.as_secs()
                ));
            }
            drop(state);
            // a janela já tinha começado a aplicar antes do teto: espera o resultado real, ainda com
            // limite para nenhuma thread ficar presa a uma janela travada
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(result) => result,
                Err(RecvTimeoutError::Disconnected) => {
                    Err("a janela do my-gui fechou antes de abrir a aba. Nada foi aberto nem executado.".into())
                }
                Err(RecvTimeoutError::Timeout) => {
                    Err("a janela do my-gui não respondeu depois de começar a abrir a aba.".into())
                }
            }
        }
    }
}

/// Lê uma linha do cliente e devolve o pedido decodificado (ou `None`, se inválida/truncada).
fn ler_pedido<S: Conexao>(stream: &mut S) -> io::Result<Option<Request>> {
    stream.prazo_leitura(Duration::from_millis(500))?;
    stream.prazo_escrita(Duration::from_millis(500))?;
    // bytes e não `String`: um corte no meio de um caractere não pode impedir a resposta `erro`
    let mut line = Vec::new();
    let read = BufReader::new((&mut *stream).take(MAX_LINE)).read_until(b'\n', &mut line);
    Ok(read.ok().and_then(|_| std::str::from_utf8(&line).ok()).and_then(Request::decode))
}

/// Manda o pedido e devolve a resposta, sem o `\n`. Se a escrita falha mas a janela já respondeu,
/// vale a resposta: uma janela antiga responde `erro` e fecha com dados ainda não lidos, e um SQL
/// grande faz o envio falhar antes da leitura.
pub(super) fn trocar<S: Conexao>(mut stream: S, request: &Request, timeout: Duration) -> io::Result<String> {
    stream.prazo_escrita(timeout)?;
    stream.prazo_leitura(timeout)?;
    let written = stream.write_all(request.encode().as_bytes());
    let mut reply = String::new();
    let read = BufReader::new(&mut stream).read_line(&mut reply);
    match (written, read) {
        (_, Ok(n)) if n > 0 => Ok(reply.trim_end().to_string()),
        (Err(e), _) | (Ok(()), Err(e)) => Err(e),
        (Ok(()), Ok(_)) => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

/// Entrega o pedido e confirma só o `ok` (quem usa é a posse do canal, nos verbos antigos).
pub(super) fn enviar<S: Conexao>(stream: S, request: &Request, timeout: Duration) -> io::Result<()> {
    let reply = trocar(stream, request, timeout)?;
    if reply == "ok" {
        Ok(())
    } else {
        Err(io::Error::other(format!("resposta inesperada da janela aberta: {reply:?}")))
    }
}

/// A resposta da janela, já lida, como resultado da entrega.
pub(super) fn resultado_da_janela(reply: &str) -> Result<(), DeliverError> {
    match reply {
        "ok" => Ok(()),
        "erro" => Err(DeliverError::Refused),
        // a janela escreve uma linha só: qualquer resto depois de `erro ` é o motivo
        other => match other.strip_prefix("erro ") {
            Some(motivo) => Err(DeliverError::Denied(motivo.to_string())),
            None => Err(DeliverError::Refused),
        },
    }
}

/// Erro de E/S de uma troca: conexão fechada sem resposta vira `Closed`; o resto, `Io`.
pub(super) fn erro_da_troca(e: io::Error) -> DeliverError {
    if e.kind() == io::ErrorKind::UnexpectedEof { DeliverError::Closed } else { DeliverError::Io(e) }
}

/// Thread que aceita conexões e as atende uma de cada vez. `fechou` diz se a janela já saiu: só então
/// a thread para, depois de um erro de atendimento.
pub(super) fn thread_de_escuta<S: Send + 'static>(
    mut aceitar: impl FnMut() -> io::Result<S> + Send + 'static,
    mut atender: impl FnMut(S) -> io::Result<()> + Send + 'static,
    mut fechou: impl FnMut() -> bool + Send + 'static,
) {
    let spawned = std::thread::Builder::new().name("my-gui-instancia".into()).spawn(move || {
        loop {
            let Ok(conexao) = aceitar() else { continue };
            if atender(conexao).is_err() && fechou() {
                break;
            }
        }
    });
    if let Err(e) = spawned {
        crate::logfile::warn(&format!("instância única sem thread de escuta: {e}"));
    }
}

/// Atende um pedido do verbo antigo (`focus`, `open`): entrega à janela e responde `ok`.
pub(super) fn atender_antigo<S: Conexao>(mut stream: S, tx: &async_channel::Sender<Request>) -> io::Result<()> {
    match ler_pedido(&mut stream)? {
        Some(request) => {
            tx.send_blocking(request).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
            stream.write_all(b"ok\n")
        }
        None => stream.write_all(b"erro\n"),
    }
}

/// Atende um pedido que a janela responde: o `open-sql` espera a janela (até `wait`) e só então responde.
pub(super) fn atender_entregas<S: Conexao>(
    mut stream: S,
    tx: &async_channel::Sender<Delivery>,
    wait: Duration,
) -> io::Result<()> {
    let Some(request) = ler_pedido(&mut stream)? else {
        return stream.write_all(b"erro\n");
    };
    if !matches!(request, Request::OpenSql { .. }) {
        let delivery = Delivery::new(request, None, Instant::now() + wait);
        tx.send_blocking(delivery).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        return stream.write_all(b"ok\n");
    }
    let (reply, rx) = mpsc::sync_channel(1);
    let deadline = Instant::now() + wait;
    let delivery = Delivery::new(request, Some(reply), deadline);
    let gate = Arc::clone(&delivery.gate);
    if let Err(e) = tx.send_blocking(delivery) {
        // janela fechou entre a leitura e a entrega: devolve o motivo real em vez de `ok`
        drop(e.0);
        return escrever_resposta(
            &mut stream,
            Err("a janela do my-gui fechou antes de abrir a aba. Nada foi aberto nem executado.".into()),
        );
    }
    let result = wait_result(&rx, &gate, wait);
    escrever_resposta(&mut stream, result)
}

fn escrever_resposta<S: Write>(stream: &mut S, result: Result<(), String>) -> io::Result<()> {
    match result {
        Ok(()) => stream.write_all(b"ok\n"),
        Err(motivo) => {
            // uma linha só no protocolo: motivo com quebra de linha viraria lixo para o cliente
            let motivo: String = motivo.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            writeln!(stream, "erro {}", motivo.trim())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql_request(sql: &str) -> Request {
        Request::OpenSql { alias: "local".into(), database: Some("demo".into()), sql: sql.into() }
    }

    #[test]
    fn request_round_trip() {
        for r in [
            Request::Focus,
            Request::Open("prod".into()),
            Request::Open("com espaço".into()),
            Request::OpenSql { alias: "prod".into(), database: None, sql: "SELECT 1".into() },
            sql_request("SELECT 'a\"b'\n-- 'ação' \u{1}\t\\\nFROM t"),
        ] {
            assert_eq!(Request::decode(&r.encode()), Some(r));
        }
        assert_eq!(Request::decode("open \n"), None);
        assert_eq!(Request::decode("lixo\n"), None);
    }

    #[test]
    fn open_sql_e_uma_linha_so() {
        let line = sql_request("SELECT 1;\n\r\nDELETE FROM t").encode();
        assert_eq!(line.matches('\n').count(), 1, "{line:?}");
        assert!(line.starts_with("open-sql {"), "{line}");
        // a versão antiga lê `open ` e nada mais: o verbo novo não pode começar assim
        assert!(!line.starts_with("open "));
    }

    #[test]
    fn open_sql_no_pior_caso_cabe_no_teto_da_linha() {
        // cada byte vira `\u0001` (6 bytes) no JSON: o pior caso do teto de SQL
        let sql = "\u{1}".repeat(MAX_OPEN_SQL);
        let pedido = Request::OpenSql { alias: "a".repeat(MAX_NAME), database: Some("b".repeat(MAX_NAME)), sql };
        let line = pedido.encode();
        assert!(line.len() as u64 <= MAX_LINE, "{} > {MAX_LINE}", line.len());
        assert_eq!(Request::decode(&line), Some(pedido));
    }

    #[test]
    fn open_sql_acima_do_teto_ou_invalido_nao_decodifica() {
        assert_eq!(Request::decode(&sql_request(&"x".repeat(MAX_OPEN_SQL + 1)).encode()), None);
        let longo = Request::OpenSql { alias: "a".repeat(MAX_NAME + 1), database: None, sql: "x".into() };
        assert_eq!(Request::decode(&longo.encode()), None);
        for linha in [
            "open-sql {\"alias\":\"\",\"sql\":\"x\"}\n",
            "open-sql {\"alias\":\"a\"}\n",
            "open-sql {\"alias\":\"a\",\"sql\":\"x\"}",
            "open-sql {\"alias\":\"a\\nb\",\"sql\":\"x\"}\n",
            "open-sql {\"alias\":\"a\",\"database\":3,\"sql\":\"x\"}\n",
            "open-sql nao-e-json\n",
        ] {
            assert_eq!(Request::decode(linha), None, "{linha:?}");
        }
    }

    #[test]
    fn linha_truncada_nao_decodifica() {
        let line = sql_request("SELECT 'ação'").encode();
        assert_eq!(Request::decode(&line[..line.len() - 1]), None, "sem o \\n final");
        assert_eq!(Request::decode(&line[..line.len() / 2]), None, "JSON cortado");
    }

    #[test]
    fn unsafe_aliases_become_focus() {
        assert_eq!(Request::open("a\nb"), Request::Focus);
        assert_eq!(Request::open(""), Request::Focus);
        assert_eq!(Request::open(&"x".repeat(300)), Request::Focus);
    }
}
