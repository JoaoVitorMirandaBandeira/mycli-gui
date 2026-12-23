//! Túnel SSH (#29): o `ssh` do sistema (OpenSSH) com `-L`, em vez de uma biblioteca SSH embutida.
//! O destino é um host do `~/.ssh/config` (ProxyJump, porta, usuário e chave vêm de lá) ou
//! `usuário@bastion`. Um túnel por (destino, host do banco, porta), reaproveitado entre as abas;
//! se o `ssh` morreu (VPN caiu, servidor fechou), o próximo `connect` abre outro.
//! O `ssh` é filho do app: [`close_all`] encerra todos ao sair, e o `Drop` de cada um também. Se o app
//! morre sem isso (SIGKILL, queda, fim da sessão gráfica), o vigia do grupo (unix, #29) mata o `ssh` e os
//! saltos do ProxyJump: nenhum processo fica órfão.
//!
//! Frase da chave: o `ssh` roda primeiro sem perguntar nada (`BatchMode`), como sempre. Só se a
//! autenticação falhar e o app tiver a frase do destino ([`definir_frase`]) há uma segunda tentativa,
//! com o próprio executável como `SSH_ASKPASS`. Ele pega a frase num socket privado (pasta 0700,
//! socket 0600), nunca em argumento nem em ambiente, e só responde ao pedido de frase de chave.
//! Uma frase que não abriu a chave fica marcada como recusada até o usuário informar outra (ou
//! esquecê-la): as outras abas não a testam de novo. No Windows essa segunda tentativa não existe:
//! é preciso o agente SSH.
use std::collections::HashMap;
#[cfg(unix)]
use std::collections::HashSet;
use std::io::Read as _;
#[cfg(unix)]
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{DbError, DbResult};

/// Quanto esperar o `ssh` autenticar e abrir a porta local (ProxyJump de dois saltos incluso).
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);
/// Prazo de cada troca no socket do askpass: um cliente que não fala não segura o laço de abertura.
#[cfg(unix)]
const PRAZO_SOCKET: Duration = Duration::from_secs(5);
/// Tamanho máximo de um pedido no socket do askpass (uma linha).
#[cfg(unix)]
const LINHA_MAX: u64 = 1024;
/// Início do único pedido que o askpass atende: a frase de uma chave. Host desconhecido, senha de
/// login, código OTP e qualquer outro pedido ficam sem resposta.
#[cfg(unix)]
const PEDIDO_DE_FRASE: &str = "Enter passphrase for key ";
/// Variável com o caminho do socket do askpass. Ela só leva o caminho, nunca a frase.
pub const VAR_SOCKET: &str = "MYGUI_SSH_ASKPASS_SOCKET";
/// Mensagem do `ssh` quando a frase entregue não abre a chave.
#[cfg(unix)]
const FRASE_ERRADA: &str = "incorrect passphrase";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    dest: String,
    host: String,
    port: u16,
}

struct Tunnel {
    child: Child,
    local_port: u16,
    /// O vigia é líder do grupo em que o `ssh` roda (#29, só unix). É colhido por último, para o pid (e o
    /// grupo) não ser reaproveitado antes de o grupo ser morto.
    #[cfg(unix)]
    vigia: Vigia,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        // o grupo (com os saltos do ProxyJump) é o do vigia: matá-lo antes de colher o `ssh`
        #[cfg(unix)]
        self.vigia.matar_grupo();
        _ = self.child.kill();
        _ = self.child.wait();
    }
}

/// Script do vigia (#29, só unix): lê uma linha de stdin, cuja outra ponta só o app segura. Quando o app
/// morre, a leitura termina e o vigia mata o próprio grupo (`kill 0`), onde está o `ssh`. Não há texto do
/// túnel aqui: o que o `ssh` recebe nunca passa pelo shell.
#[cfg(unix)]
const VIGIA: &str = "read -r _; kill -9 0";

/// O vigia do túnel (#29, só unix): um `sh` que é líder do próprio grupo de processos, e o `ssh` entra
/// nele. Ele não faz nada além de esperar o pipe do app fechar. Sem o vigia, o túnel não abre.
#[cfg(unix)]
struct Vigia(Child);

#[cfg(unix)]
impl Vigia {
    fn new() -> std::io::Result<Self> {
        Command::new("/bin/sh")
            .args(["-c", VIGIA, "mygui-vigia"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(Self)
    }

    /// Mata o grupo do túnel (o `ssh` e os saltos). Só vale enquanto o vigia não foi colhido: até lá o pid,
    /// e com ele o grupo, não é reaproveitado.
    fn matar_grupo(&self) {
        if let Some(grupo) = rustix::process::Pid::from_raw(self.0.id() as i32) {
            _ = rustix::process::kill_process_group(grupo, rustix::process::Signal::KILL);
        }
    }
}

#[cfg(unix)]
impl Drop for Vigia {
    fn drop(&mut self) {
        self.matar_grupo();
        _ = self.0.kill();
        _ = self.0.wait();
    }
}

static TUNNELS: Mutex<Option<HashMap<Key, Tunnel>>> = Mutex::new(None);

/// O que o app sabe da frase de um destino SSH (#29), só na memória deste processo.
#[derive(Clone)]
enum Frase {
    /// A frase para tentar na segunda tentativa.
    Guardada(String),
    /// A última frase não abriu a chave. Não se tenta de novo até o usuário informar outra, ou esquecer
    /// esta. (Só unix: no Windows não há segunda tentativa.)
    #[cfg(unix)]
    Recusada,
}

/// Frases por destino (`ssh_host`). Lock próprio: a abertura de um túnel segura `TUNNELS` enquanto
/// espera o `ssh`, e a janela não pode travar por isso.
static FRASES: Mutex<Option<HashMap<String, Frase>>> = Mutex::new(None);

/// Ligada ao fechar o app (ver `close_all`): nenhum túnel novo abre depois disso, e a abertura em curso
/// desiste. Um `ssh` aberto depois do fechamento ficaria órfão, como o de um `KILL QUERY` ainda em curso.
static SAINDO: AtomicBool = AtomicBool::new(false);

fn tunnels() -> MutexGuard<'static, Option<HashMap<Key, Tunnel>>> {
    TUNNELS.lock().unwrap_or_else(|e| e.into_inner())
}

fn frases() -> MutexGuard<'static, Option<HashMap<String, Frase>>> {
    FRASES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Recusa abrir túnel quando o app está saindo.
fn recusar_se_saindo(saindo: &AtomicBool) -> DbResult<()> {
    if saindo.load(Ordering::SeqCst) {
        return Err(DbError::Tunnel("o app está fechando: nenhum túnel novo é aberto".into()));
    }
    Ok(())
}

/// Destino aceito para o `ssh`: sem espaço nem controle e sem começar com `-` (seria lido como opção).
pub fn valid_dest(dest: &str) -> bool {
    !dest.is_empty() && !dest.starts_with('-') && !dest.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Guarda a frase da chave de `dest` para as próximas aberturas de túnel (só na memória). Vazia ou
/// com quebra de linha não serve: o askpass recebe uma linha só. Uma frase nova troca a recusada.
pub fn definir_frase(dest: &str, frase: &str) -> DbResult<()> {
    if frase.is_empty() || frase.contains(['\n', '\r', '\0']) {
        return Err(DbError::Tunnel("a frase da chave SSH não pode ser vazia nem ter quebra de linha".into()));
    }
    frases().get_or_insert_with(HashMap::new).insert(dest.into(), Frase::Guardada(frase.into()));
    Ok(())
}

/// Esquece a frase (ou a recusa) guardada na memória para `dest`. Não mexe no cofre do sistema.
pub fn esquecer_frase(dest: &str) {
    if let Some(map) = frases().as_mut() {
        map.remove(dest);
    }
}

/// O que se sabe da frase de `dest`, se houver.
fn frase_da_sessao(dest: &str) -> Option<Frase> {
    frases().as_ref()?.get(dest).cloned()
}

/// Marca a frase de `dest` como recusada: a memória deixa de ter a frase e guarda só o motivo.
#[cfg(unix)]
fn marcar_recusada(dest: &str) {
    frases().get_or_insert_with(HashMap::new).insert(dest.into(), Frase::Recusada);
}

/// A porta local (em 127.0.0.1) que leva a `host:port` pelo `dest`. Abre o túnel se não houver
/// um vivo para esse trio.
pub(crate) fn local_port(dest: &str, host: &str, port: u16) -> DbResult<u16> {
    if !valid_dest(dest) {
        return Err(DbError::Tunnel(format!("host SSH inválido: “{dest}”")));
    }
    let key = Key { dest: dest.into(), host: host.into(), port };
    // o lock segura também a abertura: `close_all` espera por ela e fecha o túnel que ela criou
    let mut guard = tunnels();
    recusar_se_saindo(&SAINDO)?;
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(t) = map.get_mut(&key) {
        if matches!(t.child.try_wait(), Ok(None)) {
            return Ok(t.local_port);
        }
        map.remove(&key);
    }
    let tunnel = open(&key)?;
    let local = tunnel.local_port;
    map.insert(key, tunnel);
    Ok(local)
}

/// Encerra todos os túneis e recusa abrir outros (chamado ao fechar o app: nenhum `ssh` fica órfão).
/// Liga `SAINDO` antes de pegar o lock: uma abertura em curso vê a flag no laço e desiste.
pub fn close_all() {
    SAINDO.store(true, Ordering::SeqCst);
    tunnels().take();
}

/// Encerra o túnel desse trio, se houver um aberto. Quem ainda usa o trio abre outro na próxima
/// conexão: só chame quando nenhum destino aberto depende dele.
pub fn fechar(dest: &str, host: &str, port: u16) {
    let key = Key { dest: dest.into(), host: host.into(), port };
    if let Some(map) = tunnels().as_mut() {
        map.remove(&key);
    }
}

/// Os argumentos do `ssh`: só encaminhamento (`-N`), falha se a porta não abrir e cai junto com a
/// rede. `lote` (a primeira tentativa): `BatchMode`, sem perguntar nada no terminal. Na segunda, a
/// frase vem pelo askpass; senha de login e teclado interativo ficam de fora.
fn args(key: &Key, local_port: u16, lote: bool) -> Vec<String> {
    let host = if key.host.contains(':') { format!("[{}]", key.host) } else { key.host.clone() };
    let mut args: Vec<String> = ["-N", "-T"].map(String::from).into();
    let mut opcoes = vec![
        "ExitOnForwardFailure=yes",
        "ControlMaster=no",
        "ControlPath=none",
        "ConnectTimeout=10",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
    ];
    if lote {
        opcoes.push("BatchMode=yes");
    } else {
        opcoes.extend(["NumberOfPasswordPrompts=1", "PasswordAuthentication=no", "KbdInteractiveAuthentication=no"]);
    }
    for opt in opcoes {
        args.push("-o".into());
        args.push(opt.into());
    }
    args.push("-L".into());
    args.push(format!("127.0.0.1:{local_port}:{host}:{}", key.port));
    args.push("--".into());
    args.push(key.dest.clone());
    args
}

fn free_port() -> DbResult<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|e| DbError::Tunnel(format!("sem porta local livre: {e}")))?;
    let port = listener.local_addr().map_err(|e| DbError::Tunnel(e.to_string()))?.port();
    Ok(port)
}

