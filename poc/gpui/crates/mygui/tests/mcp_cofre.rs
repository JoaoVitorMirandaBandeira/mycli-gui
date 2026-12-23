//! Ponta a ponta do cofre no `--mcp` (#41), só Linux: o GPUI sem janela começa no primeiro pedido de
//! senha e tenta o serviço de segredos pelo barramento de sessão. Nos testes, o barramento aponta para
//! um caminho temporário: sem socket (a falha chega logo) ou com um socket que aceita e não responde (a
//! leitura fica pendente). A casa, os dados e o barramento são temporários: o cofre desta máquina não é lido.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// Uma casa temporária com o `~/.myclirc` de `sem_senha` (sem senha no arquivo) e o `my-gui --mcp` nela.
/// O barramento aponta para `barramento`. Devolve o processo, a entrada e as linhas da saída.
fn iniciar(nome: &str, barramento: &Path) -> (PathBuf, Child, ChildStdin, Receiver<String>) {
    let casa = std::env::temp_dir().join(format!("mygui-mcp-cofre-{}-{nome}", std::process::id()));
    _ = fs::remove_dir_all(&casa);
    fs::create_dir_all(casa.join(".config").join("my-gui")).unwrap();
    fs::create_dir_all(casa.join(".local").join("share")).unwrap();
    fs::create_dir_all(casa.join("run")).unwrap();
    fs::write(casa.join(".myclirc"), "[alias_dsn]\nsem_senha = mysql://root@127.0.0.1:1/\n").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_my-gui"))
        .arg("--mcp")
        .env("HOME", &casa)
        .env("XDG_CONFIG_HOME", casa.join(".config"))
        .env("XDG_DATA_HOME", casa.join(".local").join("share"))
        .env("XDG_CACHE_HOME", casa.join(".cache"))
        .env("XDG_RUNTIME_DIR", casa.join("run"))
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", barramento.display()))
        .env_remove("SNAP")
        .env_remove("SNAP_REAL_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("executar my-gui --mcp");
    let entrada = child.stdin.take().unwrap();
    let saida = child.stdout.take().unwrap();
    let (linhas_tx, linhas_rx) = mpsc::channel();
    thread::spawn(move || {
        for linha in BufReader::new(saida).lines() {
            let Ok(linha) = linha else { break };
            if linhas_tx.send(linha).is_err() {
                break;
            }
        }
    });
    (casa, child, entrada, linhas_rx)
}

/// A chamada `list_databases` da conexão sem senha, com o `id` dado.
fn chamada(id: u32) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"list_databases","arguments":{{"connection":"sem_senha"}}}}}}"#
    )
}

/// Espera a resposta do `id` dado na saída do MCP.
fn resposta(linhas: &Receiver<String>, id: u32) -> String {
    let marca = format!("\"id\":{id},");
    loop {
        match linhas.recv_timeout(Duration::from_secs(60)) {
            Ok(linha) if linha.contains(&marca) => return linha,
            Ok(_) => {}
            Err(_) => panic!("o my-gui não respondeu ao pedido {id}"),
        }
    }
}

/// Espera o processo sair (até `prazo`); se não sai, mata e falha.
fn esperar_saida(child: &mut Child, prazo: Duration) -> std::process::ExitStatus {
    let fim = Instant::now() + prazo;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= fim {
            _ = child.kill();
            panic!("o my-gui não saiu depois da entrada fechada");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn pedido_de_senha_inicia_o_gpui_e_responde_com_a_falha_do_cofre() {
    // sem socket no barramento: o serviço de segredos não responde e a falha chega logo
    let barramento = std::env::temp_dir().join(format!("mygui-mcp-sem-barramento-{}", std::process::id()));
    _ = fs::remove_file(&barramento);
    let (casa, mut child, mut entrada, linhas) = iniciar("falha", &barramento);
    writeln!(entrada, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#).unwrap();
    // a entrada fica aberta até as respostas: duas chamadas, para pegar também a liberação da conexão
    for id in [2, 3] {
        writeln!(entrada, "{}", chamada(id)).unwrap();
        entrada.flush().unwrap();
        let r = resposta(&linhas, id);
        assert!(r.contains("\"isError\":true"), "{r}");
        // a falha do cofre é a do GPUI: não pode virar "sem senha" (critério 7)
        assert!(r.contains("o cofre do sistema recusou ou não respondeu"), "{r}");
        assert!(!r.contains("não tem senha salva"), "{r}");
    }
    drop(entrada);
    let status = esperar_saida(&mut child, Duration::from_secs(30));
    _ = fs::remove_dir_all(&casa);
    assert!(status.success(), "{status:?}");
}

#[test]
fn entrada_fechada_com_leitura_pendente_faz_o_processo_sair_logo() {
    // um barramento que aceita a conexão e nunca responde: a leitura do cofre fica pendente
    let barramento = std::env::temp_dir().join(format!("mygui-mcp-barramento-mudo-{}", std::process::id()));
    _ = fs::remove_file(&barramento);
    let ouvinte = UnixListener::bind(&barramento).unwrap();
    let (aceito_tx, aceito_rx) = mpsc::channel::<UnixStream>();
    thread::spawn(move || {
        if let Ok((stream, _)) = ouvinte.accept() {
            _ = aceito_tx.send(stream);
        }
    });
    let (casa, mut child, mut entrada, _linhas) = iniciar("pendente", &barramento);
    writeln!(entrada, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#).unwrap();
    writeln!(entrada, "{}", chamada(2)).unwrap();
    entrada.flush().unwrap();
    // o GPUI chegou ao barramento: a leitura começou e está pendente (o stream fica aberto aqui)
    let _conexao =
        aceito_rx.recv_timeout(Duration::from_secs(30)).expect("a leitura do cofre não chegou ao barramento");
    let inicio = Instant::now();
    drop(entrada);
    let status = esperar_saida(&mut child, Duration::from_secs(5));
    assert!(inicio.elapsed() < Duration::from_secs(5), "a espera pelo cofre segurou a saída");
    _ = fs::remove_dir_all(&casa);
    _ = fs::remove_file(&barramento);
    assert_eq!(status.code(), Some(0), "{status:?}");
}
