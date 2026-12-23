//! Esconde senhas de um texto antes de ele ir para o log ou para a tela: a senha de
//! `scheme://usuário:senha@host` e o valor de `password=…` viram `***`.

/// Troca a senha de `scheme://usuário:senha@host` e o valor de `password=` por `***`.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail.find(|c: char| c.is_whitespace() || "/?#\"'".contains(c)).unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => match authority[..at].find(':') {
                Some(colon) => {
                    out.push_str(&authority[..=colon]);
                    out.push_str("***");
                    out.push_str(&authority[at..]);
                }
                None => out.push_str(authority),
            },
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    redact_password_keys(&out)
}

fn redact_password_keys(text: &str) -> String {
    const KEY: &str = "password=";
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(found) = lower[pos..].find(KEY) {
        let value_start = pos + found + KEY.len();
        out.push_str(&text[pos..value_start]);
        let value_end = text[value_start..]
            .find(|c: char| c.is_whitespace() || c == '&' || c == ';')
            .map_or(text.len(), |n| value_start + n);
        out.push_str("***");
        pos = value_end;
    }
    out.push_str(&text[pos..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_url_passwords() {
        assert_eq!(
            redact("abrindo mysql://root:s3nh@a@127.0.0.1:3306/db ok"),
            "abrindo mysql://root:***@127.0.0.1:3306/db ok"
        );
        assert_eq!(redact("mysql://root@host/db"), "mysql://root@host/db");
        assert_eq!(redact("sem url"), "sem url");
        assert_eq!(redact("a mysql://u:p@h b mysql://v:q@i/"), "a mysql://u:***@h b mysql://v:***@i/");
    }

    #[test]
    fn redact_password_keys() {
        assert_eq!(redact("host=h Password=segredo user=u"), "host=h Password=*** user=u");
        assert_eq!(redact("x?password=abc&ssl=1"), "x?password=***&ssl=1");
    }
}
