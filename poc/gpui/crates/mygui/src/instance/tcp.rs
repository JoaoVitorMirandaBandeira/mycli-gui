//! Transporte do Windows (compilado e testado também no Linux): TCP em `127.0.0.1`, numa porta que o sistema
//! escolhe. A porta e um segredo aleatório de 128 bits ficam num arquivo da pasta privada do usuário
//! (`%LOCALAPPDATA%\my-gui\instancia.txt`). Antes de qualquer pedido, cliente e janela provam que conhecem o
//! segredo: a janela manda um desafio; o cliente responde com o HMAC-SHA256 do desafio e de um nonce seu; a janela
//! responde com outro HMAC, de rótulo diferente. O segredo nunca viaja. Sem a prova certa, a janela fecha a conexão
//! sem responder, e o cliente não manda o pedido a quem não provou.
//!
//! O arquivo é gravado de forma atômica (temporário e `rename`). Quem grava só é a janela principal se, depois do
//! `rename`, o arquivo ainda trouxer a sua porta e o seu segredo. Limite conhecido: sem trava do sistema
//! (`File::try_lock` exige Rust 1.89, e o MSRV do workspace é 1.88), duas execuções que gravam no mesmo instante
//! podem ficar, ambas, com uma janela viva que nunca recebe pedidos; o arquivo sempre aponta para uma janela viva.
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mygui_db::mac::hmac_sha256;

use super::{
    Conexao, DeliverError, Delivery, OPEN_SQL_WAIT, Request, atender_antigo, atender_entregas, enviar, erro_da_troca,
    resultado_da_janela, thread_de_escuta, trocar,
};

/// Arquivo com a porta e o segredo da janela principal, dentro da pasta `my-gui` do usuário.
const ARQUIVO: &str = "instancia.txt";
/// Prazo total que a janela dá a um cliente para completar a prova antes de fechar a conexão. A thread de
/// escuta atende uma conexão por vez, então este é o tempo máximo que um cliente mudo pode segurar os outros.
const PRAZO_JANELA: Duration = Duration::from_millis(500);
/// Quanto cada tentativa de conexão ao canal espera. Porta fechada no loopback pode demorar no Windows.
const TENTATIVA_CONEXAO: Duration = Duration::from_millis(250);
/// Maior linha do handshake (desafio ou prova), com folga.
const LINHA_MAX: usize = 256;
const ROTULO_CLIENTE: &[u8] = b"cliente";
const ROTULO_JANELA: &[u8] = b"janela";

impl Conexao for TcpStream {
    fn prazo_leitura(&self, prazo: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(prazo))
    }

    fn prazo_escrita(&self, prazo: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(prazo))
    }
}

/// O que a janela principal anuncia no arquivo: a porta do canal e o segredo da prova. Sem `Debug`, para o
/// segredo não cair em log por acidente.
#[derive(Clone)]
struct Anuncio {
    porta: u16,
    segredo: [u8; 16],
}

impl Anuncio {
    fn igual(&self, outro: &Anuncio) -> bool {
        self.porta == outro.porta && iguais(&self.segredo, &outro.segredo)
    }
}

/// Onde fica o anúncio: `%LOCALAPPDATA%\my-gui\instancia.txt`. Sem a variável, `None`.
pub fn default_socket_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty())?;
    let dir = Path::new(&base).join("my-gui");
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join(ARQUIVO))
}

pub enum Claim {
    /// Esta execução é a janela principal: chame [`Primary::serve`].
    Primary(Primary),
    /// Havia uma janela aberta e ela recebeu o pedido.
    Forwarded,
}

pub struct Primary {
    listener: TcpListener,
    path: PathBuf,
    anuncio: Anuncio,
}

/// Apaga o arquivo ao sair, se ainda anunciar esta execução (outra pode ter assumido o lugar).
pub struct Guard {
    path: PathBuf,
    anuncio: Anuncio,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if ler(&self.path).is_some_and(|atual| atual.igual(&self.anuncio)) {
            _ = fs::remove_file(&self.path);
        }
    }
}

