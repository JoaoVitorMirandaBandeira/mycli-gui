//! A linha de comando do binário real (sem abrir janela): ajuda, versão e erros de uso.
use std::process::Command;

fn my_gui() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_my-gui"));
    cmd.env_remove("MYGUI_DSN");
    cmd
}

#[test]
fn help_exits_zero_and_lists_usage() {
    let out = my_gui().arg("--help").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Uso: my-gui"), "{stdout}");
}

#[test]
fn version_exits_zero_and_prints_cargo_version() {
    let out = my_gui().arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), format!("my-gui {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn unknown_option_exits_two() {
    let out = my_gui().arg("--nao-existe").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--nao-existe"));
}

#[test]
fn url_as_argument_is_refused_without_echoing_the_password() {
    let out = my_gui().arg("mysql://u:segredo_arg@h/").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("segredo_arg"), "stderr vazou a senha: {stderr}");
}

#[test]
fn rollback_em_build_de_desenvolvimento_recusa_com_saida_1_e_sem_stdout() {
    // o binário de teste roda de dentro de `target/`: a regra de build de desenvolvimento recusa a troca
    let out = my_gui().arg("--rollback").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "stdout: {}", String::from_utf8_lossy(&out.stdout));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("desenvolvimento"), "{stderr}");
}

#[test]
fn rollback_com_alias_e_erro_de_uso() {
    let out = my_gui().args(["--rollback", "prod"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--rollback"));
}

#[test]
fn unknown_alias_exits_two() {
    let home = std::env::temp_dir().join(format!("mygui-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".myclirc"), "[alias_dsn]\nlocal = mysql://root@127.0.0.1:3306/\n").unwrap();
    let out = my_gui().arg("nao_existe").env("HOME", &home).output().unwrap();
    std::fs::remove_dir_all(&home).ok();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("nao_existe") && stderr.contains("local"), "{stderr}");
}
