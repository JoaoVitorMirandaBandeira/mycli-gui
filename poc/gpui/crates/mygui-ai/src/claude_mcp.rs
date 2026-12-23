//! Conexão do my-gui ao Claude Code (#41): `claude mcp get|add|remove` com escopo de usuário. O app
//! nunca edita os arquivos de configuração do Claude; quem grava é o próprio `claude`.
//!
//! Cada chamada roda sem shell (argumentos separados), sem `stdin`, com `NO_COLOR` e na pasta pessoal
//! (um `.mcp.json` de projeto não entra na conta). Tem teto de tempo, e o processo filho é encerrado
//! se o teto estourar, se quem chama cancelar ou no `close_all` ao fechar o app, como os CLIs de IA.
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mygui_core::redact::redact;

use crate::cli::{Cancel, ChildGuard, ChildSlot, register_active};

/// Nome da entrada no Claude Code.
pub const SERVER: &str = "my-gui";
/// Teto de tempo de cada chamada ao `claude`.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Quanto de saída de cada canal o app guarda (o resto é lido e descartado).
const MAX_OUTPUT: u64 = 16 * 1024;
/// Quanto da saída de uma falha vai adiante (para classificar e para mostrar o resumo).
const OUTPUT_CHARS: usize = 4000;
/// Intervalo em que o app confere se o `claude` terminou.
const POLL: Duration = Duration::from_millis(25);
/// Quanto o app espera a saída depois que o `claude` terminou (um neto pode segurar o cano).
const DRAIN_WAIT: Duration = Duration::from_millis(500);

/// Falha de uma chamada ao `claude`. A mensagem é a do próprio Claude Code, sem senha.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaudeMcpError {
    /// `cause`: o erro do sistema (`io::Error`), como texto (o tipo não é `Clone`/`Eq`).
    #[error("não consegui iniciar o Claude Code em “{cli}”: {cause}")]
    Spawn { cli: String, cause: String },
    #[error("o Claude Code não respondeu a tempo e foi encerrado")]
    Timeout,
    #[error("cancelado")]
    Cancelled,
    /// `summary`: a linha que vai para a tela (a de erro, ou a última). `output`: a saída inteira, para
    /// classificar (as duas já passaram por `redact`, antes de qualquer corte).
    #[error("{summary}")]
    Failed { summary: String, output: String },
}

/// Estado da entrada `my-gui` no Claude Code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    Registered,
    /// O Claude Code respondeu que não há entrada com esse nome.
    Absent,
    /// Não deu para saber (o texto diz por quê). Não se trata como ausente.
    Unknown(String),
}

/// O que `connect` fez.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connect {
    Added,
    /// A entrada já existia: nada foi alterado.
    AlreadyRegistered,
}

/// Os argumentos de `claude mcp get`.
pub fn get_args() -> Vec<String> {
    vec!["mcp".into(), "get".into(), SERVER.into()]
}

/// Os argumentos de `claude mcp add`: escopo de usuário e, depois do `--`, o programa com `--mcp`.
pub fn add_args(program: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["mcp", "add", "--scope", "user", SERVER, "--"].map(String::from).into();
    args.extend(program.iter().cloned());
    args.push("--mcp".into());
    args
}

/// Os argumentos de `claude mcp remove`, no mesmo escopo de usuário do `add`.
pub fn remove_args() -> Vec<String> {
    ["mcp", "remove", SERVER, "--scope", "user"].map(String::from).into()
}

