//! Senha do cofre do sistema para o servidor MCP (#41). O `--mcp` não carrega o GPUI: quando uma
//! ferramenta vai conectar numa conexão sem senha no `~/.myclirc`, o servidor inicia, só então, um
//! processo filho curto deste mesmo executável (`--cofre-filho`, fora da ajuda). O filho lê a senha
//! com a mesma chave e as mesmas regras da janela (`mygui_db::vault`) e a devolve pela saída padrão,
//! para o pai. Nunca por argumento, variável de ambiente ou arquivo.
//!
//! O filho recusa rodar com terminal na entrada ou na saída, confere antes de ler que a conexão está
//! salva e não é de Produção, e sai quando o pai fecha a entrada (mesmo se o pai morrer) ou quando
//! estoura o próprio limite. O pai só lê: nunca grava, troca nem apaga nada no cofre.
use std::fmt;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use mygui_db::{saved, state_file, vault};

use crate::mcp;

/// Argumento do modo interno do filho (fora da ajuda, #41).
pub const FLAG: &str = "--cofre-filho";
/// Tempo que o servidor MCP espera o cofre, desbloqueio incluso, antes de responder que não conseguiu.
/// Fica abaixo do que um cliente MCP costuma esperar por uma chamada de ferramenta (não confirmado).
pub const LIMITE: Duration = Duration::from_secs(20);
/// Limite próprio do filho: segunda barreira, se o pai não conseguir matá-lo a tempo.
const LIMITE_FILHO: Duration = Duration::from_secs(30);
/// Teto (bytes) da resposta do filho: a senha de um banco cabe com folga.
const MAX_RESPOSTA: usize = 64 * 1024;
/// Código de saída do filho quando recusa antes de ler (Produção, conexão não salva, estado ilegível).
const SAIDA_RECUSA: i32 = 3;
/// Código de saída do filho quando o cofre não respondeu ou a resposta não pôde ser escrita.
const SAIDA_FALHA: i32 = 4;

/// Por que o cofre não entregou a senha. "Não há senha guardada" não é falha: é `Ok(None)`.
#[derive(Debug, thiserror::Error)]
pub enum FalhaCofre {
    #[error("o cofre do sistema não respondeu a tempo (pode estar trancado)")]
    Demorou,
    #[error("{0}")]
    Indisponivel(String),
}

/// A entrada do cofre de uma conexão: o dono (`usuário@host:porta`) e a senha em bytes.
pub struct Guardada {
    pub dono: String,
    pub senha: Vec<u8>,
}

/// `Debug` nunca mostra a senha (ele pode parar num log ou numa mensagem de erro).
impl fmt::Debug for Guardada {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guardada").field("dono", &self.dono).field("senha", &"***").finish()
    }
}

/// Onde o servidor MCP lê as senhas guardadas: o processo filho na prática, um cofre falso nos testes.
/// Só leitura. Quem chama já conferiu que a conexão é salva e não é de Produção.
pub trait Cofre {
    /// A senha guardada da conexão `alias`. `Ok(None)` quando não há nenhuma; `Err` quando o cofre
    /// não respondeu (trancado, desbloqueio cancelado, sem serviço de cofre).
    fn ler(&mut self, alias: &str) -> Result<Option<Guardada>, FalhaCofre>;
}

/// Lê o cofre por um processo filho deste executável, a cada leitura: o servidor não guarda senha.
pub struct Filho {
    exe: Option<PathBuf>,
}

impl Filho {
    /// `exe` é o caminho deste programa; sem ele (raro), toda leitura é recusada com o motivo.
    pub fn new(exe: Option<PathBuf>) -> Self {
        Filho { exe }
    }
}

impl Cofre for Filho {
    fn ler(&mut self, alias: &str) -> Result<Option<Guardada>, FalhaCofre> {
        let Some(exe) = &self.exe else {
            return Err(FalhaCofre::Indisponivel("não sei onde está o programa para ler o cofre".into()));
        };
        let mut cmd = Command::new(exe);
        cmd.arg(FLAG);
        ler_com(cmd, alias, LIMITE)
    }
}

