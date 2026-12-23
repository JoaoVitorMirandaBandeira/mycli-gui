//! `--cofre-filho` não é mais opção (#41): o modo que devolvia a senha pela saída padrão foi removido, e
//! nenhum modo do executável devolve uma senha. O pedido é recusado como opção desconhecida (código 2),
//! sem nada na saída padrão, antes de qualquer leitura.
use std::process::{Command, Stdio};

#[test]
fn cofre_filho_e_opcao_desconhecida_e_nao_escreve_nada() {
    let saida = Command::new(env!("CARGO_BIN_EXE_my-gui"))
        .arg("--cofre-filho")
        .arg("local")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .expect("executar my-gui --cofre-filho");
    assert_eq!(saida.status.code(), Some(2));
    assert!(saida.stdout.is_empty(), "a saída padrão recebeu algo: {} bytes", saida.stdout.len());
}
