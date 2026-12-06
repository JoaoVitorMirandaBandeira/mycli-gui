//! Limpeza da migração v1 → v2 (#47). A versão ponte grava `~/.config/my-gui/migrated.json`
//! quando a v2 abre pela primeira vez; sete dias depois, com a v2 funcionando, o perfil do Chrome
//! da v1 e a v1 guardada (com o backup da atualização) saem do disco.
//!
//! Os caminhos apagados vêm sempre da pasta pessoal, nunca do conteúdo do marcador: um arquivo
//! adulterado não consegue apontar a limpeza para outro lugar. O `state.v1.json` (cópia do estado
//! da v1) e o `~/.myclirc` nunca são tocados.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Dias de espera depois da migração.
pub const KEEP_DAYS: u64 = 7;
const KEEP_SECS: u64 = KEEP_DAYS * 24 * 3600;

/// `~/.config/my-gui/migrated.json`.
pub fn marker(home: &Path) -> PathBuf {
    home.join(".config").join("my-gui").join("migrated.json")
}

/// O que a limpeza apaga: perfil do Chrome da v1, o backup da atualização e a v1 guardada.
pub fn targets(home: &Path) -> [PathBuf; 3] {
    [
        home.join(".config").join("my-gui").join("chrome"),
        home.join(".local").join("share").join("my-gui").join("backup"),
        home.join(".local").join("share").join("my-gui-v1"),
    ]
}

/// Já passaram `KEEP_DAYS` desde `at` (segundos desde 1970 gravados pela ponte)?
pub fn is_due(marker: &Value, now_secs: u64) -> bool {
    marker.get("at").and_then(Value::as_u64).is_some_and(|at| now_secs >= at.saturating_add(KEEP_SECS))
}

/// Só limpa se a v2 está de fato instalada e ativa: sem ela a v1 guardada é o único caminho de volta.
fn v2_active(home: &Path) -> bool {
    let bin = home.join(".local").join("bin").join("my-gui-v2");
    home.join(".config").join("my-gui").join("use-v2").is_file() && bin.is_file()
}

/// Apaga uma pasta, sem seguir link simbólico (um link no lugar da pasta é só removido).
fn remove_dir(path: &Path) -> io::Result<bool> {
    let Ok(meta) = fs::symlink_metadata(path) else { return Ok(false) };
    if meta.file_type().is_symlink() {
        fs::remove_file(path)?;
    } else if meta.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        return Ok(false);
    }
    Ok(true)
}

/// Faz a limpeza se estiver na hora. Devolve o que apagou (vazio se não era hora ou se não havia
/// marcador). Depois de limpar, o marcador vira `migrated.done.json`: a limpeza roda uma vez só.
pub fn cleanup_if_due(home: &Path, now_secs: u64) -> io::Result<Vec<PathBuf>> {
    let path = marker(home);
    let Ok(text) = fs::read_to_string(&path) else { return Ok(vec![]) };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else { return Ok(vec![]) };
    if !is_due(&doc, now_secs) || !v2_active(home) {
        return Ok(vec![]);
    }
    let mut removed = vec![];
    for target in targets(home) {
        if remove_dir(&target)? {
            removed.push(target);
        }
    }
    fs::rename(&path, path.with_file_name("migrated.done.json"))?;
    Ok(removed)
}

