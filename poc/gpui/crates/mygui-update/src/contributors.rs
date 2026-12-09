//! Contribuintes do repositório para o "Sobre": a lista vem da API do GitHub (quem tem commit
//! na branch padrão, do que mais contribuiu ao que menos). O nome de quem já está em `known`
//! sai de lá; para os demais, uma consulta a `/users/<login>` (sem nome público, fica o login).
//! Bots ficam de fora.
use std::io::Read as _;

use crate::Error;
use crate::net::{REPO, get};

const MAX_BODY: u64 = 1_000_000;
/// Consultas de nome por abertura, no máximo (a API sem token aceita 60 por hora).
const MAX_NAME_LOOKUPS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contributor {
    pub login: String,
    /// Nome público no GitHub; `None` quando não há (mostra-se o login).
    pub name: Option<String>,
}

/// Busca os contribuintes. `known` é (nome, login) de quem já se sabe o nome.
pub fn fetch(known: &[(&str, &str)]) -> Result<Vec<Contributor>, Error> {
    let body = fetch_json(&format!("https://api.github.com/repos/{REPO}/contributors?per_page=100"))?;
    let mut lookups = 0;
    let people = parse_logins(&body)?
        .into_iter()
        .map(|login| {
            let name = match known.iter().find(|(_, gh)| gh.eq_ignore_ascii_case(&login)) {
                Some((name, _)) => Some((*name).to_owned()),
                None if lookups < MAX_NAME_LOOKUPS => {
                    lookups += 1;
                    // falhar o nome de um não derruba a lista: fica o login
                    fetch_json(&format!("https://api.github.com/users/{login}")).ok().and_then(|b| parse_name(&b))
                }
                None => None,
            };
            Contributor { login, name }
        })
        .collect();
    Ok(people)
}

fn fetch_json(url: &str) -> Result<String, Error> {
    let mut body = String::new();
    get(url)?.into_reader().take(MAX_BODY + 1).read_to_string(&mut body)?;
    if body.len() as u64 > MAX_BODY {
        return Err(Error::Api(format!("resposta maior que {MAX_BODY} bytes")));
    }
    Ok(body)
}

/// Logins de `GET /repos/.../contributors`, na ordem da API, sem bots e sem logins fora do
/// formato do GitHub (eles entram numa URL).
fn parse_logins(json: &str) -> Result<Vec<String>, Error> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|e| Error::Api(e.to_string()))?;
    let list = value.as_array().ok_or_else(|| Error::Api("lista de contribuintes não é um array".into()))?;
    Ok(list
        .iter()
        .filter(|c| c["type"].as_str() == Some("User"))
        .filter_map(|c| c["login"].as_str())
        .filter(|login| valid_login(login))
        .map(str::to_owned)
        .collect())
}

/// Nome público de `GET /users/<login>`, se houver.
fn parse_name(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let name = value["name"].as_str()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Letras, dígitos e hífen, até 39 caracteres, sem começar ou terminar com hífen.
fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 39
        && !login.starts_with('-')
        && !login.ends_with('-')
        && login.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::{fetch, parse_logins, parse_name, valid_login};

    /// Rede de verdade: `cargo test -p mygui-update -- --ignored contributors`.
    #[test]
    #[ignore = "acessa a API do GitHub"]
    fn busca_no_github() {
        let people = fetch(&[("João Vitor Miranda Bandeira", "JoaoVitorMirandaBandeira")]).unwrap();
        println!("{people:#?}");
        assert!(people.iter().any(|p| p.login == "JoaoVitorMirandaBandeira"));
    }

    #[test]
    fn logins_na_ordem_da_api_sem_bots() {
        let json = r#"[
          {"login": "JoaoVitorMirandaBandeira", "type": "User", "contributions": 314},
          {"login": "dependabot[bot]", "type": "Bot", "contributions": 20},
          {"login": "PedroLLOliveira", "type": "User", "contributions": 16},
          {"login": "rizz42", "type": "User", "contributions": 2}
        ]"#;
        assert_eq!(parse_logins(json).unwrap(), ["JoaoVitorMirandaBandeira", "PedroLLOliveira", "rizz42"]);
    }

    #[test]
    fn recusa_resposta_que_nao_e_lista() {
        assert!(parse_logins(r#"{"message": "API rate limit exceeded"}"#).is_err());
        assert!(parse_logins("não é json").is_err());
    }

    #[test]
    fn descarta_login_fora_do_formato() {
        let json = r#"[{"login": "../evil", "type": "User"}, {"login": "ok-1", "type": "User"}]"#;
        assert_eq!(parse_logins(json).unwrap(), ["ok-1"]);
        assert!(!valid_login("a?b"));
        assert!(!valid_login("-a"));
        assert!(!valid_login(""));
        assert!(valid_login("renan-f"));
    }

    #[test]
    fn nome_publico_ou_nada() {
        assert_eq!(parse_name(r#"{"login": "rizz42", "name": "Raphael Rizz"}"#).as_deref(), Some("Raphael Rizz"));
        assert_eq!(parse_name(r#"{"login": "x", "name": null}"#), None);
        assert_eq!(parse_name(r#"{"login": "x", "name": "  "}"#), None);
    }
}