/// O comando como vai para a tela e para a área de transferência: pronto para colar no terminal.
pub fn command_text(program: &[String]) -> String {
    std::iter::once("claude".to_string())
        .chain(add_args(program))
        .map(|arg| shell_quote(&arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Aspas simples quando o argumento tem algo além de letras, números e `-_./:=+@%,`.
fn shell_quote(arg: &str) -> String {
    let plain = !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=+@%,".contains(c));
    if plain { arg.to_string() } else { format!("'{}'", arg.replace('\'', r"'\''")) }
}

/// Confere se a entrada `my-gui` existe no Claude Code (`claude mcp get my-gui`).
pub fn status(cli: &Path, timeout: Duration, cancel: &Cancel) -> Registration {
    match run(cli, &get_args(), timeout, cancel) {
        Ok(_) => Registration::Registered,
        // a classificação olha a saída inteira: um aviso antes da mensagem não muda o resultado
        Err(ClaudeMcpError::Failed { summary, output }) => {
            if output.to_ascii_lowercase().contains("no mcp server") {
                Registration::Absent
            } else {
                Registration::Unknown(summary)
            }
        }
        Err(e) => Registration::Unknown(e.to_string()),
    }
}

/// Conecta o my-gui ao Claude Code. Se a entrada já existe, não chama `add` (não substitui em
/// silêncio). Se não dá para saber se ela existe, também não chama: nada é alterado.
pub fn connect(cli: &Path, program: &[String], timeout: Duration, cancel: &Cancel) -> Result<Connect, ClaudeMcpError> {
    match status(cli, timeout, cancel) {
        Registration::Registered => return Ok(Connect::AlreadyRegistered),
        Registration::Absent => {}
        Registration::Unknown(msg) => {
            return Err(failed(&format!(
                "não consegui confirmar se o my-gui já está no Claude Code ({msg}). Nada foi alterado."
            )));
        }
    }
    run(cli, &add_args(program), timeout, cancel)?;
    Ok(Connect::Added)
}

/// Tira o my-gui do Claude Code (`claude mcp remove my-gui --scope user`).
pub fn disconnect(cli: &Path, timeout: Duration, cancel: &Cancel) -> Result<(), ClaudeMcpError> {
    run(cli, &remove_args(), timeout, cancel).map(|_| ())
}

/// Roda `cli` com `args` e devolve a saída padrão, sem as bordas, se terminar com sucesso.
pub fn run(cli: &Path, args: &[String], timeout: Duration, cancel: &Cancel) -> Result<String, ClaudeMcpError> {
    if cancel.is_cancelled() {
        return Err(ClaudeMcpError::Cancelled);
    }
    let mut child = Command::new(cli)
        .args(args)
        .current_dir(home_dir())
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ClaudeMcpError::Spawn { cli: cli.display().to_string(), cause: e.to_string() })?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    let slot: ChildSlot = Arc::new(Mutex::new(Some(child)));
    register_active(&slot);
    let guard = ChildGuard { slot: slot.clone() };
    if !cancel.attach(&slot) {
        guard.kill_and_wait();
        return Err(ClaudeMcpError::Cancelled);
    }

    let started = Instant::now();
    let status = loop {
        if cancel.is_cancelled() {
            guard.kill_and_wait();
            return Err(ClaudeMcpError::Cancelled);
        }
        // `try_wait` não bloqueia: o slot fica livre para `cancel` e `close_all` enquanto o processo roda
        let polled = match slot.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(child) => child.try_wait(),
            // `close_all` tirou o filho do slot ao fechar o app: isso é um cancelamento
            None => return Err(ClaudeMcpError::Cancelled),
        };
        match polled {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                guard.kill_and_wait();
                return Err(failed(&e.to_string()));
            }
        }
        if started.elapsed() >= timeout {
            guard.kill_and_wait();
            return Err(ClaudeMcpError::Timeout);
        }
        thread::sleep(POLL);
    };

    let out = receive(&stdout);
    let err = receive(&stderr);
    if status.success() {
        return Ok(String::from_utf8_lossy(&out).trim().to_string());
    }
    let combined = format!("{}\n{}", String::from_utf8_lossy(&err), String::from_utf8_lossy(&out));
    if combined.trim().is_empty() {
        return Err(failed(&format!("o Claude Code saiu com {status}")));
    }
    Err(failed(&combined))
}

/// Uma falha com o texto do `claude` sem senha: o texto passa por `redact` inteiro antes de qualquer
/// corte, para a URL nunca ser cortada no meio (e a parte da senha vazar).
fn failed(text: &str) -> ClaudeMcpError {
    let safe = redact(text);
    let summary = resumo(&safe).unwrap_or_else(|| "o Claude Code falhou sem mensagem".to_string());
    let output: String = safe.chars().take(OUTPUT_CHARS).collect();
    ClaudeMcpError::Failed { summary, output }
}

/// A linha que vai para a tela: a que começa com `Error` ou `error:` (a mensagem do Claude Code, que
/// pode vir depois de um aviso); sem ela, a última linha não vazia. Até 300 caracteres.
fn resumo(text: &str) -> Option<String> {
    let linhas: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    linhas
        .iter()
        .find(|l| l.starts_with("Error") || l.starts_with("error:"))
        .or_else(|| linhas.last())
        .map(|l| l.chars().take(300).collect())
}

/// Lê um cano em segundo plano: guarda até `MAX_OUTPUT` e segue lendo até o fim, para o filho nunca
/// travar escrevendo numa saída cheia.
fn drain<R: io::Read + Send + 'static>(pipe: Option<R>) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            _ = (&mut pipe).take(MAX_OUTPUT).read_to_end(&mut buf);
            if buf.len() as u64 >= MAX_OUTPUT {
                sem_linha_cortada(&mut buf);
            }
            _ = io::copy(&mut pipe, &mut io::sink());
        }
        _ = tx.send(buf);
    });
    rx
}

