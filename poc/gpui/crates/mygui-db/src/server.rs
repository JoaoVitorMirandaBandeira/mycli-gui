//! Identificação do servidor (MySQL × MariaDB) a partir do texto de `VERSION()`.

/// Sabor do servidor.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    #[default]
    MySql,
    MariaDb,
}

/// Sabor e versão reais do servidor.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ServerInfo {
    pub flavor: Flavor,
    pub version: (u16, u16, u16),
}

impl ServerInfo {
    /// Lê `8.4.0-log`, `10.11.6-MariaDB-1:10.11.6+maria~ubu2204` ou o banner antigo do MariaDB
    /// (`5.5.5-10.11.6-MariaDB`, que o servidor manda por compatibilidade de replicação).
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let flavor = if raw.to_ascii_lowercase().contains("mariadb") { Flavor::MariaDb } else { Flavor::MySql };
        let text = raw.strip_prefix("5.5.5-").filter(|_| flavor == Flavor::MariaDb).unwrap_or(raw);
        let mut parts = text.splitn(3, '.');
        let mut next = |last: bool| -> Option<u16> {
            let part = parts.next()?;
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            // Só o último componente pode vir seguido de sufixo (`-log`); os outros precisam ser só números.
            if !last && digits.len() != part.len() {
                return None;
            }
            digits.parse().ok()
        };
        let major = next(false)?;
        let minor = next(false)?;
        let patch = next(true).unwrap_or(0);
        Some(ServerInfo { flavor, version: (major, minor, patch) })
    }

    /// `8.4.0`.
    pub fn version_string(&self) -> String {
        let (a, b, c) = self.version;
        format!("{a}.{b}.{c}")
    }

    /// `MySQL 8.4.0` ou `MariaDB 10.11.6`, para o cabeçalho.
    pub fn label(&self) -> String {
        let name = match self.flavor {
            Flavor::MySql => "MySQL",
            Flavor::MariaDb => "MariaDB",
        };
        format!("{name} {}", self.version_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(raw: &str) -> (Flavor, String) {
        let i = ServerInfo::parse(raw).unwrap_or_else(|| panic!("não leu {raw:?}"));
        (i.flavor, i.version_string())
    }

    #[test]
    fn mysql() {
        assert_eq!(info("8.4.0"), (Flavor::MySql, "8.4.0".into()));
        assert_eq!(info("8.0.36-0ubuntu0.22.04.1"), (Flavor::MySql, "8.0.36".into()));
        assert_eq!(info("5.7.44-log"), (Flavor::MySql, "5.7.44".into()));
        assert_eq!(info(" 8.4.0-test\n"), (Flavor::MySql, "8.4.0".into()));
    }

    #[test]
    fn mariadb_sem_o_prefixo_5_5_5() {
        assert_eq!(info("10.11.6-MariaDB-1:10.11.6+maria~ubu2204"), (Flavor::MariaDb, "10.11.6".into()));
        assert_eq!(info("5.5.5-10.11.6-MariaDB"), (Flavor::MariaDb, "10.11.6".into()));
        assert_eq!(info("5.5.5-11.4.7-MariaDB-log"), (Flavor::MariaDb, "11.4.7".into()));
        assert_eq!(info("5.5.5-10.0.17-mariadb"), (Flavor::MariaDb, "10.0.17".into()));
    }

    #[test]
    fn mysql_5_5_5_de_verdade_continua_5_5_5() {
        assert_eq!(info("5.5.5"), (Flavor::MySql, "5.5.5".into()));
        assert_eq!(info("5.5.5-log"), (Flavor::MySql, "5.5.5".into()));
    }

    #[test]
    fn sem_patch_ou_ilegivel() {
        assert_eq!(info("8.4"), (Flavor::MySql, "8.4.0".into()));
        assert!(ServerInfo::parse("").is_none());
        assert!(ServerInfo::parse("abc").is_none());
        assert!(ServerInfo::parse("8").is_none());
        assert!(ServerInfo::parse("8.x.1").is_none());
    }

    #[test]
    fn rotulo() {
        assert_eq!(ServerInfo::parse("8.4.0").unwrap().label(), "MySQL 8.4.0");
        assert_eq!(ServerInfo::parse("5.5.5-10.11.6-MariaDB").unwrap().label(), "MariaDB 10.11.6");
    }
}
