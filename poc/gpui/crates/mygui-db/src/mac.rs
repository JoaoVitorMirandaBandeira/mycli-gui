//! HMAC-SHA256 (RFC 2104) em cima do `sha2`, usado pela instância única do my-gui para provar que quem fala
//! conhece o segredo sem enviá-lo. Feito à mão porque o crate `hmac` não é dependência do workspace.
use sha2::{Digest as _, Sha256};

/// Tamanho do bloco do SHA-256, em bytes.
const BLOCO: usize = 64;

/// HMAC-SHA256 de `partes` (concatenadas, na ordem) com `chave`. Chave de qualquer tamanho.
pub fn hmac_sha256(chave: &[u8], partes: &[&[u8]]) -> [u8; 32] {
    let mut bloco = [0u8; BLOCO];
    if chave.len() > BLOCO {
        bloco[..32].copy_from_slice(&Sha256::digest(chave));
    } else {
        bloco[..chave.len()].copy_from_slice(chave);
    }
    let mut dentro = Sha256::new();
    dentro.update(bloco.map(|b| b ^ 0x36));
    for parte in partes {
        dentro.update(parte);
    }
    let mut fora = Sha256::new();
    fora.update(bloco.map(|b| b ^ 0x5c));
    fora.update(dentro.finalize());
    fora.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn rfc4231_caso_1() {
        let mac = hmac_sha256(&[0x0b; 20], &[b"Hi There".as_slice()]);
        assert_eq!(hex(&mac), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
    }

    #[test]
    fn rfc4231_caso_2() {
        let mac = hmac_sha256(b"Jefe", &[b"what do ya want for nothing?".as_slice()]);
        assert_eq!(hex(&mac), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn chave_maior_que_o_bloco_e_partes_separadas() {
        // RFC 4231, caso 6: chave de 131 bytes; a mensagem vem em duas partes
        let mac = hmac_sha256(
            &[0xaa; 131],
            &[b"Test Using Larger Than Block-Size Key - ".as_slice(), b"Hash Key First".as_slice()],
        );
        assert_eq!(hex(&mac), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    }
}
