//! Troca do executável em disco. O novo sobe como `<exe>.new`, o atual vai para `<exe>.bak` e o
//! novo ocupa o lugar dele por `rename` (atômico no mesmo diretório). Se o processo novo não se
//! mantém de pé, o `.bak` volta a ser o executável. Só se escreve em `.new`, nunca no binário
//! em execução (o que daria `ETXTBSY`).
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::Error;

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Troca `current` por `staged` e chama `verify` com o novo caminho. Se `verify` falhar, o
/// `.bak` é restaurado no lugar e o erro explica o motivo. Em sucesso, `.bak` fica no disco.
pub fn apply<F>(current: &Path, staged: &Path, verify: F) -> Result<(), Error>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let new = with_suffix(current, ".new");
    let bak = with_suffix(current, ".bak");

    // Copia primeiro: se não houver permissão de escrita aqui, nada foi tocado ainda.
    _ = fs::remove_file(&new);
    fs::copy(staged, &new).map_err(|e| Error::Install(format!("não foi possível gravar {}: {e}", new.display())))?;
    set_executable(&new)?;

    _ = fs::remove_file(&bak);
    if let Err(e) = fs::rename(current, &bak) {
        _ = fs::remove_file(&new);
        return Err(Error::Install(format!("não foi possível guardar a versão atual: {e}")));
    }
    if let Err(e) = fs::rename(&new, current) {
        restore(&bak, current).map_err(|r| Error::Install(format!("{e}; e a versão anterior não voltou: {r}")))?;
        _ = fs::remove_file(&new);
        return Err(Error::Install(format!("não foi possível colocar a nova versão no lugar: {e}")));
    }

    if let Err(why) = verify(current) {
        restore(&bak, current).map_err(|r| {
            Error::Install(format!(
                "a nova versão não iniciou ({why}) e a anterior não voltou ({r}); ela está em {}",
                bak.display()
            ))
        })?;
        return Err(Error::Install(format!("a nova versão não iniciou ({why}); a versão anterior foi restaurada")));
    }
    Ok(())
}

/// `.bak` vira o executável de novo (substitui o novo, que falhou).
fn restore(bak: &Path, current: &Path) -> Result<(), String> {
    fs::rename(bak, current).map_err(|e| e.to_string())
}

