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
        self.check_url(RELEASES_URL, check_origin, current, platform)
    }

    fn check_url(
        &mut self,
        url: &str,
        verify_origin: fn(&ureq::Response) -> Result<(), Error>,
        current: &Version,
        platform: &str,
    ) -> Result<Option<Package>, Error> {
        let mut req = agent().get(url).set("User-Agent", USER_AGENT).set("Accept", "application/vnd.github+json");
        if let (Some(etag), Some(_)) = (&self.etag, &self.releases) {
            req = req.set("If-None-Match", etag);
        }
        let resp = req.call().map_err(map_err)?;
        verify_origin(&resp)?;
        if resp.status() == 304 {
            if let Some(etag) = resp.header("ETag") {
                self.etag = Some(etag.to_owned());
            }
        } else {
            let etag = resp.header("ETag").map(str::to_owned);
            let mut body = String::new();
            resp.into_reader().take(MAX_RELEASES).read_to_string(&mut body)?;
            self.releases = Some(crate::release::parse_releases(&body)?);
            self.etag = etag;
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
pub(crate) fn get(url: &str) -> Result<ureq::Response, Error> {
    if !allowed_url(url) {
        return Err(Error::Origin(url.to_string()));
    }
    let resp = agent().get(url).set("User-Agent", USER_AGENT).call().map_err(map_err)?;
    check_origin(&resp)?;
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;
    use std::thread;

    use super::{Checker, allowed_url, check_origin};
    use crate::Error;
    use crate::version::Version;

    const SAMPLE_RELEASES: &str = r#"[
      {
        "tag_name": "v2.0.0-alpha.6",
        "prerelease": true,
        "draft": false,
        "assets": [
          {
            "name": "my-gui-v2.0.0-alpha.6-linux-x86_64.tar.xz",
            "browser_download_url": "https://github.com/o/r/releases/download/v2.0.0-alpha.6/a.tar.xz"
          },
          {
            "name": "my-gui-v2.0.0-alpha.6-linux-x86_64.tar.xz.sha256",
            "browser_download_url": "https://github.com/o/r/releases/download/v2.0.0-alpha.6/a.sha256"
          }
        ]
      }
    ]"#;

    fn read_http_headers(stream: &mut std::net::TcpStream) -> Vec<String> {
        let mut reader = BufReader::new(stream);
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).unwrap();
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            lines.push(line.trim_end_matches(['\r', '\n']).to_string());
        }
        lines
    }

    fn header_value<'a>(headers: &'a [String], name: &str) -> Option<&'a str> {
        headers.iter().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    fn accept_any_origin(_: &ureq::Response) -> Result<(), Error> {
        Ok(())
    }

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

    #[test]
    fn trata_304_com_etag_e_mantem_releases_em_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/releases");

        let server = thread::spawn(move || {
            // 1ª checagem: sem If-None-Match -> 200 com ETag
            let (mut s1, _) = listener.accept().unwrap();
            let h1 = read_http_headers(&mut s1);
            assert!(header_value(&h1, "If-None-Match").is_none(), "1ª checagem não deve enviar If-None-Match: {h1:?}");
            write!(
                s1,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: W/\"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                SAMPLE_RELEASES.len(),
                SAMPLE_RELEASES
            )
            .unwrap();

            // 2ª checagem: envia If-None-Match: W/"v1" -> 304 com novo ETag e corpo vazio
            let (mut s2, _) = listener.accept().unwrap();
            let h2 = read_http_headers(&mut s2);
            assert_eq!(header_value(&h2, "If-None-Match"), Some("W/\"v1\""));
            write!(s2, "HTTP/1.1 304 Not Modified\r\nETag: W/\"v2\"\r\nConnection: close\r\n\r\n").unwrap();

            // 3ª checagem: envia If-None-Match: W/"v2" -> 304 sem ETag (mantém o anterior)
            let (mut s3, _) = listener.accept().unwrap();
            let h3 = read_http_headers(&mut s3);
            assert_eq!(header_value(&h3, "If-None-Match"), Some("W/\"v2\""));
            write!(s3, "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n").unwrap();
        });

        let mut checker = Checker::default();
        let current = Version::parse("2.0.0-alpha.5").unwrap();

        let pkg1 = checker.check_url(&url, accept_any_origin, &current, "linux-x86_64").unwrap().unwrap();
        assert_eq!(pkg1.tag, "v2.0.0-alpha.6");
        assert_eq!(checker.etag.as_deref(), Some("W/\"v1\""));

        let pkg2 = checker.check_url(&url, accept_any_origin, &current, "linux-x86_64").unwrap().unwrap();
        assert_eq!(pkg2, pkg1);
        assert_eq!(checker.etag.as_deref(), Some("W/\"v2\""));

        // Já atualizado: 304 sem novo ETag mantém o ETag anterior e devolve Ok(None) sem erro
        let newer = Version::parse("2.0.0-alpha.6").unwrap();
        assert!(checker.check_url(&url, accept_any_origin, &newer, "linux-x86_64").unwrap().is_none());
        assert_eq!(checker.etag.as_deref(), Some("W/\"v2\""));

        server.join().unwrap();
    }

    #[test]
    fn recusa_304_de_origem_nao_permitida_sem_alterar_etag() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/releases");

        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = read_http_headers(&mut s);
            write!(s, "HTTP/1.1 304 Not Modified\r\nETag: W/\"evil\"\r\nConnection: close\r\n\r\n").unwrap();
        });

        let mut checker = Checker { etag: Some("W/\"old\"".into()), releases: None };
        let current = Version::parse("2.0.0-alpha.5").unwrap();
        let err = checker.check_url(&url, check_origin, &current, "linux-x86_64").unwrap_err();
        assert!(matches!(err, Error::Origin(_)), "esperado Error::Origin, veio {err:?}");
        assert_eq!(checker.etag.as_deref(), Some("W/\"old\""));

        server.join().unwrap();
    }
}