/// Na abertura do app: usa o relógio e a pasta pessoal do sistema. Erros só vão para o log.
pub fn cleanup_at_startup() -> io::Result<Vec<PathBuf>> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| !h.as_os_str().is_empty()) else {
        return Ok(vec![]);
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    cleanup_if_due(&home, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600;

    fn home(name: &str) -> PathBuf {
        let h = std::env::temp_dir().join(format!("mygui-migrated-{}-{name}", std::process::id()));
        _ = fs::remove_dir_all(&h);
        fs::create_dir_all(&h).unwrap();
        h
    }

    /// Uma instalação pós-migração: marcador, v2 ativa e as pastas da v1.
    fn migrated(h: &Path, at: u64) {
        fs::create_dir_all(h.join(".config/my-gui/chrome/Default")).unwrap();
        fs::write(h.join(".config/my-gui/chrome/Default/Cookies"), "x").unwrap();
        fs::write(h.join(".config/my-gui/state.json"), "{}").unwrap();
        fs::write(h.join(".config/my-gui/state.v1.json"), "{\"ui\":{}}").unwrap();
        fs::write(h.join(".config/my-gui/use-v2"), "2.0.0\n").unwrap();
        fs::create_dir_all(h.join(".local/share/my-gui/backup/my-gui")).unwrap();
        fs::write(h.join(".local/share/my-gui/server.py"), "bridge").unwrap();
        fs::create_dir_all(h.join(".local/share/my-gui-v1/my-gui")).unwrap();
        fs::create_dir_all(h.join(".local/bin")).unwrap();
        fs::write(h.join(".local/bin/my-gui-v2"), "bin").unwrap();
        fs::write(h.join(".myclirc"), "[alias_dsn]\n").unwrap();
        fs::write(marker(h), format!("{{\"version\":\"2.0.0\",\"at\":{at}}}")).unwrap();
    }

    #[test]
    fn so_e_hora_depois_de_sete_dias() {
        let m = serde_json::json!({"at": 1000});
        assert!(!is_due(&m, 1000 + 7 * DAY - 1));
        assert!(is_due(&m, 1000 + 7 * DAY));
        assert!(!is_due(&serde_json::json!({}), u64::MAX), "sem `at` nunca limpa");
        assert!(!is_due(&serde_json::json!({"at": "ontem"}), u64::MAX));
    }

    #[test]
    fn antes_do_prazo_nao_apaga_nada() {
        let h = home("antes");
        migrated(&h, 5000);
        assert!(cleanup_if_due(&h, 5000 + 6 * DAY).unwrap().is_empty());
        assert!(h.join(".config/my-gui/chrome").exists() && h.join(".local/share/my-gui-v1").exists());
        assert!(marker(&h).exists());
    }

    #[test]
    fn depois_do_prazo_apaga_so_o_que_e_da_v1() {
        let h = home("depois");
        migrated(&h, 5000);
        let removed = cleanup_if_due(&h, 5000 + 8 * DAY).unwrap();
        assert_eq!(removed.len(), 3);
        for t in targets(&h) {
            assert!(!t.exists(), "{} deveria ter saído", t.display());
        }
        // o que é do usuário e da v2 fica
        assert!(h.join(".myclirc").exists());
        assert!(h.join(".config/my-gui/state.json").exists());
        assert!(h.join(".config/my-gui/state.v1.json").exists());
        assert!(h.join(".local/bin/my-gui-v2").exists());
        assert!(h.join(".local/share/my-gui/server.py").exists());
        // roda uma vez só
        assert!(!marker(&h).exists() && h.join(".config/my-gui/migrated.done.json").exists());
        assert!(cleanup_if_due(&h, 5000 + 30 * DAY).unwrap().is_empty());
    }

    #[test]
    fn sem_a_v2_ativa_a_v1_guardada_fica() {
        let h = home("sem-v2");
        migrated(&h, 5000);
        fs::remove_file(h.join(".config/my-gui/use-v2")).unwrap();
        assert!(cleanup_if_due(&h, 5000 + 30 * DAY).unwrap().is_empty());
        assert!(h.join(".local/share/my-gui-v1").exists());
    }

    #[test]
    fn sem_marcador_ou_marcador_ruim_nao_faz_nada() {
        let h = home("ruim");
        migrated(&h, 5000);
        fs::write(marker(&h), "{ truncado").unwrap();
        assert!(cleanup_if_due(&h, u64::MAX).unwrap().is_empty());
        fs::remove_file(marker(&h)).unwrap();
        assert!(cleanup_if_due(&h, u64::MAX).unwrap().is_empty());
        assert!(h.join(".config/my-gui/chrome").exists());
    }

    #[test]
    fn caminhos_do_marcador_sao_ignorados() {
        let h = home("adulterado");
        migrated(&h, 5000);
        let alvo = home("alvo-externo");
        fs::write(alvo.join("importante"), "x").unwrap();
        let doc = format!("{{\"at\":5000,\"chrome_profile\":{:?},\"v1\":{:?},\"backup\":{:?}}}", alvo, alvo, alvo);
        fs::write(marker(&h), doc).unwrap();
        cleanup_if_due(&h, 5000 + 8 * DAY).unwrap();
        assert!(alvo.join("importante").exists(), "a limpeza só apaga caminhos da pasta pessoal");
    }

    #[cfg(unix)]
    #[test]
    fn link_simbolico_no_lugar_da_pasta_so_e_removido() {
        let h = home("link");
        migrated(&h, 5000);
        let fora = home("fora");
        fs::write(fora.join("dado"), "x").unwrap();
        fs::remove_dir_all(h.join(".local/share/my-gui-v1")).unwrap();
        std::os::unix::fs::symlink(&fora, h.join(".local/share/my-gui-v1")).unwrap();
        cleanup_if_due(&h, 5000 + 8 * DAY).unwrap();
        assert!(fora.join("dado").exists(), "o destino do link não pode ser apagado");
        assert!(!h.join(".local/share/my-gui-v1").exists());
    }
}