fn open(key: &Key) -> DbResult<Tunnel> {
    let programa = std::env::current_exe()
        .map_err(|e| DbError::Tunnel(format!("não foi possível achar o executável do app: {e}")))?;
    abrir(key, free_port()?, &|| Command::new("ssh"), &programa)
}

/// Como o `ssh` roda: sem frase (a primeira tentativa, como sempre foi) ou com a frase pelo askpass.
enum Modo {
    Lote,
    #[cfg(unix)]
    Frase {
        frase: String,
        programa: PathBuf,
    },
}

/// Por que o `ssh` não abriu o túnel.
enum Falha {
    /// A autenticação foi recusada, com o que o `ssh` disse. `entregue`: a frase saiu para o askpass.
    Autenticacao {
        detalhe: String,
        #[cfg(unix)]
        entregue: bool,
    },
    /// Outro erro, com a mensagem para o usuário.
    Outra(DbError),
}

/// Autenticação recusada pelo servidor (ou pela chave), e não uma confirmação de host desconhecido.
fn autenticacao(stderr: &str) -> bool {
    stderr.contains("Permission denied (") && !stderr.contains("Host key verification failed")
}

/// Abre o túnel na `porta`: `ssh` sem frase primeiro; só se a autenticação falhar e o app tiver a
/// frase do destino (e ela não tiver sido recusada), uma segunda tentativa com ela. `ssh` cria o
/// programa a rodar (o do sistema ou um falso nos testes); `askpass` é o executável que o `ssh` chama
/// para pedir a frase (o próprio app, na prática).
fn abrir(key: &Key, porta: u16, ssh: &dyn Fn() -> Command, askpass: &Path) -> DbResult<Tunnel> {
    #[cfg(not(unix))]
    let _ = askpass;
    // a primeira tentativa é sempre a do lote: se a chave já abre (ssh-add, servidor que passou a aceitar),
    // o túnel sai sem a frase. Só a segunda tentativa deixa de testar uma frase recusada.
    let detalhe = match spawn(ssh(), key, porta, READY_TIMEOUT, Modo::Lote) {
        Ok(tunnel) => return Ok(tunnel),
        Err(Falha::Outra(erro)) => return Err(erro),
        Err(Falha::Autenticacao { detalhe, .. }) => detalhe,
    };
    match frase_da_sessao(&key.dest) {
        Some(Frase::Guardada(frase)) => {
            #[cfg(unix)]
            return segunda_tentativa(key, porta, ssh, askpass, frase);
            #[cfg(not(unix))]
            let _ = frase;
        }
        // a frase recusada não é testada de novo: o askpass não é chamado e quem quer outra a informa
        #[cfg(unix)]
        Some(Frase::Recusada) => return Err(DbError::TunnelFraseRecusada(key.dest.clone(), detalhe)),
        None => {}
    }
    // a chave pede frase e o app não tem a frase: a janela pergunta, com o que o `ssh` disse
    #[cfg(unix)]
    {
        Err(DbError::TunnelFrasePedida(key.dest.clone(), detalhe))
    }
    #[cfg(not(unix))]
    Err(DbError::Tunnel(format!(
        "o servidor recusou a chave de {} ({detalhe}). Se a chave tem frase, use o agente SSH (ssh-agent): \
         o app não pede a frase neste sistema.",
        key.dest
    )))
}

/// A segunda tentativa, com a frase pelo askpass (só unix). Se a frase foi entregue ou o `ssh` disse
/// que ela não abre a chave, a frase fica marcada como recusada.
#[cfg(unix)]
fn segunda_tentativa(
    key: &Key,
    porta: u16,
    ssh: &dyn Fn() -> Command,
    askpass: &Path,
    frase: String,
) -> DbResult<Tunnel> {
    recusar_se_saindo(&SAINDO)?;
    let modo = Modo::Frase { frase, programa: askpass.to_path_buf() };
    match spawn(ssh(), key, porta, READY_TIMEOUT, modo) {
        Ok(tunnel) => Ok(tunnel),
        Err(Falha::Outra(erro)) => Err(erro),
        Err(Falha::Autenticacao { detalhe, entregue }) => {
            if entregue || detalhe.contains(FRASE_ERRADA) {
                marcar_recusada(&key.dest);
                return Err(DbError::TunnelFraseRecusada(key.dest.clone(), detalhe));
            }
            Err(DbError::Tunnel(format!("o servidor recusou a chave de {} sem pedir a frase ({detalhe})", key.dest)))
        }
    }
}

