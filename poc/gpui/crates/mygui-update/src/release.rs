//! Escolha da release: canal (pré-release só para quem já está numa pré-release), asset do
//! pacote (`.tar.xz` + `.sha256`, nomes como o workflow `prerelease-v2.yml` publica) e
//! extração do executável do pacote.
use std::fs::File;
use std::io::BufReader;
use std::path::{Component, Path};

use crate::Error;
use crate::net::allowed_url;
use crate::version::Version;

/// Plataforma do pacote publicado (o que o workflow gera). `None` quando este build não tem
/// pacote correspondente: aí o app nunca oferece atualização.
pub const PLATFORM: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("linux-x86_64")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("macos-arm64")
} else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
    Some("windows-x64")
} else {
    None
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: Version,
    pub prerelease: bool,
    pub draft: bool,
    pub assets: Vec<Asset>,
}

/// Um pacote pronto para instalar: a release, o `.tar.xz` e o `.sha256` dela.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub tag: String,
    pub version: Version,
    pub archive: Asset,
    pub checksum: Asset,
    pub signature: Option<Asset>,
}

impl Package {
    pub fn uses_installer(&self) -> bool {
        !self.archive.name.ends_with(".tar.xz")
    }

    pub fn release_page(&self) -> String {
        format!("https://github.com/{}/releases/tag/{}", crate::net::REPO, self.tag)
    }
}

/// Lê a resposta de `GET /repos/{repo}/releases`. Entradas sem tag SemVer são ignoradas.
pub fn parse_releases(json: &str) -> Result<Vec<Release>, Error> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|e| Error::Api(e.to_string()))?;
    let list = value.as_array().ok_or_else(|| Error::Api("a lista de releases não é um array".into()))?;
    Ok(list.iter().filter_map(parse_release).collect())
}

fn parse_release(rel: &serde_json::Value) -> Option<Release> {
    let tag = rel.get("tag_name")?.as_str()?.to_string();
    let version = Version::parse(&tag)?;
    let assets = rel
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    Some(Asset {
                        name: a.get("name")?.as_str()?.to_string(),
                        url: a.get("browser_download_url")?.as_str()?.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Release {
        tag,
        version,
        prerelease: rel.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false),
        draft: rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false),
        assets,
    })
}

/// Canal: quem está numa pré-release (`-alpha.`, `-beta.`, `-rc.`) também recebe pré-releases;
/// quem está numa versão estável só recebe releases marcadas como não pré-release.
pub fn accepts_channel(current: &Version, release: &Release) -> bool {
    if current.is_prerelease() {
        return true;
    }
    !release.prerelease && !release.version.is_prerelease()
}

/// Pacote de `release` para `platform`, se ambos os arquivos existem e vêm de origem confiável.
pub fn package_for(release: &Release, platform: &str) -> Option<Package> {
    let extension = match platform {
        "linux-x86_64" => "tar.xz",
        "macos-arm64" => "dmg",
        "windows-x64" => "msi",
        _ => return None,
    };
    let archive_name = format!("my-gui-{}-{platform}.{extension}", release.tag);
    let checksum_name = format!("{archive_name}.sha256");
    let find = |name: &str| release.assets.iter().find(|a| a.name == name).cloned();
    let archive = find(&archive_name)?;
    let checksum = find(&checksum_name)?;
    if !allowed_url(&archive.url) || !allowed_url(&checksum.url) {
        return None;
    }
    let signature = find(&format!("{checksum_name}.sig")).filter(|asset| allowed_url(&asset.url));
    Some(Package { tag: release.tag.clone(), version: release.version.clone(), archive, checksum, signature })
}

/// A versão mais nova que `current` no canal dele e com pacote para `platform`.
pub fn select_update(releases: &[Release], current: &Version, platform: &str) -> Option<Package> {
    let mut best: Option<Package> = None;
    for rel in releases {
        if rel.draft || rel.version <= *current || !accepts_channel(current, rel) {
            continue;
        }
        let Some(pkg) = package_for(rel, platform) else { continue };
        if best.as_ref().is_none_or(|b| pkg.version > b.version) {
            best = Some(pkg);
        }
    }
    best
}