/// Saída que encheu o teto pode ter parado no meio de uma linha (uma URL com senha, por exemplo):
/// fica só o que termina em quebra de linha.
fn sem_linha_cortada(buf: &mut Vec<u8>) {
    let fim = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    buf.truncate(fim);
}

fn receive(rx: &Receiver<Vec<u8>>) -> Vec<u8> {
    rx.recv_timeout(DRAIN_WAIT).unwrap_or_default()
}

/// A pasta pessoal, onde o `claude` roda (sem `.mcp.json` de projeto por perto).
fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn program() -> Vec<String> {
        vec!["/opt/My Apps/my-gui".into()]
    }

    #[test]
    fn argumentos_separados_com_escopo_de_usuario() {
        assert_eq!(
            add_args(&program()),
            ["mcp", "add", "--scope", "user", "my-gui", "--", "/opt/My Apps/my-gui", "--mcp"]
        );
        assert_eq!(remove_args(), ["mcp", "remove", "my-gui", "--scope", "user"]);
        assert_eq!(get_args(), ["mcp", "get", "my-gui"]);
    }

    #[test]
    fn comando_para_colar_cita_caminho_com_espaco_e_aspas() {
        assert_eq!(command_text(&program()), "claude mcp add --scope user my-gui -- '/opt/My Apps/my-gui' --mcp");
        assert_eq!(
            command_text(&["/home/o'brien/my-gui".into()]),
            "claude mcp add --scope user my-gui -- '/home/o'\\''brien/my-gui' --mcp"
        );
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn resumo_pega_a_linha_error_ou_a_ultima() {
        // com aviso antes e linha de erro depois
        assert_eq!(resumo("aviso: antigo\nError: sem acesso\ndica: entre de novo").unwrap(), "Error: sem acesso");
        assert_eq!(resumo("aviso\nerror: minúsculo").unwrap(), "error: minúsculo");
        // sem linha de erro: a última não vazia, com as linhas vazias do fim ignoradas
        assert_eq!(resumo("primeira\n\nsegunda\n\n  \n").unwrap(), "segunda");
        assert!(resumo(" \n\n").is_none());
        // “Erro:” em português não é o prefixo que o Claude Code usa: cai na última linha
        assert_eq!(resumo("Erro: x\naviso final").unwrap(), "aviso final");
    }

    #[test]
    fn resumo_mede_no_maximo_300_caracteres() {
        let longa = "x".repeat(500);
        assert_eq!(resumo(&format!("Error: {longa}")).unwrap().chars().count(), 300);
    }

    #[test]
    fn erro_com_senha_na_linha_de_erro_sai_redigido() {
        let ClaudeMcpError::Failed { summary, output } = failed("aviso\nError: falhou em mysql://u:segredo@h/db")
        else {
            panic!("esperado erro com mensagem");
        };
        assert!(!summary.contains("segredo") && !output.contains("segredo"), "{summary}");
        assert_eq!(summary, "Error: falhou em mysql://u:***@h/db");
    }

    #[test]
    fn saida_que_enche_o_teto_nao_deixa_linha_pela_metade() {
        let mut cheio = b"linha um\nmysql://u:seg".to_vec();
        sem_linha_cortada(&mut cheio);
        assert_eq!(cheio, b"linha um\n");
        let mut sem_quebra = b"tudo numa linha so".to_vec();
        sem_linha_cortada(&mut sem_quebra);
        assert!(sem_quebra.is_empty());
    }

    #[test]
    fn saida_cortada_no_teto_descarta_a_url_pela_metade() {
        // o teto cai logo depois de `mysql://u:seg`: sem o `@`, o `redact` não reconheceria a senha
        let mut dados = vec![b'a'; MAX_OUTPUT as usize - "\nmysql://u:seg".len()];
        dados.push(b'\n');
        let inteiras = dados.clone();
        dados.extend_from_slice(b"mysql://u:segredo@h/db\n");
        let guardado = receive(&drain(Some(io::Cursor::new(dados))));
        assert!(guardado == inteiras, "guardou {} bytes", guardado.len());
    }

    #[test]
    fn resumo_sai_do_texto_inteiro_nao_do_corte_da_saida() {
        // a linha de erro fica depois de 6000 caracteres: com a saída já cortada, ela se perderia
        let ClaudeMcpError::Failed { summary, output } =
            failed(&format!("{}Error: sem acesso", "aviso\n".repeat(1000)))
        else {
            panic!("esperado erro com mensagem");
        };
        assert_eq!(summary, "Error: sem acesso");
        assert_eq!(output.chars().count(), OUTPUT_CHARS);
    }

    #[cfg(unix)]
    mod com_executavel_falso {
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::PathBuf;

        use super::*;
        // mesma trava dos testes do `cli`: o `ETXTBSY` aparece se um teste fizer fork enquanto outro escreve o script
        use crate::cli::CLI_TEST_LOCK;

        /// Pasta de teste: some do `/tmp` quando o teste acaba, mesmo se falhar.
        struct Pasta(PathBuf);

        impl std::ops::Deref for Pasta {
            type Target = Path;

            fn deref(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for Pasta {
            fn drop(&mut self) {
                _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn pasta(nome: &str) -> Pasta {
            let dir = std::env::temp_dir().join(format!("mygui-claude-{nome}-{}", std::process::id()));
            _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Pasta(dir)
        }

        /// Um `claude` de mentira: um script `sh` com o corpo dado.
        fn falso(dir: &Path, corpo: &str) -> PathBuf {
            let path = dir.join("claude");
            std::fs::write(&path, format!("#!/bin/sh\n{corpo}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        fn sem_cancelamento() -> Cancel {
            Cancel::new()
        }

        #[test]
        fn saida_de_sucesso_volta_sem_as_bordas() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("sucesso");
            let cli = falso(&dir, "printf ' ok \\n'");
            assert_eq!(run(&cli, &get_args(), TIMEOUT, &sem_cancelamento()), Ok("ok".to_string()));
        }

        #[test]
        fn erro_mostra_a_mensagem_do_claude() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("erro");
            let cli = falso(&dir, "echo 'Erro: sem permissão' >&2\nexit 1");
            let Err(ClaudeMcpError::Failed { summary, output }) =
                run(&cli, &add_args(&program()), TIMEOUT, &sem_cancelamento())
            else {
                panic!("esperado erro do claude");
            };
            assert_eq!(summary, "Erro: sem permissão");
            assert!(output.contains("Erro: sem permissão"), "{output}");
        }

        #[test]
        fn erro_prefere_a_linha_error_ao_aviso_antes_dela() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("aviso_erro");
            let cli = falso(
                &dir,
                "echo 'aviso: versão antiga' >&2\necho 'Error: sem permissão' >&2\necho 'dica: rode o login' >&2\nexit 1",
            );
            let Err(ClaudeMcpError::Failed { summary, .. }) = run(&cli, &get_args(), TIMEOUT, &sem_cancelamento())
            else {
                panic!("esperado erro do claude");
            };
            assert_eq!(summary, "Error: sem permissão");
        }

        #[test]
        fn erro_sem_mensagem_diz_o_codigo() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("mudo");
            let cli = falso(&dir, "exit 3");
            let Err(ClaudeMcpError::Failed { summary, .. }) = run(&cli, &get_args(), TIMEOUT, &sem_cancelamento())
            else {
                panic!("esperado erro sem mensagem");
            };
            assert!(summary.contains("saiu com"), "{summary}");
        }

        #[test]
        fn aviso_antes_da_mensagem_de_ausente_ainda_conta_como_ausente() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("aviso");
            let cli = falso(
                &dir,
                "echo 'aviso: versão antiga' >&2\necho 'No MCP server found with name: my-gui' >&2\nexit 1",
            );
            assert_eq!(status(&cli, TIMEOUT, &sem_cancelamento()), Registration::Absent);
        }

        #[test]
        fn senha_some_antes_do_corte_da_mensagem() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("senha");
            // a URL começa perto do 300º caractere: cortar antes de redigir deixaria `mysql://u:seg` na tela
            let cli = falso(&dir, "head -c 290 /dev/zero | tr '\\0' a >&2\necho ' mysql://u:segredo@h/' >&2\nexit 1");
            let Err(ClaudeMcpError::Failed { summary, output }) = run(&cli, &get_args(), TIMEOUT, &sem_cancelamento())
            else {
                panic!("esperado erro do claude");
            };
            assert!(!summary.contains("segredo") && !output.contains("segredo"), "{output}");
            assert!(output.contains("***"), "{output}");
        }

        #[test]
        fn saida_grande_nao_trava_o_filho() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("grande");
            let cli = falso(&dir, "head -c 1000000 /dev/zero\nexit 0");
            let out = run(&cli, &get_args(), TIMEOUT, &sem_cancelamento()).unwrap();
            assert!(out.len() <= MAX_OUTPUT as usize, "{}", out.len());
        }

        #[test]
        fn demora_volta_no_prazo_e_mata_o_filho() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("demora");
            let pidfile = dir.join("pid");
            let cli = falso(&dir, &format!("echo $$ > '{}'\nexec sleep 30", pidfile.display()));
            let started = Instant::now();
            let got = run(&cli, &get_args(), Duration::from_millis(400), &sem_cancelamento());
            assert_eq!(got, Err(ClaudeMcpError::Timeout));
            assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
            let pid = std::fs::read_to_string(&pidfile).unwrap();
            assert!(!Path::new(&format!("/proc/{}", pid.trim())).exists(), "o filho ficou vivo");
        }

        #[test]
        fn ja_existe_nao_chama_add() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("existe");
            let log = dir.join("add.log");
            let cli = falso(
                &dir,
                &format!(
                    "case \"$1 $2\" in\n  \"mcp get\") echo 'my-gui: conectado'; exit 0 ;;\n  \"mcp add\") echo chamado >> '{}'; exit 0 ;;\nesac",
                    log.display()
                ),
            );
            let got = connect(&cli, &program(), TIMEOUT, &sem_cancelamento());
            assert_eq!(got, Ok(Connect::AlreadyRegistered));
            assert!(!log.exists(), "o add não pode rodar quando a entrada já existe");
        }

        #[test]
        fn ausente_chama_add_com_os_argumentos_certos() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("ausente");
            let log = dir.join("add.log");
            let cli = falso(
                &dir,
                &format!(
                    "case \"$1 $2\" in\n  \"mcp get\") echo 'No MCP server found with name: my-gui' >&2; exit 1 ;;\n  \"mcp add\") echo \"$@\" >> '{}'; exit 0 ;;\nesac",
                    log.display()
                ),
            );
            assert_eq!(connect(&cli, &program(), TIMEOUT, &sem_cancelamento()), Ok(Connect::Added));
            assert_eq!(
                std::fs::read_to_string(&log).unwrap(),
                "mcp add --scope user my-gui -- /opt/My Apps/my-gui --mcp\n"
            );
        }

        #[test]
        fn status_desconhecido_nao_conta_como_ausente_e_nao_chama_add() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("desconhecido");
            let log = dir.join("add.log");
            let cli = falso(
                &dir,
                &format!(
                    "case \"$1 $2\" in\n  \"mcp get\") echo 'falha estranha' >&2; exit 2 ;;\n  \"mcp add\") echo chamado >> '{}'; exit 0 ;;\nesac",
                    log.display()
                ),
            );
            assert_eq!(status(&cli, TIMEOUT, &sem_cancelamento()), Registration::Unknown("falha estranha".into()));
            let err = connect(&cli, &program(), TIMEOUT, &sem_cancelamento()).unwrap_err();
            assert!(err.to_string().contains("Nada foi alterado"), "{err}");
            assert!(!log.exists());
        }

        #[test]
        fn desconectar_chama_remove() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("remove");
            let log = dir.join("remove.log");
            let cli = falso(&dir, &format!("echo \"$@\" >> '{}'", log.display()));
            disconnect(&cli, TIMEOUT, &sem_cancelamento()).unwrap();
            assert_eq!(std::fs::read_to_string(&log).unwrap(), "mcp remove my-gui --scope user\n");
        }

        #[test]
        fn cancelar_encerra_o_filho_na_hora() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = pasta("cancela");
            let cli = falso(&dir, "exec sleep 30");
            let cancel = Arc::new(Cancel::new());
            let outro = cancel.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(200));
                outro.cancel();
            });
            let started = Instant::now();
            assert_eq!(run(&cli, &get_args(), TIMEOUT, &cancel), Err(ClaudeMcpError::Cancelled));
            assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        }

        #[test]
        fn executavel_que_nao_existe_da_erro_de_inicio() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let cli = Path::new("/caminho/que/nao/existe/claude");
            assert!(matches!(run(cli, &get_args(), TIMEOUT, &sem_cancelamento()), Err(ClaudeMcpError::Spawn { .. })));
        }

        #[test]
        fn erro_de_inicio_mostra_a_causa_do_sistema() {
            let _g = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let cli = Path::new("/caminho/que/nao/existe/claude");
            let err = run(cli, &get_args(), TIMEOUT, &sem_cancelamento()).unwrap_err();
            // “(os error 2)” é o ENOENT, que o Rust põe no fim de toda falha do sistema
            let text = err.to_string();
            assert!(text.contains("/caminho/que/nao/existe/claude") && text.contains("(os error 2)"), "{text}");
        }
    }
}
