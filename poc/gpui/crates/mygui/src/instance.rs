//! Instância única (#76): a primeira execução escuta num socket Unix; as seguintes entregam o
//! pedido (focar a janela e, com alias, abrir uma aba nele) e saem. Sem dependências além do
//! `std`, `serde_json` e `thiserror` (já usados no app): o próprio socket é o lock, e uma execução que encontra
//! um arquivo de socket sem ninguém escutando (processo que morreu) o apaga e assume.
//!
//! O protocolo é uma linha: `focus`, `open <alias>` ou `open-sql <json>`, respondida com `ok` (ou
//! `erro`, quando não entende o pedido). O `open-sql` leva alias, banco e SQL num JSON de uma linha
//! só, para o SQL poder ter quebras de linha e aspas (#41); a janela abre uma aba com o texto, sem
//! executar. A senha salva da conexão não passa por aqui, e o socket é privado (`0600`). Quem só
//! entrega um pedido (o servidor MCP) usa [`deliver`], que não cria, não apaga nem assume o socket.
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::mcp::MAX_OPEN_SQL;

/// Quanto o cliente espera o `ok` da janela existente antes de desistir e abrir a sua.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(1);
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

/// Onde fica o socket: `$XDG_RUNTIME_DIR/my-gui.sock` (pasta privada do usuário) ou, sem ela,
/// `~/.cache/my-gui/v2.sock`.
pub fn default_socket_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir()) {
        return Some(dir.join("my-gui.sock"));
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    let dir = Path::new(&home).join(".cache").join("my-gui");
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).ok()?;
    }
    Some(dir.join("v2.sock"))
}

pub enum Claim {
    /// Esta execução é a janela principal: chame [`Primary::serve`].
    Primary(Primary),
    /// Havia uma janela aberta e ela recebeu o pedido.
    Forwarded,
}

pub struct Primary {
    listener: UnixListener,
    path: PathBuf,
    ino: u64,
}