/// Roda `cmd` (o filho, ou um substituto nos testes): manda o `alias` pela entrada e lê a resposta
/// (`dono`, quebra de linha, senha) pela saída, com teto de tempo. Ao voltar, o processo já foi
/// colhido; estourado o prazo, é morto antes de voltar.
pub fn ler_com(mut cmd: Command, alias: &str, limite: Duration) -> Result<Option<Guardada>, FalhaCofre> {
    let prazo = Instant::now() + limite;
    let indisponivel = |motivo: &str| FalhaCofre::Indisponivel(motivo.to_string());
    let mut filho = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| indisponivel("não consegui iniciar a leitura do cofre"))?;
    // a entrada fica aberta até o fim: o filho sai quando ela fecha (ver `aguardar_fechamento`)
    let mut entrada = filho.stdin.take();
    if let Some(entrada) = entrada.as_mut() {
        _ = entrada.write_all(format!("{alias}\n").as_bytes()).and_then(|()| entrada.flush());
    }
    // a leitura da saída tem a sua thread: o prazo vale mesmo com um filho que não fecha a saída
    let (tx, rx) = mpsc::channel();
    if let Some(saida) = filho.stdout.take() {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let lido = saida.take(MAX_RESPOSTA as u64 + 1).read_to_end(&mut bytes).map(|_| bytes);
            _ = tx.send(lido);
        });
    }
    let bytes = match rx.recv_timeout(prazo.saturating_duration_since(Instant::now())) {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            matar(&mut filho);
            return Err(indisponivel("a resposta do cofre não pôde ser lida"));
        }
        Err(RecvTimeoutError::Timeout) => {
            matar(&mut filho);
            return Err(FalhaCofre::Demorou);
        }
        Err(RecvTimeoutError::Disconnected) => {
            matar(&mut filho);
            return Err(indisponivel("a leitura do cofre foi interrompida"));
        }
    };
    if bytes.len() > MAX_RESPOSTA {
        matar(&mut filho);
        return Err(indisponivel("a resposta do cofre é grande demais"));
    }
    let status = loop {
        match filho.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < prazo => thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                matar(&mut filho);
                return Err(FalhaCofre::Demorou);
            }
            Err(_) => {
                matar(&mut filho);
                return Err(indisponivel("não consegui conferir o fim da leitura do cofre"));
            }
        }
    };
    if !status.success() {
        let codigo = status.code().map_or_else(|| "sem código".to_string(), |c| c.to_string());
        return Err(indisponivel(&format!("o cofre do sistema recusou ou não respondeu (código {codigo})")));
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    // o motivo não repete os bytes: a senha nunca entra numa mensagem de erro
    let formato = "a resposta do cofre está fora do formato esperado";
    let quebra = bytes.iter().position(|&b| b == b'\n').ok_or_else(|| indisponivel(formato))?;
    let dono = String::from_utf8(bytes[..quebra].to_vec()).map_err(|_| indisponivel(formato))?;
    Ok(Some(Guardada { dono, senha: bytes[quebra + 1..].to_vec() }))
}

fn matar(filho: &mut Child) {
    _ = filho.kill();
    _ = filho.wait();
}

/// As checagens que o filho faz antes de qualquer leitura: a conexão tem de estar salva no
/// `~/.myclirc`, não ser de Produção, e o `state.json` ter de ser legível (sem ele não se sabe o que
/// esconder). Devolve a chave do cofre, a mesma da janela.
pub fn preparar(alias: &str, myclirc: Option<&Path>, state: Option<&Path>) -> Result<String, String> {
    let state = state.ok_or("não há HOME, então não sei se a conexão é de Produção")?;
    if mcp::conexoes_de_producao(state)?.contains(alias) {
        return Err("a conexão é de Produção".into());
    }
    let salva = myclirc.map(saved::load).unwrap_or_default().iter().any(|s| s.alias == alias);
    if !salva {
        return Err("a conexão não está salva no ~/.myclirc".into());
    }
    Ok(vault::key(alias))
}

/// O processo filho (`--cofre-filho`): lê o alias da entrada, faz as checagens, pede a senha ao GPUI
/// sem janela e a escreve na saída, para o pai. Devolve o código de saída.
pub fn run_filho() -> i32 {
    // a saída é o canal de volta para o pai: um terminal ali seria uma senha impressa na tela
    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return SAIDA_RECUSA;
    }
    // a vigilância vem antes de qualquer espera, para que nem a leitura do alias fique presa
    vigiar_limite(LIMITE_FILHO, || std::process::exit(SAIDA_FALHA));
    // o lock da entrada é solto logo depois da linha: ele não é `Send`, e o buffer é global, então
    // o que sobrar dele fica para `aguardar_fechamento`
    let mut alias = String::new();
    if io::stdin().lock().read_line(&mut alias).is_err() {
        return SAIDA_RECUSA;
    }
    let myclirc = saved::myclirc_path();
    let chave = match preparar(alias.trim_end_matches(['\r', '\n']), myclirc.as_deref(), state_file::path().as_deref())
    {
        Ok(chave) => chave,
        Err(_) => return SAIDA_RECUSA,
    };
    // o pai segura a entrada aberta: quando ela fecha (o pai saiu, mesmo morto), o filho sai
    aguardar_fechamento(io::stdin(), || std::process::exit(SAIDA_FALHA));
    ler_no_gpui(chave)
}

