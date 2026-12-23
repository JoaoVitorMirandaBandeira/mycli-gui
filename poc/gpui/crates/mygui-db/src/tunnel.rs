//! Túnel SSH (#29): o `ssh` do sistema (OpenSSH) com `-L`, em vez de uma biblioteca SSH embutida.
//! O destino é um host do `~/.ssh/config` (ProxyJump, porta, usuário e chave vêm de lá) ou
//! `usuário@bastion`. Um túnel por (destino, host do banco, porta), reaproveitado entre as abas;
//! se o `ssh` morreu (VPN caiu, servidor fechou), o próximo `connect` abre outro.
//! O `ssh` é filho do app: [`close_all`] encerra todos ao sair, e o `Drop` de cada um também.
use std::collections::HashMap;
use std::io::Read as _;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{DbError, DbResult};

/// Quanto esperar o `ssh` autenticar e abrir a porta local (ProxyJump de dois saltos incluso).
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    dest: String,
    host: String,
    port: u16,
}

struct Tunnel {
    child: Child,
    local_port: u16,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(group) = rustix::process::Pid::from_raw(self.child.id() as i32) {
            // O ProxyJump cria outros processos ssh no mesmo grupo do túnel.
            _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        _ = self.child.kill();
        _ = self.child.wait();
    }
}

static TUNNELS: Mutex<Option<HashMap<Key, Tunnel>>> = Mutex::new(None);

/// Ligada ao fechar o app (ver `close_all`): nenhum túnel novo abre depois disso. Um `ssh` aberto
/// depois do fechamento ficaria órfão, como o de um `KILL QUERY` ainda em curso.
static SAINDO: AtomicBool = AtomicBool::new(false);

fn tunnels() -> MutexGuard<'static, Option<HashMap<Key, Tunnel>>> {
    TUNNELS.lock().unwrap_or_else(|e| e.into_inner())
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
pub fn close_all() {
    let mut guard = tunnels();
    SAINDO.store(true, Ordering::SeqCst);
    guard.take();
}

/// Encerra o túnel desse trio, se houver um aberto. Quem ainda usa o trio abre outro na próxima
/// conexão: só chame quando nenhum destino aberto depende dele.
pub fn fechar(dest: &str, host: &str, port: u16) {
    let key = Key { dest: dest.into(), host: host.into(), port };
    if let Some(map) = tunnels().as_mut() {
        map.remove(&key);
    }
}

/// Os argumentos do `ssh`: só encaminhamento (`-N`), sem perguntar nada no terminal
/// (`BatchMode`: chave sem frase ou no agente), falha se a porta não abrir e cai junto com a rede.
fn args(key: &Key, local_port: u16) -> Vec<String> {
    let host = if key.host.contains(':') { format!("[{}]", key.host) } else { key.host.clone() };
    let mut args: Vec<String> = ["-N", "-T"].map(String::from).into();
    for opt in [
        "ExitOnForwardFailure=yes",
        "BatchMode=yes",
        "ControlMaster=no",
        "ControlPath=none",
        "ConnectTimeout=10",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
    ] {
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
    spawn(Command::new("ssh"), key, free_port()?, READY_TIMEOUT)
}

/// Inicia `cmd` (o `ssh`) e espera a porta local responder, ou o processo sair com erro.
fn spawn(mut cmd: Command, key: &Key, local_port: u16, timeout: Duration) -> DbResult<Tunnel> {
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd
        .args(args(key, local_port))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| DbError::Tunnel(format!("não foi possível iniciar o ssh: {e}")))?;
    let mut tunnel = Tunnel { child, local_port };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, local_port));
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(status)) = tunnel.child.try_wait() {
            let mut stderr = String::new();
            if let Some(mut err) = tunnel.child.stderr.take() {
                _ = err.read_to_string(&mut stderr);
            }
            let detail = stderr.trim();
            let detail = if detail.is_empty() { status.to_string() } else { detail.to_string() };
            return Err(DbError::Tunnel(format!("o túnel SSH via {} falhou: {detail}", key.dest)));
        }
        if TcpStream::connect_timeout(&addr, POLL).is_ok() {
            // o stderr não é mais lido: descartar evita que o `ssh` trave com o pipe cheio
            drop(tunnel.child.stderr.take());
            return Ok(tunnel);
        }
        if Instant::now() >= deadline {
            return Err(DbError::Tunnel(format!("o túnel SSH via {} não abriu em {}s", key.dest, timeout.as_secs())));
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
        let a = args(&key, 40000);
        assert_eq!(&a[..2], ["-N", "-T"]);
        assert!(a.iter().any(|s| s == "ExitOnForwardFailure=yes"));
        assert!(a.iter().any(|s| s == "BatchMode=yes"));
        let l = a.iter().position(|s| s == "-L").unwrap();
        assert_eq!(a[l + 1], "127.0.0.1:40000:db.interno:3306");
        assert_eq!(&a[a.len() - 2..], ["--", "bastion"]);
        let v6 = Key { host: "::1".into(), ..key };
        assert!(args(&v6, 1).contains(&"127.0.0.1:1:[::1]:3306".to_string()));
    }

    /// Um `ssh` de mentira: `sh -c corpo`, recebendo os argumentos do `ssh` em `$1...`.
    #[cfg(unix)]
    fn fake_ssh(body: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", body, "ssh"]);
        cmd
    }

    #[cfg(unix)]
    #[test]
    fn falha_do_ssh_chega_ao_usuario() {
        let ssh = fake_ssh("echo 'bastion: Permission denied (publickey).' >&2; exit 255");
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        let err = spawn(ssh, &key, free_port().unwrap(), Duration::from_secs(5)).err().unwrap();
        let msg = err.to_string();
        assert!(msg.contains("via bastion") && msg.contains("Permission denied"), "{msg}");
        assert!(err.is_connectivity_error());
    }

    #[cfg(unix)]
    #[test]
    fn tunel_pronto_quando_a_porta_responde_e_morre_no_drop() {
        let ssh = fake_ssh("exec sleep 30");
        // a porta "do ssh" fica com o teste: responde como se o encaminhamento estivesse aberto
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = Key { dest: "bastion".into(), host: "db".into(), port: 3306 };
        let mut tunnel = spawn(ssh, &key, port, Duration::from_secs(5)).unwrap();
        assert_eq!(tunnel.local_port, port);
        assert!(matches!(tunnel.child.try_wait(), Ok(None)), "o ssh deveria seguir vivo");
        let pid = tunnel.child.id();
        drop(tunnel);
        let alive = Command::new("kill").args(["-0", &pid.to_string()]).status().unwrap().success();
        assert!(!alive, "o ssh ficou órfão após o Drop");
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
        let tunnel = spawn(ssh, &key, listener.local_addr().unwrap().port(), Duration::from_secs(2)).unwrap();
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
        let err = spawn(ssh, &key, free_port().unwrap(), Duration::from_millis(300)).err().unwrap();
        assert!(err.to_string().contains("não abriu"), "{err}");
    }

    #[test]
    fn destino_invalido_nao_executa_nada() {
        let err = local_port("-oProxyCommand=touch /tmp/x", "h", 3306).unwrap_err();
        assert!(err.to_string().contains("inválido"), "{err}");
    }
}
