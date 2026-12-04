//! SHA-256 do pacote, conferido antes de qualquer extração. O `.sha256` vem no formato do
//! `sha256sum` (`<hex>  <arquivo>`).
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::Error;

/// Lê o hash de um `.sha256`. Se o arquivo citar um nome, tem de ser o do pacote esperado.
pub fn parse_checksum_file(text: &str, archive_name: &str) -> Result<String, Error> {
    let line =
        text.lines().find(|l| !l.trim().is_empty()).ok_or_else(|| Error::Archive("o .sha256 está vazio".into()))?;
    let mut parts = line.split_whitespace();
    let hash = parts.next().unwrap_or_default();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Archive("o .sha256 não tem um SHA-256 válido".into()));
    }
    if let Some(name) = parts.next() {
        let name = name.trim_start_matches('*');
        if name != archive_name {
            return Err(Error::Archive(format!("o .sha256 é de outro arquivo: {name}")));
        }
    }
    Ok(hash.to_ascii_lowercase())
}

/// SHA-256 do arquivo em hexadecimal minúsculo, lido em blocos.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut BufReader::new(File::open(path)?), &mut hasher)?;
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Confere o arquivo com o hash esperado; diferença aborta a atualização.
pub fn verify_file(path: &Path, expected: &str) -> Result<(), Error> {
    if sha256_file(path)? == expected.to_ascii_lowercase() { Ok(()) } else { Err(Error::Checksum) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::scratch;

    const VAZIO: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const NOME: &str = "my-gui-v2.0.0-alpha.3-linux-x86_64.tar.xz";

    #[test]
    fn calcula_sha256_conhecido() {
        let dir = scratch("sha");
        let vazio = dir.join("vazio");
        std::fs::write(&vazio, b"").unwrap();
        assert_eq!(sha256_file(&vazio).unwrap(), VAZIO);
        let abc = dir.join("abc");
        std::fs::write(&abc, b"abc").unwrap();
        assert_eq!(sha256_file(&abc).unwrap(), ABC);
    }

    #[test]
    fn le_formato_do_sha256sum() {
        assert_eq!(parse_checksum_file(&format!("{ABC}  {NOME}\n"), NOME).unwrap(), ABC);
        assert_eq!(parse_checksum_file(&format!("{ABC} *{NOME}\n"), NOME).unwrap(), ABC);
        assert_eq!(parse_checksum_file(&format!("{}\n", ABC.to_uppercase()), NOME).unwrap(), ABC);
        assert_eq!(parse_checksum_file(ABC, NOME).unwrap(), ABC, "sem nome: aceita o hash");
    }

    #[test]
    fn recusa_checksum_malformado_ou_de_outro_arquivo() {
        assert!(parse_checksum_file("", NOME).is_err());
        assert!(parse_checksum_file("xyz  arquivo", NOME).is_err());
        assert!(parse_checksum_file(&format!("{}  {NOME}", &ABC[..63]), NOME).is_err());
        assert!(parse_checksum_file(&format!("{ABC}  outro.tar.xz"), NOME).is_err());
    }

    #[test]
    fn verificacao_aceita_o_hash_certo_e_recusa_o_errado() {
        let dir = scratch("verifica");
        let arq = dir.join("pacote");
        std::fs::write(&arq, b"abc").unwrap();
        assert!(verify_file(&arq, ABC).is_ok());
        assert!(verify_file(&arq, &ABC.to_uppercase()).is_ok());
        assert!(matches!(verify_file(&arq, VAZIO), Err(Error::Checksum)));
    }
}