/// Lê a senha `chave` com o GPUI sem janela e a escreve na saída, para o pai. O processo termina na própria
/// leitura: não há laço de janela a esperar.
fn ler_no_gpui(chave: String) -> i32 {
    gpui_kit::platform::headless().run(move |cx| {
        let leitura = cx.read_credentials(&chave);
        cx.spawn(async move |_| {
            let codigo = match leitura.await {
                Ok(Some((dono, senha))) => escrever(&dono, &senha),
                Ok(None) => 0,
                Err(_) => SAIDA_FALHA,
            };
            std::process::exit(codigo)
        })
        .detach();
    });
    SAIDA_FALHA
}

/// Escreve a resposta na saída padrão. Devolve o código de saída.
fn escrever(dono: &str, senha: &[u8]) -> i32 {
    match grava(&mut io::stdout().lock(), dono, senha) {
        Ok(()) => 0,
        Err(_) => SAIDA_FALHA,
    }
}

/// O formato da resposta: o dono, uma quebra de linha e a senha, sem nada depois.
fn grava(saida: &mut impl Write, dono: &str, senha: &[u8]) -> io::Result<()> {
    saida.write_all(dono.as_bytes())?;
    saida.write_all(b"\n")?;
    saida.write_all(senha)?;
    saida.flush()
}

