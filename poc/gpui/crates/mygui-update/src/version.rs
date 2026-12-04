//! Versão SemVer 2.0 (`2.0.0-alpha.3`) com a ordem da especificação: a pré-release vem antes
//! da versão final, identificadores numéricos comparam como números e `alpha` < `alpha.1`.
use std::cmp::Ordering;
use std::fmt;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pre: Vec<Identifier>,
}

/// Ordem derivada: numéricos (por valor) antes dos alfanuméricos (por ordem ASCII).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Identifier {
    Numeric(u64),
    Alpha(String),
}

impl Version {
    /// Aceita `v` inicial e metadados de build (`+...`, ignorados na comparação).
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut parts = core.split('.');
        let major = number(parts.next()?)?;
        let minor = number(parts.next()?)?;
        let patch = number(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre {
            Some(pre) => pre.split('.').map(Identifier::parse).collect::<Option<Vec<_>>>()?,
            None => Vec::new(),
        };
        Some(Version { major, minor, patch, pre })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }
}

/// Número sem zeros à esquerda (`0` vale; `01` não).
fn number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    s.parse().ok()
}

impl Identifier {
    fn parse(s: &str) -> Option<Identifier> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        if s.bytes().all(|b| b.is_ascii_digit()) {
            return number(s).map(Identifier::Numeric);
        }
        Some(Identifier::Alpha(s.to_string()))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        for (i, id) in self.pre.iter().enumerate() {
            let sep = if i == 0 { '-' } else { '.' };
            match id {
                Identifier::Numeric(n) => write!(f, "{sep}{n}")?,
                Identifier::Alpha(s) => write!(f, "{sep}{s}")?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Version;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap_or_else(|| panic!("versão inválida no teste: {s}"))
    }

    #[test]
    fn ordena_pre_releases_como_semver() {
        let ordem = [
            "2.0.0-alpha",
            "2.0.0-alpha.1",
            "2.0.0-alpha.2",
            "2.0.0-alpha.3",
            "2.0.0-alpha.10",
            "2.0.0-beta.1",
            "2.0.0-rc.1",
            "2.0.0",
            "2.0.1",
            "2.1.0-alpha.1",
            "10.0.0",
        ];
        for par in ordem.windows(2) {
            assert!(v(par[0]) < v(par[1]), "{} deveria ser menor que {}", par[0], par[1]);
        }
    }

    #[test]
    fn exemplo_da_issue() {
        assert!(v("2.0.0-alpha.1") < v("2.0.0-alpha.3"));
        assert!(v("2.0.0-alpha.3") < v("2.0.0"));
        assert!(v("2.0.0") > v("2.0.0-rc.9"));
    }

    #[test]
    fn compara_numeros_do_nucleo_antes_do_sufixo() {
        assert!(v("1.9.0") < v("1.10.0"));
        assert!(v("1.10.0-alpha.1") > v("1.9.9"));
        assert!(v("0.9.0") < v("0.10.0"));
    }

    #[test]
    fn identificador_numerico_nao_vira_texto() {
        assert!(v("2.0.0-alpha.2") < v("2.0.0-alpha.10"));
        assert!(v("2.0.0-1") < v("2.0.0-alpha"));
    }

    #[test]
    fn aceita_v_inicial_e_ignora_metadados_de_build() {
        assert_eq!(v("v2.0.0-alpha.3"), v("2.0.0-alpha.3"));
        assert_eq!(v("2.0.0+abc.1"), v("2.0.0"));
    }

    #[test]
    fn detecta_pre_release() {
        assert!(v("2.0.0-alpha.3").is_prerelease());
        assert!(!v("2.0.0").is_prerelease());
    }

    #[test]
    fn exibe_como_foi_escrito() {
        assert_eq!(v("v2.0.0-alpha.3").to_string(), "2.0.0-alpha.3");
        assert_eq!(v("2.0.0").to_string(), "2.0.0");
    }

    #[test]
    fn recusa_formatos_invalidos() {
        for ruim in [
            "",
            "v",
            "2",
            "2.0",
            "2.0.0.1",
            "2.0.0-",
            "2.0.0-alpha..1",
            "2.0.0-01",
            "2.x.0",
            "2.0.0-a_b",
            "01.0.0",
            "2.0.0-alpha!",
        ] {
            assert!(Version::parse(ruim).is_none(), "deveria recusar {ruim:?}");
        }
    }
}