/// Tenta entregar `request` à janela anunciada em `path`; sem ela (ou com `takeover`), vira a principal.
pub fn claim(path: &Path, request: &Request, takeover: bool, timeout: Duration) -> io::Result<Claim> {
    // um prazo para a execução inteira: as três voltas não somam três `timeout`
    let limite = Instant::now() + timeout;
    for _ in 0..3 {
        if !takeover && let Some(anuncio) = ler(path) {
            match abrir_provado(&anuncio, limite) {
                Ok(stream) => {
                    enviar(stream, request, restante(limite)?)?;
                    return Ok(Claim::Forwarded);
                }
                // muda até o prazo: pode ser uma janela ocupada, então não assume (como no Unix)
                Err(DeliverError::Io(e)) => return Err(e),
                // ninguém na porta, arquivo ilegível ou prova errada: o anúncio é velho ou alheio, e é assumido
                Err(_) => {}
            }
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let anuncio = Anuncio { porta: listener.local_addr()?.port(), segredo: aleatorio() };
        gravar(path, &anuncio)?;
        // outra execução pode ter gravado depois do nosso `rename`: só somos a principal se o arquivo ainda for o nosso
        if ler(path).is_some_and(|atual| atual.igual(&anuncio)) {
            return Ok(Claim::Primary(Primary { listener, path: path.to_path_buf(), anuncio }));
        }
    }
    Err(io::Error::new(io::ErrorKind::AddrInUse, "o anúncio da instância única não ficou livre"))
}

/// Entrega `request` à janela anunciada em `path`, sem nunca virar a principal: não grava, não apaga e não
/// assume o anúncio. Quem chama (o servidor MCP) nunca inicia o app por causa disso.
pub fn deliver(path: &Path, request: &Request, timeout: Duration) -> Result<(), DeliverError> {
    let anuncio = ler(path).ok_or(DeliverError::NoWindow)?;
    let limite = Instant::now() + timeout;
    let stream = abrir_provado(&anuncio, limite)?;
    let reply = trocar(stream, request, restante(limite).map_err(DeliverError::Io)?).map_err(erro_da_troca)?;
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

    fn serve_loop<F, C>(self, mut atender: F, fechou: C) -> Guard
    where
        F: FnMut(TcpStream) -> io::Result<()> + Send + 'static,
        C: FnMut() -> bool + Send + 'static,
    {
        let segredo = self.anuncio.segredo;
        let guard = Guard { path: self.path, anuncio: self.anuncio };
        let listener = self.listener;
        thread_de_escuta(
            move || listener.accept().map(|(stream, _)| stream),
            move |stream| atender_provado(stream, &segredo, &mut atender),
            fechou,
        );
        guard
    }
}

/// Abre a conexão com a janela anunciada e prova que conhece o segredo dela. Só devolve a conexão se a janela
/// também provou, e a prova dela vem depois da nossa: o pedido não sai para quem não tem o segredo. Sem janela,
/// arquivo inválido ou prova errada, `NoWindow`; muda até `limite`, `Io`.
fn abrir_provado(anuncio: &Anuncio, limite: Instant) -> Result<TcpStream, DeliverError> {
    let endereco = SocketAddr::from((Ipv4Addr::LOCALHOST, anuncio.porta));
    let tentativa = TENTATIVA_CONEXAO.min(restante(limite).map_err(DeliverError::Io)?);
    let mut stream = match TcpStream::connect_timeout(&endereco, tentativa) {
        Ok(stream) => stream,
        Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut) => {
            return Err(DeliverError::NoWindow);
        }
        Err(e) => return Err(DeliverError::Io(e)),
    };
    _ = stream.set_nodelay(true);
    let desafio = ler_linha(&mut stream, limite).map_err(falha_da_prova)?;
    let nw = desafio.strip_prefix("desafio ").and_then(de_hex::<16>).ok_or(DeliverError::NoWindow)?;
    let nc = aleatorio();
    let mc = marca(&anuncio.segredo, ROTULO_CLIENTE, &nw, &nc);
    escrever_linha(&mut stream, &format!("prova {} {}", hex(&nc), hex(&mc)), limite).map_err(falha_da_prova)?;
    let resposta = ler_linha(&mut stream, limite).map_err(falha_da_prova)?;
    let mw = resposta.strip_prefix("prova ").and_then(de_hex::<32>).ok_or(DeliverError::NoWindow)?;
    if !iguais(&mw, &marca(&anuncio.segredo, ROTULO_JANELA, &nc, &nw)) {
        return Err(DeliverError::NoWindow);
    }
    Ok(stream)
}