/// Chama `ao_fechar` quando a entrada chega ao fim: o pai fechou a ponta de escrita, mesmo morto.
fn aguardar_fechamento(mut entrada: impl Read + Send + 'static, ao_fechar: impl FnOnce() + Send + 'static) {
    thread::spawn(move || {
        let mut lixo = [0u8; 64];
        loop {
            match entrada.read(&mut lixo) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        ao_fechar();
    });
}

/// Chama `ao_estourar` depois de `limite`. A thread não é esperada: o processo sai antes dela.
fn vigiar_limite(limite: Duration, ao_estourar: impl FnOnce() + Send + 'static) {
    thread::spawn(move || {
        thread::sleep(limite);
        ao_estourar();
    });
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use mygui_db::state_file::Environment;

    use super::*;

    /// Pasta temporária só deste teste, com um `~/.myclirc` e um `state.json` (ainda sem marcas).
    fn dir(rc: &str) -> (PathBuf, PathBuf) {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "mygui-cofre-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let myclirc = d.join(".myclirc");
        fs::write(&myclirc, rc).unwrap();
        (myclirc, d.join("state.json"))
    }

    const RC: &str = "[alias_dsn]\nlocal = mysql://root@127.0.0.1:1/demo\n";

    #[test]
    fn preparar_devolve_a_chave_da_janela_so_para_conexao_salva() {
        let (myclirc, state) = dir(RC);
        assert_eq!(preparar("local", Some(&myclirc), Some(&state)).unwrap(), "my-gui://local");
        // alias fora do ~/.myclirc não vira chave: não dá para ler as chaves de IA (`my-gui://ai/…`)
        assert!(preparar("ai/anthropic", Some(&myclirc), Some(&state)).is_err());
        assert!(preparar("local", None, Some(&state)).is_err());
    }

    #[test]
    fn preparar_recusa_producao_e_estado_ilegivel() {
        let (myclirc, state) = dir(RC);
        state_file::set_protection(&state, None, "local", false, Environment::Production).unwrap();
        let e = preparar("local", Some(&myclirc), Some(&state)).unwrap_err();
        assert!(e.contains("Produção"), "{e}");
        let (myclirc, state) = dir(RC);
        fs::write(&state, "{ truncado").unwrap();
        assert!(preparar("local", Some(&myclirc), Some(&state)).is_err());
        assert!(preparar("local", Some(&myclirc), None).is_err(), "sem HOME, recusa");
    }

    #[test]
    fn a_resposta_do_filho_tem_so_o_dono_e_a_senha() {
        let mut saida = Vec::new();
        grava(&mut saida, "root@h:3306", b"s3nha-sintetica").unwrap();
        assert_eq!(saida, b"root@h:3306\ns3nha-sintetica");
    }

    #[test]
    fn guardada_nao_mostra_a_senha_no_debug() {
        let g = Guardada { dono: "root@h:3306".into(), senha: b"s3nha-sintetica".to_vec() };
        let texto = format!("{g:?}");
        assert!(texto.contains("root@h:3306") && !texto.contains("s3nha"), "{texto}");
    }

    #[test]
    fn aguardar_fechamento_chama_quando_o_pai_fecha_a_entrada() {
        let (leitor, escritor) = io::pipe().unwrap();
        let (tx, rx) = mpsc::channel();
        aguardar_fechamento(leitor, move || _ = tx.send(()));
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "a entrada ainda está aberta");
        drop(escritor);
        rx.recv_timeout(Duration::from_secs(5)).expect("o fechamento não foi visto");
    }

    /// Um substituto do filho: `sh` com o script dado (o alias da entrada é ignorado).
    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script);
        cmd
    }

    #[cfg(unix)]
    #[test]
    fn ler_com_le_dono_e_senha_pela_saida() {
        let g = ler_com(sh("printf 'root@h:3306\\ns3nha-sintetica'"), "local", LIMITE).unwrap().unwrap();
        assert_eq!((g.dono.as_str(), g.senha.as_slice()), ("root@h:3306", b"s3nha-sintetica".as_slice()));
        // senha com quebra de linha: só a primeira separa o dono
        let g = ler_com(sh("printf 'root@h:3306\\nlinha1\\nlinha2'"), "local", LIMITE).unwrap().unwrap();
        assert_eq!(g.senha, b"linha1\nlinha2");
    }

    #[cfg(unix)]
    #[test]
    fn ler_com_sem_saida_e_sem_senha_nao_e_erro() {
        assert!(ler_com(sh("exit 0"), "local", LIMITE).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn ler_com_codigo_de_erro_ou_resposta_ruim_e_indisponivel() {
        // `\377` é octal (o `printf` do sh não tem `\x`): um byte que não é UTF-8
        for script in ["exit 4", "printf 'semquebra'", "printf '\\377\\nx'", "head -c 70000 /dev/zero"] {
            let r = ler_com(sh(script), "local", LIMITE);
            assert!(matches!(r, Err(FalhaCofre::Indisponivel(_))), "{script}: {r:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn demora_alem_do_limite_mata_o_filho() {
        let pidfile = dir(RC).0.with_file_name("pid");
        let script = "echo $$ > \"$0\"; exec sleep 30";
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script).arg(&pidfile);
        let inicio = Instant::now();
        let r = ler_com(cmd, "local", Duration::from_millis(500));
        assert!(matches!(r, Err(FalhaCofre::Demorou)), "{r:?}");
        assert!(inicio.elapsed() < Duration::from_secs(10), "não respeitou o limite");
        // o filho foi morto e colhido: o pid não existe mais
        let pid = fs::read_to_string(&pidfile).unwrap().trim().to_string();
        let vivo = Command::new("kill").args(["-0", &pid]).stderr(Stdio::null()).status().unwrap().success();
        assert!(!vivo, "o filho ficou vivo depois da leitura");
    }
}

/// Um cofre falso para os testes do servidor (`mcp.rs`): conta as leituras e devolve a resposta dada.
#[cfg(test)]
pub(crate) mod falso {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{Cofre, FalhaCofre, Guardada};

    pub(crate) struct Falso {
        pub leituras: Arc<AtomicUsize>,
        pub resposta: Resposta,
    }

    #[derive(Clone, Copy)]
    pub(crate) enum Resposta {
        Nada,
        Senha(&'static str, &'static str),
        Demorou,
        Falha,
    }

    impl Cofre for Falso {
        fn ler(&mut self, _alias: &str) -> Result<Option<Guardada>, FalhaCofre> {
            self.leituras.fetch_add(1, Ordering::SeqCst);
            match self.resposta {
                Resposta::Nada => Ok(None),
                Resposta::Senha(dono, senha) => {
                    Ok(Some(Guardada { dono: dono.into(), senha: senha.as_bytes().to_vec() }))
                }
                Resposta::Demorou => Err(FalhaCofre::Demorou),
                Resposta::Falha => Err(FalhaCofre::Indisponivel("o cofre do sistema recusou ou não respondeu".into())),
            }
        }
    }
}
