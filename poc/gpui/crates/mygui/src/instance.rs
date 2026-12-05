//! Instância única (#76): a primeira execução escuta num socket Unix; as seguintes entregam o
//! pedido (focar a janela e, com alias, abrir uma aba nele) e saem. Sem dependências além do
//! `std`: o próprio socket é o lock, e uma execução que encontra um arquivo de socket sem ninguém
//! escutando (processo que morreu) o apaga e assume.
//!
//! O protocolo é uma linha: `focus` ou `open <alias>`, respondida com `ok`. Nenhuma URL nem
//! senha passa por aqui, só o nome do alias; por isso quem foi aberto com `MYGUI_DSN` ou
//! `--dsn-stdin` nem participa.
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Quanto o cliente espera o `ok` da janela existente antes de desistir e abrir a sua.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_LINE: u64 = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Focus,
    Open(String),
}

impl Request {
    /// Pedido de abrir o alias; um nome que não cabe numa linha vira só "focar".
    pub fn open(alias: &str) -> Self {
        if alias.is_empty() || alias.len() > 256 || alias.chars().any(char::is_control) {
            Request::Focus
        } else {
            Request::Open(alias.to_string())
        }
    }

    pub fn encode(&self) -> String {
        match self {
            Request::Focus => "focus\n".into(),
            Request::Open(alias) => format!("open {alias}\n"),
        }
    }

    pub fn decode(line: &str) -> Option<Self> {
        let line = line.trim_end_matches(['\n', '\r']);
        if line == "focus" {
            return Some(Request::Focus);
        }
        let alias = line.strip_prefix("open ")?;
        match Request::open(alias) {
            Request::Open(a) => Some(Request::Open(a)),
            Request::Focus => None,
        }
    }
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

fn send(mut stream: UnixStream, request: &Request, timeout: Duration) -> io::Result<()> {
    stream.set_write_timeout(Some(timeout))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.write_all(request.encode().as_bytes())?;
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply)?;
    if reply.trim_end() == "ok" {
        Ok(())
    } else {
        Err(io::Error::other(format!("resposta inesperada da janela aberta: {:?}", reply.trim_end())))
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
    let mut line = String::new();
    BufReader::new((&stream).take(MAX_LINE)).read_line(&mut line)?;
    match Request::decode(&line) {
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

    #[test]
    fn request_round_trip() {
        for r in [Request::Focus, Request::Open("prod".into()), Request::Open("com espaço".into())] {
            assert_eq!(Request::decode(&r.encode()), Some(r));
        }
        assert_eq!(Request::decode("open \n"), None);
        assert_eq!(Request::decode("lixo\n"), None);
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
}
