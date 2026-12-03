//! Teste sem harness (processo single-threaded) para validar que `take_env` remove `MYGUI_DSN`
//! do ambiente e impede que processos filhos herdem a senha (#64).
use std::process::Command;

const STAGE_VAR: &str = "MYGUI_ENV_CLEANUP_TEST_STAGE";
const TEST_DSN: &str = "mysql://root:segredo_env_64@127.0.0.1:3306/demo";

fn main() {
    match std::env::var(STAGE_VAR).as_deref() {
        Ok("child") => {
            // SAFETY: binário de teste com `harness = false`, estritamente single-threaded.
            #[allow(unsafe_code)]
            let dsn = unsafe { mygui::dsn::take_env() };
            assert_eq!(dsn.as_deref(), Some(TEST_DSN), "take_env deveria ler MYGUI_DSN");
            assert!(std::env::var_os("MYGUI_DSN").is_none(), "MYGUI_DSN deveria ter sido removida do ambiente");

            // Spawna um processo filho sem mexer no ambiente para comprovar que ele não herda MYGUI_DSN.
            let status = Command::new(std::env::current_exe().expect("current_exe"))
                .env(STAGE_VAR, "grandchild")
                .status()
                .expect("executar processo neto");
            assert!(status.success(), "processo filho herdou MYGUI_DSN");
        }
        Ok("grandchild") => {
            assert!(std::env::var_os("MYGUI_DSN").is_none(), "MYGUI_DSN vazou para o ambiente do processo filho!");
        }
        _ => {
            let status = Command::new(std::env::current_exe().expect("current_exe"))
                .env(STAGE_VAR, "child")
                .env("MYGUI_DSN", TEST_DSN)
                .status()
                .expect("executar processo filho de teste");
            assert!(status.success(), "teste de limpeza de MYGUI_DSN falhou");
        }
    }
}
