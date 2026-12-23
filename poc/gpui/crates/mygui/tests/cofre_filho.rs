//! O processo filho do cofre (`--cofre-filho`, #41), só nos caminhos de recusa: alias que não está
//! salvo e conexão de Produção. Nenhum deles chega à leitura do cofre desta máquina. O `HOME` é uma
//! pasta temporária, com um `~/.myclirc` sintético.
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mygui_db::state_file::{self, Environment};

/// Uma pasta pessoal temporária, com um `~/.myclirc` que tem só a conexão `local`.
fn casa(nome: &str) -> PathBuf {
    let casa = std::env::temp_dir().join(format!("mygui-cofre-filho-{}-{nome}", std::process::id()));
    _ = fs::remove_dir_all(&casa);
    fs::create_dir_all(casa.join(".config").join("my-gui")).unwrap();
    fs::write(casa.join(".myclirc"), "[alias_dsn]\nlocal = mysql://root@127.0.0.1:1/demo\n").unwrap();
    casa
}

/// Roda o filho com `alias` na entrada. Devolve o código de saída e tudo o que ele escreveu na saída.
fn filho(casa: &Path, alias: &str) -> (Option<i32>, Vec<u8>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_my-gui"))
        .arg("--cofre-filho")
        .env("HOME", casa)
        .env("SNAP_REAL_HOME", "")
        .env_remove("SNAP")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{alias}").unwrap();
    let saida = child.wait_with_output().unwrap();
    (saida.status.code(), saida.stdout)
}

#[test]
fn alias_que_nao_esta_salvo_e_recusado_sem_escrever_nada() {
    let casa = casa("nao-salvo");
    let (codigo, saida) = filho(&casa, "outro");
    _ = fs::remove_dir_all(&casa);
    assert_eq!(codigo, Some(3));
    assert!(saida.is_empty(), "o filho escreveu na saída");
}

#[test]
fn producao_e_recusada_sem_escrever_nada() {
    let casa = casa("producao");
    let state = casa.join(".config").join("my-gui").join("state.json");
    state_file::set_protection(&state, None, "local", false, Environment::Production).unwrap();
    let (codigo, saida) = filho(&casa, "local");
    _ = fs::remove_dir_all(&casa);
    assert_eq!(codigo, Some(3));
    assert!(saida.is_empty(), "o filho escreveu na saída");
}