/// Atende uma conexão: manda o desafio, confere a prova do cliente e só então manda a sua prova e entrega o
/// pedido a `atender`. Prova errada, ou conexão cortada antes dela, fecha sem responder e sem executar nada.
fn atender_provado(
    mut stream: TcpStream,
    segredo: &[u8; 16],
    atender: impl FnOnce(TcpStream) -> io::Result<()>,
) -> io::Result<()> {
    let limite = Instant::now() + PRAZO_JANELA;
    _ = stream.set_nodelay(true);
    let nw = aleatorio();
    escrever_linha(&mut stream, &format!("desafio {}", hex(&nw)), limite)?;
    let linha = ler_linha(&mut stream, limite)?;
    let Some((nc, mc)) = ler_prova(&linha) else { return Ok(()) };
    if !iguais(&mc, &marca(segredo, ROTULO_CLIENTE, &nw, &nc)) {
        return Ok(());
    }
    let mw = marca(segredo, ROTULO_JANELA, &nc, &nw);
    escrever_linha(&mut stream, &format!("prova {}", hex(&mw)), limite)?;
    atender(stream)
}

/// A prova do cliente, `prova <nc> <mc>`: os dois nonces em hexadecimal, de tamanho fixo.
fn ler_prova(linha: &str) -> Option<([u8; 16], [u8; 32])> {
    let (nc, mc) = linha.strip_prefix("prova ")?.split_once(' ')?;
    Some((de_hex::<16>(nc)?, de_hex::<32>(mc)?))
}

/// O HMAC-SHA256 de um rótulo e dois nonces, com o segredo como chave. Os rótulos e o tamanho fixo dos nonces
/// impedem que uma prova valha como a outra.
fn marca(segredo: &[u8; 16], rotulo: &[u8], primeiro: &[u8; 16], segundo: &[u8; 16]) -> [u8; 32] {
    hmac_sha256(segredo, &[rotulo, primeiro, segundo])
}

/// Quanto falta até `limite`; zero conta como prazo estourado.
fn restante(limite: Instant) -> io::Result<Duration> {
    let resta = limite.saturating_duration_since(Instant::now());
    if resta.is_zero() { Err(io::ErrorKind::TimedOut.into()) } else { Ok(resta) }
}

/// Lê uma linha do handshake, byte a byte (para não engolir o pedido que vem depois), sem passar de `limite`
/// nem de `LINHA_MAX` bytes.
fn ler_linha<S: Conexao>(stream: &mut S, limite: Instant) -> io::Result<String> {
    let mut linha = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream.prazo_leitura(restante(limite)?)?;
        match stream.read(&mut byte)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            _ if byte[0] == b'\n' => break,
            _ => {
                linha.push(byte[0]);
                if linha.len() > LINHA_MAX {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
        }
    }
    String::from_utf8(linha).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// Escreve uma linha do handshake dentro do prazo de `limite`.
fn escrever_linha<S: Conexao>(stream: &mut S, linha: &str, limite: Instant) -> io::Result<()> {
    stream.prazo_escrita(restante(limite)?)?;
    stream.write_all(format!("{linha}\n").as_bytes())
}

/// Falha na prova do cliente. Conexão fechada, cortada ou com lixo é "não é a janela" (`NoWindow`); muda até o
/// prazo é `Io`, porque a janela pode estar ocupada com outro pedido.
fn falha_da_prova(e: io::Error) -> DeliverError {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => DeliverError::Io(e),
        _ => DeliverError::NoWindow,
    }
}

/// Lê o anúncio. Arquivo ausente, cortado ou com outro conteúdo é `None`: vale como "ninguém anunciado". O
/// conteúdo nunca entra em mensagem de erro.
fn ler(path: &Path) -> Option<Anuncio> {
    let texto = fs::read_to_string(path).ok()?;
    let mut linhas = texto.lines();
    let porta = linhas.next()?.parse::<u16>().ok().filter(|p| *p != 0)?;
    let segredo = de_hex::<16>(linhas.next()?)?;
    Some(Anuncio { porta, segredo })
}

