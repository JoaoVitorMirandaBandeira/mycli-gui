//! Log da v2 (`~/.cache/my-gui/v2.log`) do lado de quem lê: a tela "Ver atividade do MCP" (#41)
//! lê só o fim do arquivo. Quem grava é o `mygui::logfile`, e os dois usam o mesmo caminho daqui.
use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

/// `~/.cache/my-gui/v2.log`.
pub fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).filter(|h| !h.is_empty())?;
    Some(Path::new(&home).join(".cache").join("my-gui").join("v2.log"))
}

/// O arquivo para onde o log vai quando rotaciona (`v2.log.1`).
pub fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

/// Lê, no máximo, `budget` bytes do fim do log (`~/.cache/my-gui/v2.log`).
pub fn read_recent(budget: u64) -> io::Result<String> {
    match path() {
        Some(current) => read_tail(&current, budget),
        None => Ok(String::new()),
    }
}

/// Lê o fim de `current` e, se o teto ainda deixar espaço, o fim do `.1`. Devolve o texto na ordem
/// dos arquivos (o `.1` antes). O primeiro pedaço lido pela metade é descartado até a quebra de linha,
/// para nenhuma linha chegar cortada. Ausência do arquivo conta como vazio.
pub fn read_tail(current: &Path, budget: u64) -> io::Result<String> {
    let (cur, cur_partial) = read_end(current, budget)?;
    let left = budget.saturating_sub(cur.len() as u64);
    let (old, old_partial) = if left > 0 { read_end(&rotated_path(current), left)? } else { (Vec::new(), false) };
    let mut out = drop_partial(old, old_partial);
    out.extend(drop_partial(cur, cur_partial));
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Os últimos `max` bytes do arquivo e se eles começam no meio dele. Arquivo ausente é vazio.
fn read_end(path: &Path, max: u64) -> io::Result<(Vec<u8>, bool)> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    let take = len.min(max);
    file.seek(SeekFrom::Start(len - take))?;
    let mut buf = Vec::with_capacity(take as usize);
    (&mut file).take(take).read_to_end(&mut buf)?;
    Ok((buf, len > take))
}

/// Sem o começo até a primeira quebra de linha, quando o pedaço começou no meio de uma linha.
fn drop_partial(bytes: Vec<u8>, partial: bool) -> Vec<u8> {
    if !partial {
        return bytes;
    }
    match bytes.iter().position(|&b| b == b'\n') {
        Some(i) => bytes[i + 1..].to_vec(),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn rotated_path_acrescenta_1() {
        assert_eq!(rotated_path(Path::new("/c/v2.log")), PathBuf::from("/c/v2.log.1"));
    }

    #[test]
    fn arquivo_ausente_e_vazio() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_tail(&dir.path().join("v2.log"), 1024).unwrap(), "");
    }

    #[test]
    fn le_o_rotacionado_antes_do_atual() {
        let dir = tempfile::tempdir().unwrap();
        let current = write(dir.path(), "v2.log", b"novo\n");
        write(dir.path(), "v2.log.1", b"antigo\n");
        assert_eq!(read_tail(&current, 1024).unwrap(), "antigo\nnovo\n");
    }

    #[test]
    fn teto_vale_para_os_dois_arquivos_somados() {
        let dir = tempfile::tempdir().unwrap();
        let current = write(dir.path(), "v2.log", b"linha1\nlinha2\nlinha3\n");
        write(dir.path(), "v2.log.1", b"velha\n");
        // 30 bytes: o atual (21) cabe; sobram 9, e o `.1` (6) entra inteiro
        assert_eq!(read_tail(&current, 30).unwrap(), "velha\nlinha1\nlinha2\nlinha3\n");
        // 24 bytes: sobram 3 para o `.1`, que começa no meio da linha e some
        assert_eq!(read_tail(&current, 24).unwrap(), "linha1\nlinha2\nlinha3\n");
        // 10 bytes: o atual não cabe inteiro, então o `.1` nem é lido
        assert_eq!(read_tail(&current, 10).unwrap(), "linha3\n");
    }

    #[test]
    fn corta_so_o_comeco_pela_metade_e_mantem_as_linhas_inteiras() {
        let dir = tempfile::tempdir().unwrap();
        // 21 bytes; os últimos 10 começam em "a2\n", que é metade de uma linha
        let current = write(dir.path(), "v2.log", b"linha1\nlinha2\nlinha3\n");
        assert_eq!(read_tail(&current, 10).unwrap(), "linha3\n");
        // com o teto cabendo o arquivo inteiro, nada é descartado
        assert_eq!(read_tail(&current, 21).unwrap(), "linha1\nlinha2\nlinha3\n");
    }

    #[test]
    fn usa_o_rotacionado_so_com_o_espaco_que_sobra() {
        let dir = tempfile::tempdir().unwrap();
        let current = write(dir.path(), "v2.log", b"x\n");
        // o `.1` tem 15 bytes; sobram 8 do teto: os 8 últimos começam no meio de "hij"
        write(dir.path(), "v2.log.1", b"abcdefghij\nklm\n");
        assert_eq!(read_tail(&current, 10).unwrap(), "klm\nx\n");
    }

    #[test]
    fn utf8_cortado_no_teto_nao_vira_caractere_estranho() {
        let dir = tempfile::tempdir().unwrap();
        // "á" são 2 bytes; o corte de 5 bytes cai no meio do "á" da primeira linha
        let current = write(dir.path(), "v2.log", "á\nok\n".as_bytes());
        assert_eq!(read_tail(&current, 5).unwrap(), "ok\n");
        assert_eq!(read_tail(&current, 1024).unwrap(), "á\nok\n");
    }

    #[test]
    fn linha_sem_quebra_no_meio_do_corte_sai_vazia() {
        let dir = tempfile::tempdir().unwrap();
        let current = write(dir.path(), "v2.log", b"sem quebra de linha nenhuma");
        assert_eq!(read_tail(&current, 5).unwrap(), "");
    }

    #[test]
    fn rotacionado_cortado_pela_metade_descarta_o_comeco() {
        let dir = tempfile::tempdir().unwrap();
        let current = write(dir.path(), "v2.log", b"");
        write(dir.path(), "v2.log.1", b"primeira\nsegunda\n");
        assert_eq!(read_tail(&current, 8).unwrap(), "");
        assert_eq!(read_tail(&current, 9).unwrap(), "segunda\n");
    }
}
