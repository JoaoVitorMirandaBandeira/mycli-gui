use ring::signature::{ED25519, UnparsedPublicKey};

use crate::Error;

pub fn verify(public: &str, message: &[u8], signature: &str) -> Result<(), Error> {
    UnparsedPublicKey::new(&ED25519, decode::<32>(public)?)
        .verify(message, &decode::<64>(signature)?)
        .map_err(|_| Error::Signature)
}

fn decode<const N: usize>(text: &str) -> Result<[u8; N], Error> {
    if text.len() != N * 2 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::Signature);
    }
    let mut decoded = [0; N];
    for (index, byte) in decoded.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).map_err(|_| Error::Signature)?;
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_rfc8032_signature_only_for_the_original_message() {
        let key = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let signature = concat!(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );
        assert!(verify(key, b"", signature).is_ok());
        assert!(verify(key, b"wrong", signature).is_err());
        assert!(verify(key, b"", "00").is_err());
    }
}