/// Grava o anúncio de forma atômica: um temporário desta execução, e depois `rename` por cima do antigo.
fn gravar(path: &Path, anuncio: &Anuncio) -> io::Result<()> {
    if let Some(pasta) = path.parent() {
        fs::create_dir_all(pasta)?;
    }
    // o nome leva a porta, única enquanto o listener desta execução vive: duas execuções não dividem o temporário
    let mut temporario = path.as_os_str().to_owned();
    temporario.push(format!(".{}.{}.tmp", std::process::id(), anuncio.porta));
    let temporario = PathBuf::from(temporario);
    let texto = format!("{}\n{}\n", anuncio.porta, hex(&anuncio.segredo));
    let resultado = fs::write(&temporario, texto).and_then(|()| fs::rename(&temporario, path));
    if resultado.is_err() {
        _ = fs::remove_file(&temporario);
    }
    resultado
}

/// 128 bits aleatórios. `RandomState` é semeado pelo sistema (getrandom no Linux, ProcessPrng no Windows). Dentro
/// da mesma thread, cada `RandomState::new()` usa o próximo `k0` desse mesmo semente, então a entropia total é a
/// do semente (128 bits), e as duas metades saem de duas chamadas distintas.
fn aleatorio() -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, parte) in out.chunks_mut(8).enumerate() {
        let mut h = RandomState::new().build_hasher();
        h.write_usize(i);
        parte.copy_from_slice(&h.finish().to_le_bytes());
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Decodifica exatamente `N` bytes de hexadecimal; qualquer outra coisa é `None`.
fn de_hex<const N: usize>(texto: &str) -> Option<[u8; N]> {
    let bytes = texto.as_bytes();
    if bytes.len() != 2 * N || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(std::str::from_utf8(&bytes[2 * i..2 * i + 2]).ok()?, 16).ok()?;
    }
    Some(out)
}