/// O askpass do `ssh` no processo deste app (#29, só unix): um socket privado (pasta 0700, socket
/// 0600). Cada processo que pede a frase recebe uma vez por pedido: um salto do ProxyJump pede a sua.
#[cfg(unix)]
struct Askpass {
    // a pasta (e o socket) somem quando o túnel termina
    _pasta: tempfile::TempDir,
    socket: PathBuf,
    ouvinte: UnixListener,
    frase: String,
    respondidos: HashSet<(u32, String)>,
    /// A frase saiu para algum askpass: se a autenticação falhar depois, ela foi testada.
    entregue: bool,
}

#[cfg(unix)]
impl Askpass {
    fn new(frase: &str) -> DbResult<Self> {
        let io = |e: std::io::Error| DbError::Tunnel(format!("não foi possível preparar a frase do ssh: {e}"));
        let pasta = tempfile::Builder::new().prefix("mygui-askpass").tempdir().map_err(io)?;
        std::fs::set_permissions(pasta.path(), std::fs::Permissions::from_mode(0o700)).map_err(io)?;
        let socket = pasta.path().join("askpass.sock");
        let ouvinte = UnixListener::bind(&socket).map_err(io)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).map_err(io)?;
        ouvinte.set_nonblocking(true).map_err(io)?;
        Ok(Self { _pasta: pasta, socket, ouvinte, frase: frase.into(), respondidos: HashSet::new(), entregue: false })
    }

    /// Atende um pedido que esteja à espera. Devolve `true` se uma conexão foi atendida; não bloqueia
    /// quando não há nenhuma.
    fn atender(&mut self) -> bool {
        let Ok((mut conexao, _)) = self.ouvinte.accept() else { return false };
        // a conexão aceita é bloqueante, com prazo: um cliente que não fala não segura o laço
        let pronta = conexao
            .set_nonblocking(false)
            .and_then(|()| conexao.set_read_timeout(Some(PRAZO_SOCKET)))
            .and_then(|()| conexao.set_write_timeout(Some(PRAZO_SOCKET)));
        if pronta.is_err() {
            return true;
        }
        let mut linha = String::new();
        if BufReader::new((&conexao).take(LINHA_MAX)).read_line(&mut linha).is_err() {
            return true;
        }
        let Some((pid, pedido)) = linha.trim_end_matches('\n').split_once('\t') else { return true };
        let Ok(pid) = pid.parse::<u32>() else { return true };
        // um pedido recusado ou repetido pelo mesmo processo não ganha resposta: o askpass sai com erro
        if !pedido_de_frase(pedido) || !self.respondidos.insert((pid, pedido.to_string())) {
            return true;
        }
        if conexao.write_all(format!("{}\n", self.frase).as_bytes()).is_ok() {
            self.entregue = true;
        }
        true
    }
}

/// Prepara o `ssh` para perguntar a frase pelo askpass: o `programa` (o próprio app) e o socket.
#[cfg(unix)]
fn preparar_askpass(cmd: &mut Command, frase: &str, programa: &Path) -> DbResult<Askpass> {
    let askpass = Askpass::new(frase)?;
    cmd.env("SSH_ASKPASS", programa).env("SSH_ASKPASS_REQUIRE", "force").env(VAR_SOCKET, &askpass.socket);
    Ok(askpass)
}

/// Só o pedido de frase de chave: o prefixo exato, numa linha.
#[cfg(unix)]
fn pedido_de_frase(pedido: &str) -> bool {
    pedido.starts_with(PEDIDO_DE_FRASE) && !pedido.contains(['\n', '\r'])
}

/// Lado do askpass: manda o pedido ao socket e devolve a frase, ou `None` se o app não respondeu.
#[cfg(unix)]
fn pedir_frase(socket: &Path, ppid: u32, pedido: &str) -> Option<String> {
    let mut conexao = UnixStream::connect(socket).ok()?;
    conexao.set_read_timeout(Some(PRAZO_SOCKET)).ok()?;
    conexao.set_write_timeout(Some(PRAZO_SOCKET)).ok()?;
    conexao.write_all(format!("{ppid}\t{pedido}\n").as_bytes()).ok()?;
    let mut linha = String::new();
    BufReader::new(&conexao).read_line(&mut linha).ok()?;
    let frase = linha.strip_suffix('\n')?;
    (!frase.is_empty()).then(|| frase.to_string())
}

/// O askpass do `ssh`, quando o processo foi chamado assim (#29). `argv[1]` é o pedido e o socket vem
/// de [`VAR_SOCKET`]. Devolve o código de saída: a frase vai para a saída padrão, que é o que o `ssh`
/// lê. Outro pedido sai com erro, sem resposta. `None` quando o processo não é um askpass.
#[cfg(unix)]
pub fn askpass_se_chamado() -> Option<i32> {
    let socket = std::env::var_os(VAR_SOCKET)?;
    let pedido = std::env::args_os().nth(1).and_then(|p| p.into_string().ok()).unwrap_or_default();
    Some(responder_askpass_para(Path::new(&socket), &pedido, &mut std::io::stdout()))
}

/// Windows: sem askpass (o `ssh` usa o agente SSH).
#[cfg(not(unix))]
pub fn askpass_se_chamado() -> Option<i32> {
    None
}

/// O askpass com a saída dada (a saída padrão, na prática; um arquivo nos testes).
#[cfg(unix)]
fn responder_askpass_para(socket: &Path, pedido: &str, saida: &mut dyn std::io::Write) -> i32 {
    // o `ssh` põe `SSH_ASKPASS_PROMPT` em confirmações (host, sim ou não): não é pedido de frase
    if !pedido_de_frase(pedido) || std::env::var_os("SSH_ASKPASS_PROMPT").is_some() {
        return 1;
    }
    let ppid = rustix::process::getppid().map_or(0, |p| p.as_raw_nonzero().get() as u32);
    match pedir_frase(socket, ppid, pedido) {
        Some(frase) if writeln!(saida, "{frase}").and_then(|()| saida.flush()).is_ok() => 0,
        _ => 1,
    }
}

