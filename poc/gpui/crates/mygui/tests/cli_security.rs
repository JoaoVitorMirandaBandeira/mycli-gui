use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn invalid_mygui_dsn_does_not_leak_password_to_stderr() {
    let output = Command::new(env!("CARGO_BIN_EXE_my-gui"))
        .env("MYGUI_DSN", "mysql://user:p@ss:segredo_nao_vazar")
        .output()
        .expect("executar my-gui");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("segredo_nao_vazar"), "stderr vazou trecho da senha: {stderr}");
    assert!(!stderr.contains("p@ss"), "stderr vazou trecho da senha: {stderr}");
}

#[test]
fn invalid_stdin_dsn_does_not_leak_password_to_stderr() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_my-gui"))
        .arg("--dsn-stdin")
        .env_remove("MYGUI_DSN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("executar my-gui --dsn-stdin");
    child.stdin.as_mut().unwrap().write_all(b"mysql://user:p@ss:segredo_stdin\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("segredo_stdin"), "stderr vazou trecho da senha via stdin: {stderr}");
    assert!(!stderr.contains("p@ss"), "stderr vazou trecho da senha via stdin: {stderr}");
}

#[test]
fn empty_stdin_dsn_exits_with_code_2() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_my-gui"))
        .arg("--dsn-stdin")
        .env_remove("MYGUI_DSN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("executar my-gui --dsn-stdin vazio");
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}