/// Extrai só `my-gui-<tag>/my-gui` do pacote para `dest`. Outros arquivos (LICENSE, LEIA-ME)
/// são ignorados, e caminhos fora da pasta do pacote nunca são escritos.
pub fn extract_binary(archive: &Path, tag: &str, dest: &Path) -> Result<(), Error> {
    let dir = format!("my-gui-{tag}");
    let file = BufReader::new(File::open(archive)?);
    let mut tar = tar::Archive::new(liblzma::read::XzDecoder::new(file));
    for entry in tar.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path()?.into_owned();
        let mut parts = path.components();
        let wanted = match (parts.next(), parts.next(), parts.next()) {
            (Some(Component::Normal(d)), Some(Component::Normal(f)), None) => d == dir.as_str() && f == "my-gui",
            _ => false,
        };
        if wanted {
            entry.unpack(dest)?;
            return Ok(());
        }
    }
    Err(Error::Archive(format!("o pacote não tem {dir}/my-gui")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::scratch;

    const PLAT: &str = "linux-x86_64";

    fn asset(name: &str) -> Asset {
        Asset { name: name.into(), url: format!("https://github.com/o/r/releases/download/x/{name}") }
    }

    /// Release com o par `.tar.xz` + `.sha256` para `PLAT`, salvo se `com_pacote` for falso.
    fn release(tag: &str, prerelease: bool, com_pacote: bool) -> Release {
        let mut assets = Vec::new();
        if com_pacote {
            let tar = format!("my-gui-{tag}-{PLAT}.tar.xz");
            assets.push(asset(&format!("{tar}.sha256")));
            assets.push(asset(&tar));
        }
        Release { tag: tag.into(), version: Version::parse(tag).unwrap(), prerelease, draft: false, assets }
    }

    fn cur(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn versao_pre_release_ve_pre_releases_mais_novas() {
        let rels = [release("v2.0.0-alpha.1", true, true), release("v2.0.0-alpha.3", true, true)];
        let pkg = select_update(&rels, &cur("2.0.0-alpha.1"), PLAT).expect("alpha.3 deve ser oferecida");
        assert_eq!(pkg.tag, "v2.0.0-alpha.3");
        assert_eq!(pkg.archive.name, "my-gui-v2.0.0-alpha.3-linux-x86_64.tar.xz");
        assert_eq!(pkg.checksum.name, "my-gui-v2.0.0-alpha.3-linux-x86_64.tar.xz.sha256");
    }

    #[test]
    fn versao_estavel_ignora_pre_releases() {
        let rels = [release("v2.0.0-alpha.9", true, true), release("v2.0.0-rc.1", true, true)];
        assert!(select_update(&rels, &cur("1.9.0"), PLAT).is_none());
        assert!(select_update(&[release("v2.0.0-alpha.9", true, true)], &cur("2.0.0"), PLAT).is_none());
    }

    #[test]
    fn versao_estavel_aceita_so_release_final() {
        let rels = [release("v2.0.1", false, true), release("v2.0.2-beta.1", false, true)];
        let pkg = select_update(&rels, &cur("2.0.0"), PLAT).expect("2.0.1 é estável");
        assert_eq!(pkg.tag, "v2.0.1");
    }

    #[test]
    fn release_final_substitui_pre_release_do_mesmo_numero() {
        let rels = [release("v2.0.0", false, true), release("v2.0.0-rc.2", true, true)];
        let pkg = select_update(&rels, &cur("2.0.0-rc.1"), PLAT).unwrap();
        assert_eq!(pkg.tag, "v2.0.0");
    }

    #[test]
    fn nao_oferece_versao_igual_ou_mais_antiga() {
        let rels = [release("v2.0.0-alpha.3", true, true), release("v2.0.0-alpha.2", true, true)];
        assert!(select_update(&rels, &cur("2.0.0-alpha.3"), PLAT).is_none());
    }

    #[test]
    fn exige_os_dois_arquivos_do_asset() {
        assert!(select_update(&[release("v2.0.0-alpha.4", true, false)], &cur("2.0.0-alpha.3"), PLAT).is_none());
        let mut so_tar = release("v2.0.0-alpha.4", true, true);
        so_tar.assets.retain(|a| !a.name.ends_with(".sha256"));
        assert!(select_update(&[so_tar], &cur("2.0.0-alpha.3"), PLAT).is_none());
    }

    #[test]
    fn asset_de_outra_plataforma_nao_serve() {
        let rel = release("v2.0.0-alpha.4", true, true);
        assert!(select_update(&[rel], &cur("2.0.0-alpha.3"), "windows-x86_64").is_none());
    }

    #[test]
    fn ignora_drafts_e_urls_fora_do_github() {
        let mut draft = release("v2.0.0-alpha.5", true, true);
        draft.draft = true;
        assert!(select_update(&[draft], &cur("2.0.0-alpha.3"), PLAT).is_none());
        let mut fora = release("v2.0.0-alpha.5", true, true);
        fora.assets[0].url = "https://evil.example/x.sha256".into();
        assert!(select_update(&[fora], &cur("2.0.0-alpha.3"), PLAT).is_none());
    }

    #[test]
    fn escolhe_a_mais_nova_entre_as_validas() {
        let rels = [
            release("v2.0.0-alpha.2", true, true),
            release("v2.0.0-alpha.4", true, false),
            release("v2.0.0-alpha.3", true, true),
        ];
        assert_eq!(select_update(&rels, &cur("2.0.0-alpha.1"), PLAT).unwrap().tag, "v2.0.0-alpha.3");
    }

    #[test]
    fn le_a_resposta_da_api() {
        let json = r#"[
          {"tag_name":"v2.0.0-alpha.3","prerelease":true,"draft":false,
           "assets":[{"name":"my-gui-v2.0.0-alpha.3-linux-x86_64.tar.xz",
                      "browser_download_url":"https://github.com/o/r/releases/download/v/a.tar.xz"},
                     {"name":"my-gui-v2.0.0-alpha.3-linux-x86_64.tar.xz.sha256",
                      "browser_download_url":"https://github.com/o/r/releases/download/v/a.sha256"}]},
          {"tag_name":"lixo","prerelease":false,"draft":false,"assets":[]}
        ]"#;
        let rels = parse_releases(json).unwrap();
        assert_eq!(rels.len(), 1, "tag fora do SemVer é ignorada");
        let pkg = select_update(&rels, &cur("2.0.0-alpha.1"), PLAT).unwrap();
        assert_eq!(pkg.archive.url, "https://github.com/o/r/releases/download/v/a.tar.xz");
        assert!(parse_releases("{}").is_err());
    }

    #[test]
    fn finds_macos_and_windows_installers() {
        for (platform, extension) in [("macos-arm64", "dmg"), ("windows-x64", "msi")] {
            let mut release = release("v2.0.0", false, false);
            let name = format!("my-gui-v2.0.0-{platform}.{extension}");
            release.assets.extend([
                asset(&name),
                asset(&format!("{name}.sha256")),
                asset(&format!("{name}.sha256.sig")),
            ]);
            let package = package_for(&release, platform).unwrap();
            assert_eq!(package.archive.name, name);
            assert!(package.uses_installer());
            assert!(package.signature.is_some());
        }
    }

    /// Monta `pacote.tar.xz` com as entradas dadas (caminho, conteúdo).
    fn make_archive(path: &Path, entries: &[(&str, &[u8])]) {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, data) in entries {
            let mut h = tar::Header::new_gnu();
            // Nome gravado direto no cabeçalho: `append_data` recusaria `..`, que o teste quer.
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_cksum();
            tar.append(&h, *data).unwrap();
        }
        let raw = tar.into_inner().unwrap();
        let mut enc = liblzma::write::XzEncoder::new(Vec::new(), 6);
        std::io::Write::write_all(&mut enc, &raw).unwrap();
        std::fs::write(path, enc.finish().unwrap()).unwrap();
    }

    #[test]
    fn extrai_so_o_executavel_do_pacote() {
        let dir = scratch("extrai");
        let archive = dir.join("pacote.tar.xz");
        make_archive(
            &archive,
            &[
                ("my-gui-v2.0.0-alpha.3/LICENSE", b"GPL"),
                ("my-gui-v2.0.0-alpha.3/my-gui", b"binario novo"),
                ("my-gui-v2.0.0-alpha.3/LEIA-ME.txt", b"oi"),
            ],
        );
        let dest = dir.join("staged");
        extract_binary(&archive, "v2.0.0-alpha.3", &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"binario novo");
        assert!(!dir.join("LICENSE").exists());
    }

    #[test]
    fn recusa_pacote_sem_o_executavel_ou_com_caminho_suspeito() {
        let dir = scratch("extrai-ruim");
        let sem = dir.join("sem.tar.xz");
        make_archive(&sem, &[("my-gui-v2.0.0-alpha.3/LICENSE", b"GPL")]);
        assert!(extract_binary(&sem, "v2.0.0-alpha.3", &dir.join("x")).is_err());

        let fuga = dir.join("fuga.tar.xz");
        make_archive(&fuga, &[("../my-gui", b"malicioso"), ("outra-pasta/my-gui", b"malicioso")]);
        assert!(extract_binary(&fuga, "v2.0.0-alpha.3", &dir.join("y")).is_err());
        assert!(!dir.join("y").exists());
    }
}