/// Inicia `cmd` (o `ssh`) e espera a porta local responder, ou o processo sair com erro.
fn spawn(mut cmd: Command, key: &Key, local_port: u16, timeout: Duration, modo: Modo) -> Result<Tunnel, Falha> {
    let lote = matches!(modo, Modo::Lote);
    #[cfg(unix)]
    let mut askpass = match &modo {
        Modo::Lote => None,
        Modo::Frase { frase, programa } => Some(preparar_askpass(&mut cmd, frase, programa).map_err(Falha::Outra)?),
    };
    // o vigia vem antes do `ssh`, que entra no grupo dele: sem vigia o túnel não abre (#29)
    #[cfg(unix)]
    let vigia = Vigia::new()
        .map_err(|e| Falha::Outra(DbError::Tunnel(format!("não foi possível criar o vigia do túnel: {e}"))))?;
    #[cfg(unix)]
    cmd.process_group(vigia.0.id() as i32);
    let child = cmd
        .args(args(key, local_port, lote))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Falha::Outra(DbError::Tunnel(format!("não foi possível iniciar o ssh: {e}"))))?;
    let mut tunnel = Tunnel {
        child,
        local_port,
        #[cfg(unix)]
        vigia,
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, local_port));
    let deadline = Instant::now() + timeout;
    loop {
        #[cfg(unix)]
        if let Some(a) = askpass.as_mut() {
            a.atender();
        }
        if SAINDO.load(Ordering::SeqCst) {
            // o app está fechando no meio da abertura: sair daqui mata o `ssh` pelo `Drop`
            return Err(Falha::Outra(DbError::Tunnel("o app está fechando: o túnel não foi aberto".into())));
        }
        if let Ok(Some(status)) = tunnel.child.try_wait() {
            #[cfg(unix)]
            let entregue = askpass.as_ref().is_some_and(|a| a.entregue);
            #[cfg(unix)]
            drop(askpass.take());
            // o grupo sai antes da leitura: um salto do ProxyJump com o stderr aberto travaria a leitura
            let saida_de_erro = tunnel.child.stderr.take();
            drop(tunnel);
            let mut stderr = String::new();
            if let Some(mut saida) = saida_de_erro {
                _ = saida.read_to_string(&mut stderr);
            }
            let detail = stderr.trim();
            if autenticacao(&stderr) {
                #[cfg(unix)]
                return Err(Falha::Autenticacao { detalhe: detail.to_string(), entregue });
                #[cfg(not(unix))]
                return Err(Falha::Autenticacao { detalhe: detail.to_string() });
            }
            let detail = if detail.is_empty() { status.to_string() } else { detail.to_string() };
            return Err(Falha::Outra(DbError::Tunnel(format!("o túnel SSH via {} falhou: {detail}", key.dest))));
        }
        if TcpStream::connect_timeout(&addr, POLL).is_ok() {
            #[cfg(unix)]
            drop(askpass.take());
            // o stderr não é mais lido: descartar evita que o `ssh` trave com o pipe cheio
            drop(tunnel.child.stderr.take());
            return Ok(tunnel);
        }
        if Instant::now() >= deadline {
            return Err(Falha::Outra(DbError::Tunnel(format!(
                "o túnel SSH via {} não abriu em {}s",
                key.dest,
                timeout.as_secs()
            ))));
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fechar_tunel_que_nao_existe_nao_faz_nada() {
        // sem túnel aberto para o trio, fechar é no-op (e não abre nenhum processo)
        fechar("ssh-sintetico", "db-sintetico.invalido", 3306);
        assert!(tunnels().as_ref().is_none_or(|m| !m.contains_key(&Key {
            dest: "ssh-sintetico".into(),
            host: "db-sintetico.invalido".into(),
            port: 3306,
        })));
    }

    #[test]
    fn recusa_abrir_tunel_so_quando_o_app_esta_saindo() {
        // o estado é passado por parâmetro: o estático global não pode mudar nos testes paralelos
        assert!(recusar_se_saindo(&AtomicBool::new(false)).is_ok());
        let err = recusar_se_saindo(&AtomicBool::new(true)).unwrap_err();
        assert!(err.to_string().contains("fechando"), "{err}");
    }

    #[test]
    fn destino_valido() {
        for ok in ["bastion-prod", "joao@bastion", "ssh://u@h:2222", "10.0.0.1"] {
            assert!(valid_dest(ok), "{ok}");
        }
        for bad in ["", "-oProxyCommand=x", "a b", "a\nb"] {
            assert!(!valid_dest(bad), "{bad:?}");
        }
    }

    #[test]
    fn argumentos_do_ssh() {
        let key = Key { dest: "bastion".into(), host: "db.interno".into(), port: 3306 };
        let a = args(&key, 40000, true);
        assert_eq!(&a[..2], ["-N", "-T"]);
        assert!(a.iter().any(|s| s == "ExitOnForwardFailure=yes"));
        assert!(a.iter().any(|s| s == "BatchMode=yes"));
        let l = a.iter().position(|s| s == "-L").unwrap();
        assert_eq!(a[l + 1], "127.0.0.1:40000:db.interno:3306");
        assert_eq!(&a[a.len() - 2..], ["--", "bastion"]);
        let v6 = Key { host: "::1".into(), ..key };
        assert!(args(&v6, 1, true).contains(&"127.0.0.1:1:[::1]:3306".to_string()));
    }

    #[test]
    fn segunda_tentativa_sem_batchmode_e_sem_senha_de_login() {
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        let lote = args(&key, 1, true);
        let frase = args(&key, 1, false);
        assert!(!frase.iter().any(|s| s.starts_with("BatchMode")), "{frase:?}");
        for opt in ["NumberOfPasswordPrompts=1", "PasswordAuthentication=no", "KbdInteractiveAuthentication=no"] {
            assert!(frase.iter().any(|s| s == opt), "{opt}");
            assert!(!lote.iter().any(|s| s == opt), "{opt}");
        }
        // o host continua verificado como antes: nada de afrouxar StrictHostKeyChecking
        assert!(!frase.iter().any(|s| s.starts_with("StrictHostKeyChecking")), "{frase:?}");
    }

    #[test]
    fn so_autenticacao_recusada_inicia_a_segunda_tentativa() {
        assert!(autenticacao("bastion: Permission denied (publickey)."));
        assert!(!autenticacao("Host key verification failed."));
        assert!(!autenticacao("Permission denied (publickey).\nHost key verification failed."));
        assert!(!autenticacao("ssh: connect to host bastion port 22: Connection refused"));
    }

    #[test]
    fn frase_vazia_ou_com_quebra_de_linha_nao_e_guardada() {
        for ruim in ["", "linha\nduas", "com\rretorno"] {
            assert!(definir_frase("ssh-frase-invalida", ruim).is_err(), "{ruim:?}");
        }
        assert!(frase_da_sessao("ssh-frase-invalida").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn so_o_pedido_de_frase_de_chave_e_atendido() {
        assert!(pedido_de_frase("Enter passphrase for key '/home/x/.ssh/id_ed25519': "));
        for outro in [
            "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
            "bastion's password: ",
            "Verification code: ",
            "Enter PIN for authenticator: ",
            "Enter passphrase for key '/x'\nsenha-no-meio?",
            "Enter passphrase for key\n",
        ] {
            assert!(!pedido_de_frase(outro), "{outro:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn falta_de_app_no_socket_sai_com_erro_sem_responder() {
        let pasta = tempfile::tempdir().unwrap();
        let inexistente = pasta.path().join("nao-existe.sock");
        let mut saida = Vec::new();
        let chave = "Enter passphrase for key 'x': ";
        assert_eq!(responder_askpass_para(&inexistente, chave, &mut saida), 1);
        let host = "Are you sure you want to continue connecting (yes/no/[fingerprint])? ";
        assert_eq!(responder_askpass_para(&inexistente, host, &mut saida), 1);
        assert!(saida.is_empty(), "saiu algo na saída padrão do askpass");
    }

    /// Atende pedidos no socket até `n` conexões chegarem (o `ssh` falso espera cada resposta).
    #[cfg(unix)]
    fn atende_ate(servidor: &mut Askpass, n: usize) {
        let fim = Instant::now() + Duration::from_secs(10);
        let mut feitos = 0;
        while feitos < n {
            if servidor.atender() {
                feitos += 1;
            } else {
                assert!(Instant::now() < fim, "nenhum askpass chegou ao socket");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn askpass_so_recebe_a_frase_do_pedido_de_chave_e_uma_vez_por_processo() {
        let mut servidor = Askpass::new("frase-sintetica-1").unwrap();
        let socket = servidor.socket.clone();
        let cliente = std::thread::spawn(move || {
            let chave = "Enter passphrase for key '/x/id': ";
            vec![
                // host desconhecido: sem resposta
                pedir_frase(&socket, 10, "Are you sure you want to continue connecting (yes/no/[fingerprint])? "),
                // senha de login: sem resposta
                pedir_frase(&socket, 10, "bastion's password: "),
                // a frase, uma vez para este processo
                pedir_frase(&socket, 11, chave),
                // o mesmo processo pedindo de novo: sem resposta (frase errada não vira várias tentativas)
                pedir_frase(&socket, 11, chave),
                // outro processo (outro salto da mesma chave): recebe a sua
                pedir_frase(&socket, 12, chave),
            ]
        });
        atende_ate(&mut servidor, 5);
        let respostas = cliente.join().unwrap();
        let frase = Some("frase-sintetica-1".to_string());
        assert_eq!(respostas, [None, None, frase.clone(), None, frase]);
        assert!(servidor.entregue);
    }

    #[cfg(unix)]
    #[test]
    fn socket_do_askpass_fica_em_pasta_privada() {
        let servidor = Askpass::new("frase-sintetica-2").unwrap();
        let modo = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(modo(servidor.socket.parent().unwrap()), 0o700);
        assert_eq!(modo(&servidor.socket), 0o600);
    }

    /// O askpass de teste: o próprio binário de teste, chamado por um script. O `ssh` falso chama o
    /// script como `SSH_ASKPASS`; o script roda o teste `askpass_filho` (que age só com as variáveis
    /// que o script define), grava a resposta num arquivo e a devolve pela saída padrão.
    #[cfg(unix)]
    fn askpass_de_teste(pasta: &Path) -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        let caminho = pasta.join("askpass.sh");
        let script = format!(
            "#!/bin/sh\n\
             MYGUI_TESTE_PEDIDO=\"$1\" '{}' --exact tunnel::tests::askpass_filho --nocapture >/dev/null 2>&1\n\
             codigo=$?\n\
             cat \"$MYGUI_TESTE_RESPOSTA\" 2>/dev/null\n\
             exit $codigo\n",
            exe.display()
        );
        std::fs::write(&caminho, script).unwrap();
        std::fs::set_permissions(&caminho, std::fs::Permissions::from_mode(0o700)).unwrap();
        caminho
    }

    /// Só age quando o script de teste o chama (define o pedido e a resposta): nas execuções comuns do
    /// teste, retorna logo. Quando age, responde com o mesmo `responder_askpass_para` do app.
    #[cfg(unix)]
    #[test]
    fn askpass_filho() {
        let (Some(pedido), Some(resposta)) =
            (std::env::var_os("MYGUI_TESTE_PEDIDO"), std::env::var_os("MYGUI_TESTE_RESPOSTA"))
        else {
            return;
        };
        let Some(socket) = std::env::var_os(VAR_SOCKET) else { return };
        let mut saida = std::fs::File::create(resposta).unwrap();
        let pedido = pedido.into_string().unwrap();
        std::process::exit(responder_askpass_para(Path::new(&socket), &pedido, &mut saida));
    }

    /// Um `ssh` falso: registra argumentos e ambiente em `$MYGUI_TESTE_LOG` (uma linha `--` por
    /// chamada), decide pelo `BatchMode` da chamada e segue o `corpo`. As variáveis do cenário são
    /// caminhos de arquivo (nenhum segredo vai por elas).
    #[cfg(unix)]
    fn ssh_falso(cenario: &Path, corpo: &str) -> impl Fn() -> Command {
        let script = format!(
            "echo \"$@\" >> \"$MYGUI_TESTE_LOG\"; env >> \"$MYGUI_TESTE_LOG\"; echo -- >> \"$MYGUI_TESTE_LOG\"\n\
             case \" $* \" in *\" BatchMode=yes \"*) LOTE=1;; *) LOTE=0;; esac\n{corpo}"
        );
        let cenario = cenario.to_path_buf();
        move || {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", &script, "ssh"])
                .env("MYGUI_TESTE_LOG", cenario.join("log"))
                .env("MYGUI_TESTE_RESPOSTA", cenario.join("resposta"))
                .env("MYGUI_TESTE_ESPERADA", cenario.join("esperada"))
                .env("MYGUI_TESTE_MARCA", cenario.join("marca"))
                .env("MYGUI_TESTE_HOST", cenario.join("host"));
            cmd
        }
    }

    /// Lote recusado e a chave abre sem o askpass (o túnel abre só com a marca).
    #[cfg(unix)]
    const CHAVE_SEM_FRASE: &str =
        "if [ \"$LOTE\" = 1 ]; then touch \"$MYGUI_TESTE_MARCA\"; exec sleep 30; fi\nexit 255";
    /// A chave tem frase: o lote é recusado, e a segunda tentativa pede a frase ao askpass de verdade e
    /// a compara com o conteúdo de `$MYGUI_TESTE_ESPERADA` (nunca com `argv` nem `env`).
    #[cfg(unix)]
    const CHAVE_COM_FRASE: &str = "if [ \"$LOTE\" = 1 ]; then echo 'bastion: Permission denied (publickey).' >&2; exit 255; fi\n\
         resposta=$(\"$SSH_ASKPASS\" \"Enter passphrase for key '/x/id': \")\n\
         if [ -n \"$resposta\" ] && [ \"$resposta\" = \"$(cat \"$MYGUI_TESTE_ESPERADA\")\" ]; then\n\
           touch \"$MYGUI_TESTE_MARCA\"; exec sleep 30\n\
         fi\n\
         echo 'bastion: Permission denied (publickey).' >&2; exit 255";
    /// Segunda tentativa: o askpass recebe o pedido de host desconhecido; o resultado vai para `$MYGUI_TESTE_HOST`.
    #[cfg(unix)]
    const HOST_PERGUNTA: &str = "if [ \"$LOTE\" = 1 ]; then echo 'bastion: Permission denied (publickey).' >&2; exit 255; fi\n\
         resposta=$(\"$SSH_ASKPASS\" \"Are you sure you want to continue connecting (yes/no/[fingerprint])? \")\n\
         printf '%s' \"$resposta\" > \"$MYGUI_TESTE_HOST\"\n\
         echo 'Host key verification failed.' >&2; exit 255";
    /// O servidor recusa a chave sempre, sem pedir frase.
    #[cfg(unix)]
    const RECUSADA_SEM_FRASE: &str = "echo 'bastion: Permission denied (publickey).' >&2; exit 255";

    #[cfg(unix)]
    fn chave(dest: &str) -> Key {
        Key { dest: dest.into(), host: "db.interno".into(), port: 3306 }
    }

    /// Quantas vezes o `ssh` falso foi chamado (cada chamada termina com uma linha `--`).
    #[cfg(unix)]
    fn chamadas(cenario: &Path) -> String {
        std::fs::read_to_string(cenario.join("log")).unwrap_or_default()
    }

    #[cfg(unix)]
    fn contar(cenario: &Path) -> usize {
        chamadas(cenario).matches("\n--\n").count()
    }

    /// Põe a porta em escuta só quando a marca existir: o túnel "abre" exatamente quando o `ssh` falso
    /// confirma a autenticação, sem atraso fixo e sem a porta aberta antes da hora.
    #[cfg(unix)]
    fn ouvir_quando_marcada(porta: u16, marca: PathBuf) {
        std::thread::spawn(move || {
            let fim = Instant::now() + Duration::from_secs(10);
            while !marca.exists() && Instant::now() < fim {
                std::thread::sleep(Duration::from_millis(5));
            }
            if let Ok(ouvinte) = TcpListener::bind((Ipv4Addr::LOCALHOST, porta)) {
                std::thread::sleep(Duration::from_secs(60));
                drop(ouvinte);
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn chave_sem_frase_nao_chama_o_askpass() {
        let cenario = tempfile::tempdir().unwrap();
        let porta = free_port().unwrap();
        ouvir_quando_marcada(porta, cenario.path().join("marca"));
        definir_frase("ssh-teste-sem-frase", "frase-sintetica-3").unwrap();
        let askpass = askpass_de_teste(cenario.path());
        let t = abrir(&chave("ssh-teste-sem-frase"), porta, &ssh_falso(cenario.path(), CHAVE_SEM_FRASE), &askpass);
        assert!(t.is_ok(), "{:?}", t.err().map(|e| e.to_string()));
        assert_eq!(contar(cenario.path()), 1, "{}", chamadas(cenario.path()));
        assert!(!chamadas(cenario.path()).contains("SSH_ASKPASS="));
        assert!(!cenario.path().join("resposta").exists(), "o askpass foi chamado sem precisar");
        esquecer_frase("ssh-teste-sem-frase");
    }

    #[cfg(unix)]
    #[test]
    fn frase_certa_abre_na_segunda_tentativa_pelo_askpass() {
        let cenario = tempfile::tempdir().unwrap();
        let frase = "frase-sintetica-4";
        std::fs::write(cenario.path().join("esperada"), frase).unwrap();
        let porta = free_port().unwrap();
        ouvir_quando_marcada(porta, cenario.path().join("marca"));
        definir_frase("ssh-teste-frase-certa", frase).unwrap();
        let askpass = askpass_de_teste(cenario.path());
        let t = abrir(&chave("ssh-teste-frase-certa"), porta, &ssh_falso(cenario.path(), CHAVE_COM_FRASE), &askpass);
        assert!(t.is_ok(), "{:?}", t.err().map(|e| e.to_string()));
        // o askpass entregou a frase (ela está no arquivo de resposta do teste, não no log do ssh)
        assert_eq!(std::fs::read_to_string(cenario.path().join("resposta")).unwrap().trim(), frase);
        assert_eq!(contar(cenario.path()), 2, "{}", chamadas(cenario.path()));
        let texto = chamadas(cenario.path());
        assert!(texto.contains("SSH_ASKPASS_REQUIRE=force"), "{texto}");
        assert!(!texto.contains(frase), "a frase vazou para argv ou ambiente: {texto}");
        esquecer_frase("ssh-teste-frase-certa");
    }

    #[cfg(unix)]
    #[test]
    fn frase_errada_falha_uma_vez_e_nao_se_tenta_de_novo() {
        let cenario = tempfile::tempdir().unwrap();
        // o arquivo de comparação tem outra frase: o `ssh` falso recusa a que chegou pelo askpass
        std::fs::write(cenario.path().join("esperada"), "outra-frase-sintetica").unwrap();
        definir_frase("ssh-teste-frase-errada", "frase-sintetica-5").unwrap();
        let askpass = askpass_de_teste(cenario.path());
        let ssh = ssh_falso(cenario.path(), CHAVE_COM_FRASE);
        let err = abrir(&chave("ssh-teste-frase-errada"), free_port().unwrap(), &ssh, &askpass).err().unwrap();
        assert!(matches!(err, DbError::TunnelFraseRecusada(ref d, _) if d == "ssh-teste-frase-errada"), "{err:?}");
        assert!(err.is_connectivity_error());
        assert!(err.to_string().contains("Confira a frase"), "{err}");
        // o askpass foi chamado (a frase foi entregue): lote mais uma tentativa com a frase
        assert!(cenario.path().join("resposta").exists());
        assert_eq!(contar(cenario.path()), 2, "{}", chamadas(cenario.path()));
        assert!(!err.to_string().contains("frase-sintetica-5"));
        // a segunda abertura roda só o lote (3ª chamada do ssh) e não chama o askpass de novo
        std::fs::remove_file(cenario.path().join("resposta")).unwrap();
        let outra = abrir(&chave("ssh-teste-frase-errada"), free_port().unwrap(), &ssh, &askpass).err().unwrap();
        assert!(matches!(outra, DbError::TunnelFraseRecusada(..)), "{outra:?}");
        assert_eq!(contar(cenario.path()), 3, "{}", chamadas(cenario.path()));
        assert!(!cenario.path().join("resposta").exists(), "o askpass foi chamado para uma frase recusada");
        assert!(!chamadas(cenario.path()).contains("frase-sintetica-5"));
        esquecer_frase("ssh-teste-frase-errada");
    }

    #[cfg(unix)]
    #[test]
    fn frase_nova_depois_da_recusa_volta_a_tentar() {
        let cenario = tempfile::tempdir().unwrap();
        std::fs::write(cenario.path().join("esperada"), "outra-frase-sintetica").unwrap();
        let porta = free_port().unwrap();
        ouvir_quando_marcada(porta, cenario.path().join("marca"));
        let askpass = askpass_de_teste(cenario.path());
        let ssh = ssh_falso(cenario.path(), CHAVE_COM_FRASE);
        definir_frase("ssh-teste-nova-frase", "frase-errada-sintetica").unwrap();
        assert!(abrir(&chave("ssh-teste-nova-frase"), porta, &ssh, &askpass).is_err());
        // o usuário informa a frase certa: a recusa sai da memória e o túnel abre
        std::fs::write(cenario.path().join("esperada"), "frase-certa-sintetica").unwrap();
        definir_frase("ssh-teste-nova-frase", "frase-certa-sintetica").unwrap();
        assert!(abrir(&chave("ssh-teste-nova-frase"), porta, &ssh, &askpass).is_ok());
        esquecer_frase("ssh-teste-nova-frase");
    }

    #[cfg(unix)]
    #[test]
    fn host_desconhecido_nao_recebe_resposta_do_askpass() {
        let cenario = tempfile::tempdir().unwrap();
        definir_frase("ssh-teste-host", "frase-sintetica-7").unwrap();
        let askpass = askpass_de_teste(cenario.path());
        let err =
            abrir(&chave("ssh-teste-host"), free_port().unwrap(), &ssh_falso(cenario.path(), HOST_PERGUNTA), &askpass)
                .err()
                .unwrap();
        assert!(matches!(err, DbError::Tunnel(_)), "{err:?}");
        assert!(err.to_string().contains("Host key verification failed"), "{err}");
        // o askpass recebeu o pedido de host, recusou e não devolveu nada
        assert_eq!(std::fs::read_to_string(cenario.path().join("host")).unwrap(), "");
        assert_eq!(contar(cenario.path()), 2);
        // a frase não foi entregue: continua guardada
        assert!(matches!(frase_da_sessao("ssh-teste-host"), Some(Frase::Guardada(_))));
        esquecer_frase("ssh-teste-host");
    }

    #[cfg(unix)]
    #[test]
    fn sem_frase_guardada_a_janela_pede_a_frase() {
        let cenario = tempfile::tempdir().unwrap();
        let askpass = askpass_de_teste(cenario.path());
        let err = abrir(
            &chave("ssh-teste-sem-guardada"),
            free_port().unwrap(),
            &ssh_falso(cenario.path(), RECUSADA_SEM_FRASE),
            &askpass,
        )
        .err()
        .unwrap();
        match &err {
            DbError::TunnelFrasePedida(d, detalhe) => {
                assert_eq!(d, "ssh-teste-sem-guardada");
                assert!(detalhe.contains("Permission denied"), "{detalhe}");
            }
            outro => panic!("devia pedir a frase: {outro:?}"),
        }
        assert!(err.is_connectivity_error());
        // a primeira tentativa só: sem frase, o askpass nem é chamado
        assert_eq!(contar(cenario.path()), 1);
    }

    #[cfg(unix)]
    #[test]
    fn recusa_sem_pedido_de_frase_nao_marca_a_frase_como_recusada() {
        let cenario = tempfile::tempdir().unwrap();
        definir_frase("ssh-teste-recusa", "frase-sintetica-6").unwrap();
        let askpass = askpass_de_teste(cenario.path());
        let err = abrir(
            &chave("ssh-teste-recusa"),
            free_port().unwrap(),
            &ssh_falso(cenario.path(), RECUSADA_SEM_FRASE),
            &askpass,
        )
        .err()
        .unwrap();
        // o askpass nunca foi chamado: a frase não foi testada e continua guardada
        assert!(matches!(err, DbError::Tunnel(_)), "{err:?}");
        assert!(matches!(frase_da_sessao("ssh-teste-recusa"), Some(Frase::Guardada(_))));
        assert!(!err.to_string().contains("frase-sintetica-6"));
        esquecer_frase("ssh-teste-recusa");
    }

    #[cfg(unix)]
    #[test]
    fn frase_recusada_nao_pede_a_frase_de_novo() {
        let cenario = tempfile::tempdir().unwrap();
        std::fs::write(cenario.path().join("esperada"), "frase-sintetica-8").unwrap();
        marcar_recusada("ssh-teste-ja-recusada");
        let askpass = askpass_de_teste(cenario.path());
        let err = abrir(
            &chave("ssh-teste-ja-recusada"),
            free_port().unwrap(),
            &ssh_falso(cenario.path(), CHAVE_COM_FRASE),
            &askpass,
        )
        .err()
        .unwrap();
        assert!(matches!(err, DbError::TunnelFraseRecusada(ref d, _) if d == "ssh-teste-ja-recusada"), "{err:?}");
        // só o lote rodou: o askpass não foi chamado com a frase recusada
        assert_eq!(contar(cenario.path()), 1, "{}", chamadas(cenario.path()));
        assert!(!cenario.path().join("resposta").exists());
        esquecer_frase("ssh-teste-ja-recusada");
    }

    #[cfg(unix)]
    #[test]
    fn frase_recusada_nao_impede_o_lote_quando_a_chave_ja_abre() {
        let cenario = tempfile::tempdir().unwrap();
        let porta = free_port().unwrap();
        ouvir_quando_marcada(porta, cenario.path().join("marca"));
        marcar_recusada("ssh-teste-recusada-abre");
        let askpass = askpass_de_teste(cenario.path());
        // a chave abre sem frase (ssh-add ou o servidor passou a aceitar): o lote basta
        let t = abrir(&chave("ssh-teste-recusada-abre"), porta, &ssh_falso(cenario.path(), CHAVE_SEM_FRASE), &askpass);
        assert!(t.is_ok(), "{:?}", t.err().map(|e| e.to_string()));
        assert_eq!(contar(cenario.path()), 1, "{}", chamadas(cenario.path()));
        esquecer_frase("ssh-teste-recusada-abre");
    }

    #[cfg(unix)]
    #[test]
    fn falha_do_ssh_chega_ao_usuario() {
        let ssh = fake_ssh("echo 'bastion: Permission denied (publickey).' >&2; exit 255");
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        let Err(Falha::Autenticacao { detalhe, .. }) =
            spawn(ssh, &key, free_port().unwrap(), Duration::from_secs(5), Modo::Lote)
        else {
            panic!("a recusa de autenticação devia virar Falha::Autenticacao");
        };
        assert!(detalhe.contains("Permission denied"), "{detalhe}");
    }

    #[cfg(unix)]
    #[test]
    fn falha_fora_de_autenticacao_chega_ao_usuario_com_o_destino() {
        let ssh = fake_ssh("echo 'ssh: connect to host bastion port 22: Connection refused' >&2; exit 255");
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        match spawn(ssh, &key, free_port().unwrap(), Duration::from_secs(5), Modo::Lote) {
            Err(Falha::Outra(erro)) => {
                let msg = erro.to_string();
                assert!(msg.contains("via bastion") && msg.contains("Connection refused"), "{msg}");
                assert!(erro.is_connectivity_error());
            }
            _ => panic!("falha sem autenticação devia ser erro de túnel com o destino"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn tunel_pronto_quando_a_porta_responde_e_morre_no_drop() {
        let ssh = fake_ssh("exec sleep 30");
        // a porta "do ssh" fica com o teste: responde como se o encaminhamento estivesse aberto
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        let mut tunnel = spawn(ssh, &key, port, Duration::from_secs(5), Modo::Lote).ok().unwrap();
        assert_eq!(tunnel.local_port, port);
        assert!(matches!(tunnel.child.try_wait(), Ok(None)), "o ssh deveria seguir vivo");
        let pid = tunnel.child.id();
        drop(tunnel);
        let alive = Command::new("kill").args(["-0", &pid.to_string()]).status().unwrap().success();
        assert!(!alive, "o ssh ficou órfão após o Drop");
    }

    /// Um `ssh` de mentira: `sh -c corpo`, recebendo os argumentos do `ssh` em `$1...`.
    #[cfg(unix)]
    fn fake_ssh(body: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", body, "ssh"]);
        cmd
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn drop_encerra_tambem_os_processos_do_proxyjump() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("proxy-pid");
        let mut ssh = fake_ssh("sleep 30 & echo $! > \"$MYGUI_PROXY_PID\"; wait");
        ssh.env("MYGUI_PROXY_PID", &pid_file);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        let tunnel =
            spawn(ssh, &key, listener.local_addr().unwrap().port(), Duration::from_secs(2), Modo::Lote).ok().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file).ok().and_then(|s| s.trim().parse::<u32>().ok()) {
                break pid;
            }
            assert!(Instant::now() < deadline, "o processo intermediário não abriu");
            std::thread::sleep(POLL);
        };
        drop(tunnel);
        let stat = format!("/proc/{pid}/stat");
        let deadline = Instant::now() + Duration::from_secs(2);
        while std::fs::read_to_string(&stat).is_ok_and(|s| !s.contains(") Z ")) {
            assert!(Instant::now() < deadline, "o processo intermediário ficou ativo depois de fechar o túnel");
            std::thread::sleep(POLL);
        }
    }

    #[cfg(unix)]
    #[test]
    fn sem_porta_no_prazo_e_erro() {
        let ssh = fake_ssh("exec sleep 30");
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        match spawn(ssh, &key, free_port().unwrap(), Duration::from_millis(300), Modo::Lote) {
            Err(Falha::Outra(DbError::Tunnel(m))) => assert!(m.contains("não abriu"), "{m}"),
            _ => panic!("sem porta no prazo devia ser erro de túnel"),
        }
    }

    #[test]
    fn destino_invalido_nao_executa_nada() {
        let err = local_port("-oProxyCommand=touch /tmp/x", "h", 3306).unwrap_err();
        assert!(err.to_string().contains("inválido"), "{err}");
    }

    /// Script do `ssh` falso dos testes de processo (#29): um `sleep` em segundo plano, filho do `ssh`. O
    /// `ssh` grava `$$ $!` (ele e o filho) em `$MYGUI_TESTE_PIDS`, com troca atômica, e espera.
    #[cfg(unix)]
    const SSH_COM_FILHO: &str = "sleep 30 & echo \"$$ $!\" > \"$MYGUI_TESTE_PIDS.tmp\" && mv \"$MYGUI_TESTE_PIDS.tmp\" \"$MYGUI_TESTE_PIDS\"\nwait";

    /// Um `ssh` falso com o script acima, gravando os pids em `arquivo`.
    #[cfg(unix)]
    fn ssh_com_filho(arquivo: PathBuf) -> impl Fn() -> Command {
        move || {
            let mut cmd = fake_ssh(SSH_COM_FILHO);
            cmd.env("MYGUI_TESTE_PIDS", &arquivo);
            cmd
        }
    }

    /// Grava `linha` em `arquivo` com troca atômica: quem lê nunca vê a linha pela metade.
    #[cfg(unix)]
    fn gravar(arquivo: &Path, linha: &str) {
        let tmp = arquivo.with_extension("tmp");
        std::fs::write(&tmp, format!("{linha}\n")).unwrap();
        std::fs::rename(&tmp, arquivo).unwrap();
    }

    /// Espera `arquivo` ter uma linha completa e devolve os números dela.
    #[cfg(unix)]
    fn esperar_numeros(arquivo: &Path) -> Vec<u32> {
        let fim = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(texto) = std::fs::read_to_string(arquivo).ok().filter(|t| t.ends_with('\n')) {
                return texto.split_whitespace().map(|p| p.parse().unwrap()).collect();
            }
            assert!(Instant::now() < fim, "{} não apareceu", arquivo.display());
            std::thread::sleep(POLL);
        }
    }

    /// O processo está vivo? Zumbi (morto, ainda sem pai que o colha) conta como morto. `ps` vale no Linux e no macOS.
    #[cfg(unix)]
    fn vivo(pid: u32) -> bool {
        let saida = Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
        let stat = String::from_utf8_lossy(&saida.stdout);
        let stat = stat.trim();
        !stat.is_empty() && !stat.starts_with('Z')
    }

    /// Espera até 5 s pelo fim de `pid`.
    #[cfg(unix)]
    fn esperar_morto(pid: u32, quem: &str) {
        let fim = Instant::now() + Duration::from_secs(5);
        while vivo(pid) {
            assert!(Instant::now() < fim, "{quem} (pid {pid}) continuou vivo depois de 5 s");
            std::thread::sleep(POLL);
        }
    }

    /// Limpeza dos testes de processo: se uma asserção falhar, o auxiliar e os pids anotados morrem mesmo
    /// assim (o `sleep` alheio não sobra).
    #[cfg(unix)]
    struct Limpeza {
        auxiliar: Child,
        pids: Vec<u32>,
    }

    #[cfg(unix)]
    impl Drop for Limpeza {
        fn drop(&mut self) {
            _ = self.auxiliar.kill();
            _ = self.auxiliar.wait();
            for &pid in self.pids.iter().filter(|&&p| vivo(p)) {
                if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
                    _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                }
            }
        }
    }

    /// O "app" dos testes de morte (#29): abre um túnel com o `ssh` falso, cria depois um filho alheio (que
    /// não pode herdar a ponta do pipe do vigia) e espera. Só age com `MYGUI_TESTE_AUXILIAR` (a pasta dos
    /// pids); nas execuções comuns, retorna logo. O teste de fora o mata.
    #[cfg(unix)]
    #[test]
    fn processo_auxiliar_do_app() {
        let Some(pasta) = std::env::var_os("MYGUI_TESTE_AUXILIAR") else { return };
        let pasta = PathBuf::from(pasta);
        let ouvinte = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let porta = ouvinte.local_addr().unwrap().port();
        let tunel =
            abrir(&chave("ssh-teste-auxiliar"), porta, &ssh_com_filho(pasta.join("ssh")), Path::new("/nao-usado"))
                .unwrap();
        let mut alheio = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        gravar(&pasta.join("app"), &format!("{} {}", tunel.vigia.0.id(), alheio.id()));
        // o teste de fora mata este processo; se ele falhar antes, o sleep acaba sozinho
        std::thread::sleep(Duration::from_secs(60));
        _ = alheio.kill();
        _ = alheio.wait();
        drop(ouvinte);
    }

    /// Abre um túnel num processo auxiliar, mata-o com `sinal` e confere que o `ssh` falso, o filho dele e o
    /// vigia somem em até 5 s, mesmo com um filho alheio do app ainda vivo.
    #[cfg(unix)]
    fn app_morto_leva_o_ssh_junto(sinal: rustix::process::Signal) {
        let pasta = tempfile::tempdir().unwrap();
        let auxiliar = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tunnel::tests::processo_auxiliar_do_app", "--nocapture"])
            .env("MYGUI_TESTE_AUXILIAR", pasta.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut limpeza = Limpeza { auxiliar, pids: Vec::new() };
        // cada leitura entra na guarda logo depois: se a seguinte falhar, o que já saiu é morto mesmo assim
        let ssh_filho = esperar_numeros(&pasta.path().join("ssh"));
        limpeza.pids.extend(&ssh_filho);
        let app = esperar_numeros(&pasta.path().join("app"));
        limpeza.pids.extend(&app);
        let (ssh, filho, vigia, alheio) = (ssh_filho[0], ssh_filho[1], app[0], app[1]);
        let auxiliar = rustix::process::Pid::from_raw(limpeza.auxiliar.id() as i32).unwrap();
        rustix::process::kill_process(auxiliar, sinal).unwrap();
        _ = limpeza.auxiliar.wait();
        esperar_morto(ssh, "o ssh falso");
        esperar_morto(filho, "o filho do ssh falso");
        esperar_morto(vigia, "o vigia");
        assert!(vivo(alheio), "o filho alheio do app morreu junto: o teste não provou o que devia");
    }

    #[cfg(unix)]
    #[test]
    fn ssh_morre_com_o_app_morto_por_sigkill() {
        app_morto_leva_o_ssh_junto(rustix::process::Signal::KILL);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_morre_com_o_app_morto_por_sigterm() {
        app_morto_leva_o_ssh_junto(rustix::process::Signal::TERM);
    }

    #[cfg(unix)]
    #[test]
    fn fechamento_normal_nao_deixa_ssh_nem_vigia() {
        let pasta = tempfile::tempdir().unwrap();
        let ouvinte = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let porta = ouvinte.local_addr().unwrap().port();
        let tunel =
            abrir(&chave("ssh-teste-fechar"), porta, &ssh_com_filho(pasta.path().join("ssh")), Path::new("/nao-usado"))
                .unwrap();
        let ssh_filho = esperar_numeros(&pasta.path().join("ssh"));
        let vigia = tunel.vigia.0.id();
        assert!(vivo(vigia), "o vigia devia estar de pé enquanto o túnel está aberto");
        drop(tunel);
        esperar_morto(ssh_filho[0], "o ssh falso");
        esperar_morto(ssh_filho[1], "o filho do ssh falso");
        esperar_morto(vigia, "o vigia");
        drop(ouvinte);
    }

    /// O `ssh` que sai com erro (sem abrir o túnel) também não deixa vigia nem grupo para trás.
    #[cfg(unix)]
    #[test]
    fn ssh_que_falha_nao_deixa_vigia_para_tras() {
        let pasta = tempfile::tempdir().unwrap();
        // o pid do ssh e o do grupo (o vigia) saem antes da falha
        let corpo = "echo \"$$ $(ps -o pgid= -p $$)\" > \"$MYGUI_TESTE_PIDS\"\n\
                     echo 'ssh: connect to host bastion port 22: Connection refused' >&2\n\
                     exit 255";
        let mut ssh = fake_ssh(corpo);
        ssh.env("MYGUI_TESTE_PIDS", pasta.path().join("ssh"));
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        let resultado = spawn(ssh, &key, free_port().unwrap(), Duration::from_secs(5), Modo::Lote);
        assert!(matches!(resultado, Err(Falha::Outra(_))), "a falha do ssh devia virar erro de túnel");
        let ssh_grupo = esperar_numeros(&pasta.path().join("ssh"));
        esperar_morto(ssh_grupo[0], "o ssh falso");
        esperar_morto(ssh_grupo[1], "o vigia");
    }

    /// Tira do mapa os túneis dos testes, mesmo se uma asserção falhar (`fechar` é no-op para o que já saiu).
    #[cfg(unix)]
    struct FecharAoSair(Vec<&'static str>);

    #[cfg(unix)]
    impl Drop for FecharAoSair {
        fn drop(&mut self) {
            for dest in &self.0 {
                fechar(dest, "db.interno", 3306);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn fechar_um_tunel_nao_derruba_o_outro() {
        let pasta = tempfile::tempdir().unwrap();
        let chave_de = |dest: &str| Key { dest: dest.into(), host: "db.interno".into(), port: 3306 };
        let (a, b) = ("ssh-teste-dois-a", "ssh-teste-dois-b");
        let _limpeza = FecharAoSair(vec![a, b]);
        let ouvinte_a = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ouvinte_b = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let tunel_a = abrir(
            &chave_de(a),
            ouvinte_a.local_addr().unwrap().port(),
            &ssh_com_filho(pasta.path().join("a")),
            Path::new("/nao-usado"),
        )
        .unwrap();
        let tunel_b = abrir(
            &chave_de(b),
            ouvinte_b.local_addr().unwrap().port(),
            &ssh_com_filho(pasta.path().join("b")),
            Path::new("/nao-usado"),
        )
        .unwrap();
        let (vigia_a, vigia_b) = (tunel_a.vigia.0.id(), tunel_b.vigia.0.id());
        let pids_a = esperar_numeros(&pasta.path().join("a"));
        let pids_b = esperar_numeros(&pasta.path().join("b"));
        tunnels().get_or_insert_with(HashMap::new).insert(chave_de(a), tunel_a);
        tunnels().get_or_insert_with(HashMap::new).insert(chave_de(b), tunel_b);

        fechar(a, "db.interno", 3306);
        esperar_morto(pids_a[0], "o ssh do túnel fechado");
        esperar_morto(pids_a[1], "o filho do túnel fechado");
        esperar_morto(vigia_a, "o vigia do túnel fechado");
        // um tempo para o fechamento do primeiro ainda atingir o segundo, se fosse atingir
        std::thread::sleep(Duration::from_millis(300));
        assert!(vivo(pids_b[0]), "fechar um túnel derrubou o ssh do outro");
        assert!(vivo(pids_b[1]), "fechar um túnel derrubou o filho do ssh do outro");
        assert!(vivo(vigia_b), "fechar um túnel derrubou o vigia do outro");

        fechar(b, "db.interno", 3306);
        esperar_morto(pids_b[0], "o ssh do segundo túnel");
        esperar_morto(vigia_b, "o vigia do segundo túnel");
    }
}
