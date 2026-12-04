//! Rede da checagem e do download. Só HTTPS para github.com e seus CDNs; o ETag evita gastar
//! cota da API quando nada mudou (304). Erros de rede viram `Error::Network` para quem chama
//! decidir se avisa ou não.
use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;
use std::time::Duration;

use crate::Error;
use crate::release::{Package, Release, select_update};
use crate::version::Version;

pub const REPO: &str = "JoaoVitorMirandaBandeira/mycli-gui";
const RELEASES_URL: &str = "https://api.github.com/repos/JoaoVitorMirandaBandeira/mycli-gui/releases?per_page=30";
const USER_AGENT: &str = "my-gui-updater";
pub const MAX_RELEASES: u64 = 4_000_000;
pub const MAX_CHECKSUM: u64 = 4_096;
pub const MAX_ARCHIVE: u64 = 200_000_000;

/// `true` para `https://` em github.com, api.github.com ou *.githubusercontent.com, sem
/// usuário na URL.
pub fn allowed_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let host = authority.split(':').next().unwrap_or_default().to_ascii_lowercase();
    host == "github.com" || host == "api.github.com" || host.ends_with(".githubusercontent.com")
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(30))
        .timeout_write(Duration::from_secs(10))
        .build()
}

fn map_err(e: ureq::Error) -> Error {
    match e {
        ureq::Error::Status(code, _) => Error::Api(format!("HTTP {code}")),
        ureq::Error::Transport(t) => Error::Network(t.to_string()),
    }
}

/// Resposta só vale se o destino final (depois de redirecionamentos) também for permitido.
fn check_origin(resp: &ureq::Response) -> Result<(), Error> {
    if allowed_url(resp.get_url()) { Ok(()) } else { Err(Error::Origin(resp.get_url().to_string())) }
}

/// Estado da checagem entre consultas: o ETag e a última lista de releases recebida.
#[derive(Debug, Default)]
pub struct Checker {
    etag: Option<String>,
    releases: Option<Vec<Release>>,
}

impl Checker {
    /// Consulta as releases e devolve o pacote mais novo para `current` (`None` se estiver em dia).
    pub fn check(&mut self, current: &Version, platform: &str) -> Result<Option<Package>, Error> {
        let mut req =
            agent().get(RELEASES_URL).set("User-Agent", USER_AGENT).set("Accept", "application/vnd.github+json");
        if let (Some(etag), Some(_)) = (&self.etag, &self.releases) {
            req = req.set("If-None-Match", etag);
        }
        match req.call() {
            Ok(resp) => {
                check_origin(&resp)?;
                let etag = resp.header("ETag").map(str::to_owned);
                let mut body = String::new();
                resp.into_reader().take(MAX_RELEASES).read_to_string(&mut body)?;
                self.releases = Some(crate::release::parse_releases(&body)?);
                self.etag = etag;
            }
            Err(ureq::Error::Status(304, _)) => {}
            Err(e) => return Err(map_err(e)),
        }
        Ok(select_update(self.releases.as_deref().unwrap_or_default(), current, platform))
    }
}

/// Baixa `url` para `dest`, sem passar de `limit` bytes.
pub fn download(url: &str, dest: &Path, limit: u64) -> Result<(), Error> {
    let resp = get(url)?;
    let mut file = File::create(dest)?;
    let copied = io::copy(&mut resp.into_reader().take(limit + 1), &mut file)?;
    if copied > limit {
        return Err(Error::Archive(format!("arquivo maior que {limit} bytes")));
    }
    Ok(())
}

/// Texto pequeno (o `.sha256`), sem passar de `limit` bytes.
pub fn fetch_text(url: &str, limit: u64) -> Result<String, Error> {
    let mut text = String::new();
    get(url)?.into_reader().take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(Error::Archive(format!("arquivo maior que {limit} bytes")));
    }
    Ok(text)
}

/// GET de uma URL permitida; a origem final também é conferida.
fn get(url: &str) -> Result<ureq::Response, Error> {
    if !allowed_url(url) {
        return Err(Error::Origin(url.to_string()));
    }
    let resp = agent().get(url).set("User-Agent", USER_AGENT).call().map_err(map_err)?;
    check_origin(&resp)?;
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::allowed_url;

    #[test]
    fn so_aceita_https_do_github() {
        assert!(allowed_url("https://github.com/o/r/releases/download/v/a.tar.xz"));
        assert!(allowed_url("https://api.github.com/repos/o/r/releases"));
        assert!(allowed_url("https://objects.githubusercontent.com/x/y"));
        assert!(allowed_url("https://github.com:443/o"));
    }

    #[test]
    fn recusa_outras_origens_e_truques_de_url() {
        assert!(!allowed_url("http://github.com/o/r"));
        assert!(!allowed_url("https://evil.example/github.com"));
        assert!(!allowed_url("https://github.com.evil.example/x"));
        assert!(!allowed_url("https://github.com@evil.example/x"));
        assert!(!allowed_url("https://evilgithub.com/x"));
        assert!(!allowed_url("ftp://github.com/x"));
    }
}
