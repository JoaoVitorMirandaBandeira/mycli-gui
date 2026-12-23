//! O askpass do túnel SSH (#29) de ponta a ponta, com o executável real: chamado como o `ssh` chama
//! um `SSH_ASKPASS` (o pedido em `argv[1]`), ele pede a frase ao socket privado e a devolve pela saída
//! padrão. Quem faz o papel do app é este teste, num socket próprio numa pasta 0700.
#![cfg(unix)]
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

const CHAVE: &str = "Enter passphrase for key '/home/usuario/.ssh/id_sintetica': ";

/// Pasta temporária 0700 deste teste, apagada no fim (o crate não tem `tempfile` como dependência).
struct Pasta(std::path::PathBuf);

impl Pasta {
    fn nova(nome: &str) -> Self {
        let caminho = std::env::temp_dir().join(format!("mygui-{nome}-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&caminho);
        std::fs::DirBuilder::new().mode(0o700).create(&caminho).unwrap();
        Pasta(caminho)
    }
}

impl Drop for Pasta {
    fn drop(&mut self) {
        _ = std::fs::remove_dir_all(&self.0);
    }
}

/// O socket do "app": pasta 0700 e socket 0600, como o app cria.
fn socket_do_app(pasta: &std::path::Path) -> (std::path::PathBuf, UnixListener) {
    let caminho = pasta.join("askpass.sock");
    let ouvinte = UnixListener::bind(&caminho).unwrap();
    std::fs::set_permissions(&caminho, std::fs::Permissions::from_mode(0o600)).unwrap();
    (caminho, ouvinte)
}

/// Roda o askpass do app com `pedido`, apontando para `socket`.
fn askpass(socket: &std::path::Path, pedido: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_my-gui"))
        .arg(pedido)
        .env("MYGUI_SSH_ASKPASS_SOCKET", socket)
        .env_remove("SSH_ASKPASS_PROMPT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .expect("executar o askpass do my-gui")
}

#[test]
fn frase_sai_pela_saida_padrao_so_para_o_pedido_de_chave() {
    let pasta = Pasta::nova("askpass-frase");
    let (socket, ouvinte) = socket_do_app(&pasta.0);
    // o "app" atende um pedido: lê a linha (pid de quem pede e o pedido) e responde a frase sintética
    let app = thread::spawn(move || {
        let (conexao, _) = ouvinte.accept().unwrap();
        conexao.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut linha = String::new();
        BufReader::new(&conexao).read_line(&mut linha).unwrap();
        (&conexao).write_all(b"frase-sintetica-e2e\n").unwrap();
        linha
    });
    let saida = askpass(&socket, CHAVE);
    let linha = app.join().unwrap();
    assert_eq!(saida.status.code(), Some(0));
    assert_eq!(saida.stdout, b"frase-sintetica-e2e\n");
    // quem pediu é o processo que chamou o askpass (aqui, este teste); o pedido vai sem a frase
    assert_eq!(linha, format!("{}\t{CHAVE}\n", std::process::id()));
}

#[test]
fn outros_pedidos_saem_com_erro_sem_chegar_ao_app() {
    // host desconhecido, senha de login, código de verificação e confirmação com "yes/no": nenhum deles
    // é respondido, e o app nem recebe conexão
    for pedido in [
        "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
        "bastion's password: ",
        "Verification code: ",
        "Enter PIN for authenticator: ",
    ] {
        let pasta = Pasta::nova("askpass-recusa");
        let (socket, ouvinte) = socket_do_app(&pasta.0);
        ouvinte.set_nonblocking(true).unwrap();
        let saida = askpass(&socket, pedido);
        assert_ne!(saida.status.code(), Some(0), "{pedido:?} foi respondido");
        assert!(saida.stdout.is_empty(), "{pedido:?} vazou algo na saída padrão");
        assert!(ouvinte.accept().is_err(), "{pedido:?} chegou ao app");
    }
}

#[test]
fn sem_app_no_socket_o_askpass_sai_com_erro() {
    let pasta = Pasta::nova("askpass-sem-app");
    let saida = askpass(&pasta.0.join("nao-existe.sock"), CHAVE);
    assert_ne!(saida.status.code(), Some(0));
    assert!(saida.stdout.is_empty());
}