/// Compara sem parar no primeiro byte diferente: o tempo não diz onde a prova errou.
fn iguais(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};

    use super::*;

    const T: Duration = Duration::from_millis(300);
    /// Para pedidos grandes e janelas que atendem depois de outra conexão.
    const T_LONG: Duration = Duration::from_secs(5);

    fn temp(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("mygui-tcp-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        (dir.clone(), dir.join(ARQUIVO))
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
    fn entrega_focus_open_e_open_sql_pela_prova() {
        let (dir, path) = temp("entrega");
        let (tx, rx) = async_channel::unbounded();
        let _guard = primary(&path).serve_deliveries(tx);
        assert!(matches!(claim(&path, &Request::open("prod"), false, T).unwrap(), Claim::Forwarded));
        assert_eq!(rx.recv_blocking().unwrap().request(), &Request::Open("prod".into()));
        assert!(matches!(claim(&path, &Request::Focus, false, T).unwrap(), Claim::Forwarded));
        assert_eq!(rx.recv_blocking().unwrap().request(), &Request::Focus);
        let pedido = sql_request("SELECT 'ação',\n\"aspas\"\n-- fim");
        let path2 = path.clone();
        let pedido2 = pedido.clone();
        let worker = std::thread::spawn(move || deliver(&path2, &pedido2, T_LONG));
        let delivery = rx.recv_blocking().unwrap();
        assert_eq!(delivery.request(), &pedido);
        assert!(delivery.begin());
        delivery.accept();
        assert!(worker.join().unwrap().is_ok(), "a janela aceitou");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn segredo_errado_nao_recebe_pedido_e_fecha_sem_responder() {
        let (dir, path) = temp("segredo");
        let (tx, rx) = async_channel::unbounded();
        let guard = primary(&path).serve_deliveries(tx);
        let porta = porta_anunciada(&path);
        // prova errada direto no canal: a janela fecha sem nenhuma resposta
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, porta)).unwrap();
        s.set_read_timeout(Some(T_LONG)).unwrap();
        let mut reader = BufReader::new(s.try_clone().unwrap());
        let mut desafio = String::new();
        reader.read_line(&mut desafio).unwrap();
        assert!(desafio.starts_with("desafio "), "{desafio:?}");
        s.write_all(format!("prova {} {}\n", hex(&[1; 16]), hex(&[2; 32])).as_bytes()).unwrap();
        let mut resto = Vec::new();
        reader.read_to_end(&mut resto).unwrap();
        assert!(resto.is_empty(), "a janela não pode responder a quem não provou");
        // pelo cliente: um arquivo com outro segredo não entrega nada
        let anuncio = ler(&path).unwrap();
        let errado = Anuncio { porta: anuncio.porta, segredo: [0xAB; 16] };
        let path_errado = dir.join("errado.txt");
        gravar(&path_errado, &errado).unwrap();
        assert!(matches!(deliver(&path_errado, &sql_request("DELETE FROM t"), T), Err(DeliverError::NoWindow)));
        assert!(rx.try_recv().is_err(), "nada pode chegar à janela");
        drop(guard);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A porta anunciada no arquivo (o teste lê o próprio arquivo para falar com o canal).
    fn porta_anunciada(path: &Path) -> u16 {
        ler(path).unwrap().porta
    }

    #[test]
    fn arquivo_velho_ou_ilegivel_e_assumido_e_ausente_nao_entrega() {
        let (dir, path) = temp("velho");
        assert!(matches!(deliver(&path, &Request::Focus, T), Err(DeliverError::NoWindow)));
        assert!(!path.exists(), "entregar não pode criar o arquivo");
        // porta de um processo que morreu
        let morta = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let porta = morta.local_addr().unwrap().port();
        drop(morta);
        gravar(&path, &Anuncio { porta, segredo: aleatorio() }).unwrap();
        let assumida = primary(&path);
        assert_ne!(assumida.anuncio.porta, porta, "a principal anuncia a sua porta");
        assert_eq!(ler(&path).unwrap().porta, assumida.anuncio.porta);
        // arquivo com lixo também é assumido
        fs::write(&path, "não é um anúncio").unwrap();
        let _ = primary(&path);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn programa_estranho_na_porta_nao_recebe_o_pedido() {
        let (dir, path) = temp("estranho");
        let estranho = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let porta = estranho.local_addr().unwrap().port();
        let segredo = aleatorio();
        let eco = std::thread::spawn(move || -> Vec<u8> {
            let (mut s, _) = estranho.accept().unwrap();
            s.set_read_timeout(Some(T_LONG)).unwrap();
            // manda um desafio qualquer e devolve, como prova, o MAC que o cliente mandou: a prova do
            // cliente não pode valer como prova da janela (rótulos diferentes)
            _ = s.write_all(b"desafio 00000000000000000000000000000000\n");
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let mut recebido = Vec::new();
            _ = reader.read_until(b'\n', &mut recebido);
            let linha = String::from_utf8_lossy(&recebido).into_owned();
            let mc = linha.trim_end().rsplit(' ').next().unwrap_or_default().to_string();
            _ = s.write_all(format!("prova {mc}\n").as_bytes());
            _ = reader.read_to_end(&mut recebido);
            recebido
        });
        gravar(&path, &Anuncio { porta, segredo }).unwrap();
        let pedido = sql_request("DELETE FROM pedidos");
        assert!(matches!(deliver(&path, &pedido, T_LONG), Err(DeliverError::NoWindow)));
        let recebido = eco.join().unwrap();
        let texto = String::from_utf8_lossy(&recebido);
        assert!(!texto.contains("DELETE") && !texto.contains("open-sql"), "{texto}");
        assert!(!texto.contains(&hex(&segredo)), "o segredo não pode sair");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn linha_sem_fim_nao_segura_o_cliente_alem_do_prazo() {
        let (dir, path) = temp("sem-fim");
        let fake = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let porta = fake.local_addr().unwrap().port();
        let lenta = std::thread::spawn(move || {
            let (mut s, _) = fake.accept().unwrap();
            // um byte a cada 20 ms e nunca a quebra de linha: só para quando o cliente fechar
            for _ in 0..200 {
                if s.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        gravar(&path, &Anuncio { porta, segredo: aleatorio() }).unwrap();
        let inicio = Instant::now();
        let result = deliver(&path, &Request::Focus, T);
        assert!(matches!(result, Err(DeliverError::Io(_))), "{result:?}");
        assert!(inicio.elapsed() < Duration::from_secs(2), "{:?}", inicio.elapsed());
        lenta.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cliente_mudo_nao_trava_a_janela() {
        let (dir, path) = temp("mudo");
        let (tx, rx) = async_channel::unbounded();
        let _guard = primary(&path).serve(tx);
        let porta = porta_anunciada(&path);
        // conecta e não manda nada: segura a janela só até o prazo da prova
        let _mudo = TcpStream::connect((Ipv4Addr::LOCALHOST, porta)).unwrap();
        let inicio = Instant::now();
        assert!(deliver(&path, &Request::Focus, T_LONG).is_ok());
        assert!(inicio.elapsed() < Duration::from_secs(3), "{:?}", inicio.elapsed());
        assert_eq!(rx.recv_blocking().unwrap(), Request::Focus);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn guard_nao_apaga_arquivo_de_outra_execucao() {
        let (dir, path) = temp("guard");
        let (tx, _rx) = async_channel::unbounded();
        let guard_antiga = primary(&path).serve(tx);
        let nova = match claim(&path, &Request::Focus, true, T).unwrap() {
            Claim::Primary(p) => p,
            Claim::Forwarded => panic!("takeover não entrega"),
        };
        let porta_nova = nova.anuncio.porta;
        drop(guard_antiga);
        assert_eq!(ler(&path).map(|a| a.porta), Some(porta_nova), "a antiga não pode apagar a nova");
        // a dona do arquivo, ao sair, apaga
        let (tx2, _rx2) = async_channel::unbounded();
        let guard_nova = nova.serve(tx2);
        drop(guard_nova);
        assert!(!path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn new_instance_assume_mesmo_com_janela_viva() {
        let (dir, path) = temp("takeover");
        let (tx_a, rx_a) = async_channel::unbounded();
        let _ga = primary(&path).serve(tx_a);
        let nova = match claim(&path, &Request::Focus, true, T).unwrap() {
            Claim::Primary(p) => p,
            Claim::Forwarded => panic!("takeover não entrega"),
        };
        let (tx_b, rx_b) = async_channel::unbounded();
        let _gb = nova.serve(tx_b);
        assert!(matches!(claim(&path, &Request::open("prod"), false, T).unwrap(), Claim::Forwarded));
        assert_eq!(rx_b.recv_blocking().unwrap(), Request::Open("prod".into()));
        assert!(rx_a.try_recv().is_err(), "a janela antiga não recebe mais nada");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concorrentes_deixam_uma_janela_viva_que_recebe_pedidos() {
        let (dir, path) = temp("corrida");
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || -> io::Result<Option<(Guard, async_channel::Receiver<Request>)>> {
                    let (tx, rx) = async_channel::unbounded();
                    match claim(&path, &Request::Focus, false, T_LONG)? {
                        Claim::Primary(p) => Ok(Some((p.serve(tx), rx))),
                        Claim::Forwarded => Ok(None),
                    }
                })
            })
            .collect();
        let mut vivas = Vec::new();
        for h in handles {
            match h.join().unwrap() {
                Ok(Some(par)) => vivas.push(par),
                Ok(None) => {}
                Err(e) => panic!("uma execução falhou: {e}"),
            }
        }
        assert!(!vivas.is_empty(), "alguém tem que ser a principal");
        assert!(deliver(&path, &Request::Focus, T_LONG).is_ok(), "o arquivo aponta para uma janela viva");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hex_e_de_hex_so_aceitam_hexadecimal_do_tamanho_certo() {
        let bytes = [0x00, 0x7f, 0xff, 0x10];
        assert_eq!(de_hex::<4>(&hex(&bytes)), Some(bytes));
        assert_eq!(de_hex::<4>("00ff10"), None, "tamanho errado");
        assert_eq!(de_hex::<2>("+f00"), None, "sinal não é hexadecimal");
        assert_eq!(de_hex::<1>("0g"), None);
        assert_eq!(de_hex::<1>("aF"), Some([0xaf]));
    }

    #[test]
    fn anuncio_ilegivel_nao_decodifica() {
        let (dir, path) = temp("ilegivel");
        for conteudo in ["", "0\n00\n", "70000\n00000000000000000000000000000000\n", "1234\nzz\n"] {
            fs::write(&path, conteudo).unwrap();
            assert!(ler(&path).is_none(), "{conteudo:?}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn segredo_e_aleatorio_e_iguais_compara_tamanho() {
        assert_ne!(aleatorio(), aleatorio());
        assert!(iguais(b"abc", b"abc"));
        assert!(!iguais(b"abc", b"abd"));
        assert!(!iguais(b"ab", b"abc"));
        // um prazo ainda não vencido devolve o que resta; zero (vencido) vira erro de tempo
        assert!(restante(Instant::now() + T).is_ok());
        assert_eq!(restante(Instant::now()).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
}