/// Volta ao `.bak` (a versão anterior à última troca) e guarda a atual como `.bak`, para desfazer.
/// `current` existe em todo instante: a cópia da atual vai para `.new`, o `.bak` ocupa o lugar dela
/// por `rename` (atômico) e a cópia vira o `.bak`. `read_version` lê a versão do `.bak` antes de
/// qualquer troca; se falhar, nada muda. Devolve essa versão.
pub fn rollback<F>(current: &Path, read_version: F) -> Result<String, Error>
where
    F: FnOnce(&Path) -> Result<String, String>,
{
    let new = with_suffix(current, ".new");
    let bak = with_suffix(current, ".bak");
    if !bak.is_file() {
        return Err(Error::Install(format!("não há versão anterior guardada em {}: nada para voltar", bak.display())));
    }
    let version = read_version(&bak).map_err(|why| {
        Error::Install(format!("a versão anterior não pôde ser conferida ({why}); nada foi alterado"))
    })?;

    _ = fs::remove_file(&new);
    let copia = fs::copy(current, &new).map(drop).map_err(Error::from).and_then(|()| set_executable(&new));
    if let Err(e) = copia {
        _ = fs::remove_file(&new);
        return Err(Error::Install(format!("não foi possível guardar a versão atual em {}: {e}", new.display())));
    }

    // O `.bak` vai ocupar o lugar do executável, então precisa do bit de execução (o modo dele pode não ter).
    if let Err(e) = set_executable(&bak) {
        _ = fs::remove_file(&new);
        return Err(e);
    }
    // Em Windows, o executável em uso não é substituído: o rename falha e nada mudou.
    if let Err(e) = restore(&bak, current) {
        _ = fs::remove_file(&new);
        return Err(Error::Install(format!(
            "não foi possível colocar a versão anterior no lugar ({e}); a atual continua e nada mudou. Feche o my-gui e tente de novo"
        )));
    }
    if let Err(e) = fs::rename(&new, &bak) {
        return Err(Error::Install(format!(
            "a versão anterior ({version}) já está no lugar, mas a atual não foi guardada como .bak ({e}); ela está em {}",
            new.display()
        )));
    }
    Ok(version)
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable(_: &Path) -> Result<(), Error> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::scratch;

    fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = scratch(name);
        let current = dir.join("my-gui");
        let staged = dir.join("staged");
        fs::write(&current, b"versao antiga").unwrap();
        fs::write(&staged, b"versao nova").unwrap();
        (dir, current, staged)
    }

    #[test]
    fn troca_e_guarda_o_anterior_como_bak() {
        let (_dir, current, staged) = setup("troca");
        apply(&current, &staged, |_| Ok(())).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"versao nova");
        assert_eq!(fs::read(with_suffix(&current, ".bak")).unwrap(), b"versao antiga");
        assert!(!with_suffix(&current, ".new").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&current).unwrap().permissions().mode() & 0o777, 0o755);
        }
    }

    #[test]
    fn falha_no_inicio_restaura_o_anterior() {
        let (_dir, current, staged) = setup("rollback");
        let err = apply(&current, &staged, |_| Err("saiu com código 1".into())).unwrap_err();
        assert!(err.to_string().contains("restaurada"), "{err}");
        assert_eq!(fs::read(&current).unwrap(), b"versao antiga");
        assert!(!with_suffix(&current, ".bak").exists(), ".bak foi devolvido ao lugar");
        assert!(!with_suffix(&current, ".new").exists());
    }

    #[test]
    fn verify_recebe_o_executavel_novo() {
        let (_dir, current, staged) = setup("verifica-caminho");
        apply(&current, &staged, |p| {
            assert_eq!(fs::read(p).unwrap(), b"versao nova");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn sem_staged_nada_muda() {
        let (dir, current, _) = setup("sem-staged");
        let err = apply(&current, &dir.join("nao-existe"), |_| Ok(())).unwrap_err();
        assert!(matches!(err, Error::Install(_)), "{err}");
        assert_eq!(fs::read(&current).unwrap(), b"versao antiga");
        assert!(!with_suffix(&current, ".bak").exists());
    }

    #[test]
    fn sobrescreve_restos_de_tentativa_anterior() {
        let (_dir, current, staged) = setup("restos");
        fs::write(with_suffix(&current, ".bak"), b"lixo antigo").unwrap();
        fs::write(with_suffix(&current, ".new"), b"parcial").unwrap();
        apply(&current, &staged, |_| Ok(())).unwrap();
        assert_eq!(fs::read(with_suffix(&current, ".bak")).unwrap(), b"versao antiga");
        assert_eq!(fs::read(&current).unwrap(), b"versao nova");
    }

    /// Executável atual `versao nova` e o `.bak` com `versao antiga`, como depois de uma atualização.
    fn setup_rollback(name: &str) -> (PathBuf, PathBuf) {
        let dir = scratch(name);
        let current = dir.join("my-gui");
        fs::write(&current, b"versao nova").unwrap();
        fs::write(with_suffix(&current, ".bak"), b"versao antiga").unwrap();
        (dir, current)
    }

    /// A "versão" de um executável de teste é o próprio conteúdo do arquivo.
    fn le_conteudo(p: &Path) -> Result<String, String> {
        fs::read_to_string(p).map_err(|e| e.to_string())
    }

    #[test]
    fn rollback_volta_ao_bak_e_guarda_a_atual_como_bak() {
        let (_dir, current) = setup_rollback("rollback-troca");
        let versao = rollback(&current, le_conteudo).unwrap();
        assert_eq!(versao, "versao antiga");
        assert_eq!(fs::read(&current).unwrap(), b"versao antiga");
        assert_eq!(fs::read(with_suffix(&current, ".bak")).unwrap(), b"versao nova");
        assert!(!with_suffix(&current, ".new").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&current).unwrap().permissions().mode() & 0o777, 0o755);
        }
        // a troca é reversível: o rollback de novo põe a versão nova de volta
        rollback(&current, le_conteudo).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"versao nova");
        assert_eq!(fs::read(with_suffix(&current, ".bak")).unwrap(), b"versao antiga");
    }

    #[test]
    fn rollback_sem_bak_recusa_e_nao_muda_nada() {
        let dir = scratch("rollback-sem-bak");
        let current = dir.join("my-gui");
        fs::write(&current, b"versao nova").unwrap();
        let err = rollback(&current, |_| panic!("sem .bak a versão nem é lida")).unwrap_err();
        assert!(matches!(err, Error::Install(_)), "{err}");
        assert!(err.to_string().contains("nada para voltar"), "{err}");
        assert_eq!(fs::read(&current).unwrap(), b"versao nova");
        assert!(!with_suffix(&current, ".new").exists());
    }

    #[test]
    fn rollback_com_versao_anterior_que_nao_responde_nao_muda_nada() {
        let (_dir, current) = setup_rollback("rollback-nao-responde");
        let err = rollback(&current, |_| Err("não respondeu a --version".into())).unwrap_err();
        assert!(err.to_string().contains("nada foi alterado"), "{err}");
        assert_eq!(fs::read(&current).unwrap(), b"versao nova");
        assert_eq!(fs::read(with_suffix(&current, ".bak")).unwrap(), b"versao antiga");
        assert!(!with_suffix(&current, ".new").exists());
    }

    #[test]
    fn rollback_com_copia_impossivel_nao_muda_nada() {
        let (_dir, current) = setup_rollback("rollback-copia-falha");
        // `.new` ocupado por uma pasta: a cópia da atual não cabe e nada é trocado
        fs::create_dir(with_suffix(&current, ".new")).unwrap();
        assert!(rollback(&current, le_conteudo).is_err());
        assert_eq!(fs::read(&current).unwrap(), b"versao nova");
        assert_eq!(fs::read(with_suffix(&current, ".bak")).unwrap(), b"versao antiga");
    }

    #[test]
    fn rollback_limpa_restos_de_tentativa_anterior() {
        let (_dir, current) = setup_rollback("rollback-restos");
        fs::write(with_suffix(&current, ".new"), b"parcial").unwrap();
        rollback(&current, le_conteudo).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"versao antiga");
        assert_eq!(fs::read(with_suffix(&current, ".bak")).unwrap(), b"versao nova");
        assert!(!with_suffix(&current, ".new").exists());
    }
}
