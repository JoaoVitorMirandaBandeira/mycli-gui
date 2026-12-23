//! Transporte Unix da instância única: um socket em `$XDG_RUNTIME_DIR/my-gui.sock` (ou `~/.cache/my-gui/v2.sock`),
//! com permissão `0600`. Quem sai apaga o socket, se ainda for o seu; o socket é o próprio lock.
use std::io;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    Conexao, DeliverError, Delivery, OPEN_SQL_WAIT, Request, atender_antigo, atender_entregas, enviar, erro_da_troca,
    resultado_da_janela, thread_de_escuta, trocar,
};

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

impl Conexao for UnixStream {
    fn prazo_leitura(&self, prazo: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(prazo))
    }

    fn prazo_escrita(&self, prazo: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(prazo))
    }
}

/// Tenta entregar `request` à janela que já escuta em `path`; senão passa a ser a principal.
/// Com `takeover` (reabrir depois de atualizar), não entrega nada: assume o socket.
pub fn claim(path: &Path, request: &Request, takeover: bool, timeout: Duration) -> io::Result<Claim> {
    for _ in 0..3 {
        if !takeover {
            match UnixStream::connect(path) {
                Ok(stream) => {
                    enviar(stream, request, timeout)?;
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
    let reply = trocar(stream, request, timeout).map_err(erro_da_troca)?;
    resultado_da_janela(&reply)
}

impl Primary {
    /// Atende os pedidos numa thread própria e os entrega em `tx`. Segure o [`Guard`] até sair.
    /// Só para os verbos antigos (`focus`, `open`); o app usa [`Primary::serve_deliveries`] para
    /// confirmar o `open-sql` só depois de a aba existir.
    pub fn serve(self, tx: async_channel::Sender<Request>) -> Guard {
        let closed_tx = tx.clone();
        self.serve_loop(move |stream| atender_antigo(stream, &tx), move || closed_tx.is_closed())
    }

    /// Como [`Primary::serve`], mas entrega [`Delivery`] para a janela responder o `open-sql`.
    pub fn serve_deliveries(self, tx: async_channel::Sender<Delivery>) -> Guard {
        self.serve_deliveries_with_wait(tx, OPEN_SQL_WAIT)
    }

    fn serve_deliveries_with_wait(self, tx: async_channel::Sender<Delivery>, wait: Duration) -> Guard {
        let closed_tx = tx.clone();
        self.serve_loop(move |stream| atender_entregas(stream, &tx, wait), move || closed_tx.is_closed())
    }

    fn serve_loop<F, C>(self, atender: F, fechou: C) -> Guard
    where
        F: FnMut(UnixStream) -> io::Result<()> + Send + 'static,
        C: FnMut() -> bool + Send + 'static,
    {
        let guard = Guard { path: self.path, ino: self.ino };
        let listener = self.listener;
        thread_de_escuta(move || listener.accept().map(|(stream, _)| stream), atender, fechou);
        guard
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::time::Instant;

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
        let started = Instant::now();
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

    #[test]
    fn open_sql_so_responde_ok_depois_de_a_janela_aceitar() {
        let (dir, path) = temp_socket("aceita");
        let (tx, rx) = async_channel::unbounded();
        let _guard = primary(&path).serve_deliveries(tx);
        let pedido = sql_request("SELECT 1");
        let path2 = path.clone();
        let worker = std::thread::spawn(move || deliver(&path2, &pedido, T_LONG));
        let delivery = rx.recv_blocking().unwrap();
        assert!(matches!(delivery.request(), Request::OpenSql { .. }));
        std::thread::sleep(Duration::from_millis(80));
        assert!(!worker.is_finished(), "não pode responder ok antes de a aba existir");
        assert!(delivery.begin());
        delivery.accept();
        assert!(worker.join().unwrap().is_ok(), "a janela aceitou");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn janela_que_recusa_devolve_o_motivo() {
        let (dir, path) = temp_socket("recusa");
        let (tx, rx) = async_channel::unbounded();
        let _guard = primary(&path).serve_deliveries(tx);
        let path2 = path.clone();
        let worker = std::thread::spawn(move || deliver(&path2, &sql_request("SELECT 1"), T_LONG));
        let delivery = rx.recv_blocking().unwrap();
        assert!(delivery.begin());
        delivery.reject("'local': a conexão é de Produção");
        match worker.join().unwrap() {
            Err(DeliverError::Denied(motivo)) => assert!(motivo.contains("Produção"), "{motivo}"),
            outro => panic!("esperava recusa com motivo, veio {outro:?}"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn janela_que_fecha_antes_devolve_erro_e_nao_ok() {
        let (dir, path) = temp_socket("fecha");
        let (tx, rx) = async_channel::unbounded();
        let _guard = primary(&path).serve_deliveries(tx);
        let path2 = path.clone();
        let worker = std::thread::spawn(move || deliver(&path2, &sql_request("SELECT 1"), T_LONG));
        let delivery = rx.recv_blocking().unwrap();
        assert!(delivery.begin());
        drop(delivery); // a janela fechou entre pegar o pedido e abrir a aba
        match worker.join().unwrap() {
            Err(DeliverError::Denied(motivo)) => assert!(motivo.contains("fechou antes"), "{motivo}"),
            outro => panic!("esperava janela fechada, veio {outro:?}"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn teto_estourado_cancela_e_pedido_nao_abre_depois() {
        let (dir, path) = temp_socket("teto");
        let (tx, rx) = async_channel::unbounded();
        let _guard = primary(&path).serve_deliveries_with_wait(tx, Duration::from_millis(80));
        let path2 = path.clone();
        let worker = std::thread::spawn(move || deliver(&path2, &sql_request("SELECT 1"), T_LONG));
        // a janela está ocupada e só pega o pedido depois do teto
        let result = worker.join().unwrap();
        match result {
            Err(DeliverError::Denied(motivo)) => {
                assert!(motivo.contains("cancelado") && motivo.contains("Nada foi aberto"), "{motivo}");
            }
            outro => panic!("esperava erro de teto, veio {outro:?}"),
        }
        let delivery = rx.recv_blocking().unwrap();
        assert!(!delivery.begin(), "pedido que estourou o teto não pode abrir a aba depois");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