/// Apaga o arquivo do socket ao sair, se ainda for o desta execução.
pub struct Guard {
    path: PathBuf,
    ino: u64,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if std::fs::metadata(&self.path).is_ok_and(|m| m.ino() == self.ino) {
            _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Por que [`deliver`] não entregou o pedido.
#[derive(Debug, thiserror::Error)]
pub enum DeliverError {
    /// Ninguém escuta o socket: o my-gui não está aberto.
    #[error("o my-gui não está aberto")]
    NoWindow,
    /// A janela respondeu `erro`: não entende o pedido (versão antiga, ou um campo recusado).
    #[error("a janela aberta não entendeu o pedido")]
    Refused,
    /// Falha de E/S depois de conectar (timeout, ou a conexão caiu sem resposta).
    #[error("a janela aberta não respondeu: {0}")]
    Io(#[source] io::Error),
}

/// Tenta entregar `request` à janela que já escuta em `path`; senão passa a ser a principal.
/// Com `takeover` (reabrir depois de atualizar), não entrega nada: assume o socket.
pub fn claim(path: &Path, request: &Request, takeover: bool, timeout: Duration) -> io::Result<Claim> {
    for _ in 0..3 {
        if !takeover {
            match UnixStream::connect(path) {
                Ok(stream) => {
                    send(stream, request, timeout)?;
                    return Ok(Claim::Forwarded);
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {}
                Err(e) => return Err(e),
            }
        }
        // sem ninguém escutando (ou assumindo de propósito): limpa e tenta ser a principal
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        match UnixListener::bind(path) {
            Ok(listener) => {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
                let ino = std::fs::metadata(path)?.ino();
                return Ok(Claim::Primary(Primary { listener, path: path.to_path_buf(), ino }));
            }
            // outra execução chegou primeiro: volta a tentar entregar a ela
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AddrInUse, "o socket da instância única não ficou livre"))
}

/// Entrega `request` à janela que escuta em `path`, sem nunca virar a principal: não cria, não
/// apaga e não assume o socket. Quem chama (o servidor MCP) nunca inicia o app por causa disso.
pub fn deliver(path: &Path, request: &Request, timeout: Duration) -> Result<(), DeliverError> {
    let stream = match UnixStream::connect(path) {
        Ok(stream) => stream,
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
            return Err(DeliverError::NoWindow);
        }
        Err(e) => return Err(DeliverError::Io(e)),
    };
    match exchange(stream, request, timeout).map_err(DeliverError::Io)?.as_str() {
        "ok" => Ok(()),
        _ => Err(DeliverError::Refused),
    }
}

/// Manda o pedido e devolve a resposta, sem o `\n`. Se a escrita falha mas a janela já respondeu,
/// vale a resposta: uma janela antiga responde `erro` e fecha com dados ainda não lidos, e um SQL
/// grande faz o envio falhar antes da leitura.
fn exchange(stream: UnixStream, request: &Request, timeout: Duration) -> io::Result<String> {
    stream.set_write_timeout(Some(timeout))?;
    stream.set_read_timeout(Some(timeout))?;
    let written = (&stream).write_all(request.encode().as_bytes());
    let mut reply = String::new();
    let read = BufReader::new(&stream).read_line(&mut reply);
    match (written, read) {
        (_, Ok(n)) if n > 0 => Ok(reply.trim_end().to_string()),
        (Err(e), _) | (Ok(()), Err(e)) => Err(e),
        (Ok(()), Ok(_)) => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

fn send(stream: UnixStream, request: &Request, timeout: Duration) -> io::Result<()> {
    let reply = exchange(stream, request, timeout)?;
    if reply == "ok" {
        Ok(())
    } else {
        Err(io::Error::other(format!("resposta inesperada da janela aberta: {reply:?}")))
    }
}

impl Primary {
    /// Atende os pedidos numa thread própria e os entrega em `tx`. Segure o [`Guard`] até sair.
    pub fn serve(self, tx: async_channel::Sender<Request>) -> Guard {
        let guard = Guard { path: self.path, ino: self.ino };
        let listener = self.listener;
        let spawned = std::thread::Builder::new().name("my-gui-instancia".into()).spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                if handle(stream, &tx).is_err() && tx.is_closed() {
                    break;
                }
            }
        });
        if let Err(e) = spawned {
            crate::logfile::warn(&format!("instância única sem thread de escuta: {e}"));
        }
        guard
    }
}

fn handle(mut stream: UnixStream, tx: &async_channel::Sender<Request>) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    // bytes e não `String`: um corte no meio de um caractere não pode impedir a resposta `erro`
    let mut line = Vec::new();
    let read = BufReader::new((&stream).take(MAX_LINE)).read_until(b'\n', &mut line);
    let request = read.ok().and_then(|_| std::str::from_utf8(&line).ok()).and_then(Request::decode);
    match request {
        Some(request) => {
            tx.send_blocking(request).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
            stream.write_all(b"ok\n")
        }
        None => stream.write_all(b"erro\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::from_millis(300);
    /// Para pedidos grandes: o SQL de 256 KB leva mais que o `T` para cruzar o socket.
    const T_LONG: Duration = Duration::from_secs(5);

    fn temp_socket(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("mygui-inst-{name}-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir.clone(), dir.join("s.sock"))
    }

    fn primary(path: &Path) -> Primary {
        match claim(path, &Request::Focus, false, T).unwrap() {
            Claim::Primary(p) => p,
            Claim::Forwarded => panic!("esperava ser a principal"),
        }
    }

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

    #[test]
    fn first_claims_second_forwards_alias() {
        let (dir, path) = temp_socket("fwd");
        let (tx, rx) = async_channel::unbounded();
        let guard = primary(&path).serve(tx);
        let second = claim(&path, &Request::open("prod"), false, T).unwrap();
        assert!(matches!(second, Claim::Forwarded));
        assert_eq!(rx.recv_blocking().unwrap(), Request::Open("prod".into()));
        let third = claim(&path, &Request::Focus, false, T).unwrap();
        assert!(matches!(third, Claim::Forwarded));
        assert_eq!(rx.recv_blocking().unwrap(), Request::Focus);
        drop(guard);
        assert!(!path.exists(), "o socket deve sumir ao sair");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_socket_is_replaced() {
        let (dir, path) = temp_socket("stale");
        drop(UnixListener::bind(&path).unwrap()); // processo que morreu: o arquivo fica
        assert!(path.exists());
        let _ = primary(&path);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn takeover_replaces_a_live_socket_and_old_guard_keeps_the_new_file() {
        let (dir, path) = temp_socket("take");
        let (tx_old, rx_old) = async_channel::unbounded();
        let old_guard = primary(&path).serve(tx_old);
        let new = match claim(&path, &Request::Focus, true, T).unwrap() {
            Claim::Primary(p) => p,
            Claim::Forwarded => panic!("takeover não entrega"),
        };
        let (tx_new, rx_new) = async_channel::unbounded();
        let _new_guard = new.serve(tx_new);
        drop(old_guard); // a antiga sair não pode apagar o socket da nova
        assert!(path.exists());
        assert!(matches!(claim(&path, &Request::Focus, false, T).unwrap(), Claim::Forwarded));
        assert_eq!(rx_new.recv_blocking().unwrap(), Request::Focus);
        assert!(rx_old.try_recv().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unresponsive_primary_times_out_instead_of_hanging() {
        let (dir, path) = temp_socket("hang");
        let _listener = UnixListener::bind(&path).unwrap(); // escuta mas nunca atende
        let started = std::time::Instant::now();
        let result = claim(&path, &Request::Focus, false, Duration::from_millis(100));
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn socket_is_private() {
        let (dir, path) = temp_socket("perm");
        let _p = primary(&path);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deliver_entrega_o_sql_a_janela_sem_assumir_o_socket() {
        let (dir, path) = temp_socket("deliver");
        let (tx, rx) = async_channel::unbounded();
        let _guard = primary(&path).serve(tx);
        let pedido = sql_request("SELECT 'ação',\n\"aspas\"\n-- fim");
        deliver(&path, &pedido, T_LONG).unwrap();
        assert_eq!(rx.recv_blocking().unwrap(), pedido);
        // a entrega não trocou o socket: a janela continua a principal
        assert!(matches!(claim(&path, &Request::Focus, false, T).unwrap(), Claim::Forwarded));
        assert_eq!(rx.recv_blocking().unwrap(), Request::Focus);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deliver_sem_janela_nao_cria_nem_apaga_o_socket() {
        let (dir, path) = temp_socket("sem-janela");
        let pedido = sql_request("SELECT 1");
        assert!(matches!(deliver(&path, &pedido, T), Err(DeliverError::NoWindow)));
        assert!(!path.exists(), "não pode criar o socket");
        // arquivo de um processo que morreu: continua no lugar
        drop(UnixListener::bind(&path).unwrap());
        assert!(matches!(deliver(&path, &pedido, T), Err(DeliverError::NoWindow)));
        assert!(path.exists(), "não pode apagar o socket");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn linha_cortada_no_meio_de_um_caractere_responde_erro_e_nao_abre_nada() {
        let (dir, path) = temp_socket("cortada");
        let (tx, rx) = async_channel::unbounded();
        let _guard = primary(&path).serve(tx);
        // o "ç" (C3 A7) chega pela metade e a conexão fecha sem o `\n`
        let mut client = UnixStream::connect(&path).unwrap();
        client.write_all(b"open-sql {\"alias\":\"a\",\"sql\":\"a\xC3").unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        assert_eq!(reply, "erro\n");
        assert!(rx.try_recv().is_err(), "não pode abrir nada");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn janela_antiga_responde_erro_e_o_cliente_nao_trava() {
        let (dir, path) = temp_socket("antiga");
        let listener = UnixListener::bind(&path).unwrap();
        let antiga = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            // a janela antiga lê só 512 bytes, responde `erro` e fecha com o resto por ler
            let mut buf = [0u8; 512];
            _ = s.read(&mut buf);
            _ = s.write_all(b"erro\n");
        });
        let pedido = sql_request(&"x".repeat(100_000));
        let result = deliver(&path, &pedido, T_LONG);
        antiga.join().unwrap();
        assert!(matches!(result, Err(DeliverError::Refused | DeliverError::Io(_))), "{result:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
