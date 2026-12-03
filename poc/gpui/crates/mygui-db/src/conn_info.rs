use std::time::Duration;

use mysql::{OptsBuilder, SslOpts};

use crate::DbError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(900);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const KILL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const KILL_IO_TIMEOUT: Duration = Duration::from_secs(10);
const TCP_KEEPALIVE_TIME_MS: u32 = 15_000;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const TCP_KEEPALIVE_PROBE_INTERVAL_SECS: u32 = 5;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const TCP_KEEPALIVE_PROBE_COUNT: u32 = 3;
#[cfg(target_os = "linux")]
const TCP_USER_TIMEOUT_MS: u32 = 15_000;

/// Onde e como conectar. Vem de `MYGUI_DSN`, nunca da linha de comando (o `ps` mostraria a senha).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnInfo {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub db: Option<String>,
    pub ssl: bool,
}

impl ConnInfo {
    /// `mysql://usuário:senha@host:porta/banco?ssl=true`, o formato do `~/.myclirc`.
    pub fn from_url(url: &str) -> Result<Self, DbError> {
        let bad = |m: &str| DbError::InvalidUrl(m.into());
        let rest = url.strip_prefix("mysql://").ok_or_else(|| bad("a URL precisa começar com mysql://"))?;
        let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (auth, location) = main.rsplit_once('@').ok_or_else(|| bad("falta usuário@host"))?;
        let (user, password) = auth.split_once(':').unwrap_or((auth, ""));
        let (hostport, db) = location.split_once('/').unwrap_or((location, ""));
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().map_err(|_| bad(&format!("porta {p}")))?),
            None => (hostport, 3306),
        };
        Ok(ConnInfo {
            host: host.into(),
            port,
            user: percent_decode(user),
            password: percent_decode(password),
            db: (!db.is_empty()).then(|| percent_decode(db)),
            ssl: query.split('&').any(|kv| kv.eq_ignore_ascii_case("ssl=true")),
        })
    }

    /// `usuário@host:porta/banco`, sem a senha, para o cabeçalho da janela.
    pub fn label(&self) -> String {
        format!(
            "{}@{}:{}{}",
            self.user,
            self.host,
            self.port,
            self.db.as_deref().map(|d| format!("/{d}")).unwrap_or_default()
        )
    }

    fn base_opts(&self, connect_timeout: Duration, read_timeout: Duration, write_timeout: Duration) -> OptsBuilder {
        let opts = OptsBuilder::new()
            .ip_or_hostname(Some(self.host.clone()))
            .tcp_port(self.port)
            .user(Some(self.user.clone()))
            .pass(Some(self.password.clone()))
            .tcp_connect_timeout(Some(connect_timeout))
            .read_timeout(Some(read_timeout))
            .write_timeout(Some(write_timeout))
            .tcp_keepalive_time_ms(Some(TCP_KEEPALIVE_TIME_MS))
            .ssl_opts(self.ssl.then(SslOpts::default));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let opts = opts
            .tcp_keepalive_probe_interval_secs(Some(TCP_KEEPALIVE_PROBE_INTERVAL_SECS))
            .tcp_keepalive_probe_count(Some(TCP_KEEPALIVE_PROBE_COUNT));
        #[cfg(target_os = "linux")]
        let opts = opts.tcp_user_timeout_ms(Some(TCP_USER_TIMEOUT_MS));
        opts
    }

    pub(crate) fn opts(&self) -> OptsBuilder {
        self.base_opts(CONNECT_TIMEOUT, READ_TIMEOUT, WRITE_TIMEOUT).db_name(self.db.clone())
    }

    /// Opções para `KILL QUERY`: sem `db_name` (funciona mesmo se o banco foi removido) e timeouts curtos.
    pub(crate) fn kill_opts(&self) -> OptsBuilder {
        self.base_opts(KILL_CONNECT_TIMEOUT, KILL_IO_TIMEOUT, KILL_IO_TIMEOUT).db_name(None::<String>)
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_like_myclirc() {
        let c = ConnInfo::from_url("mysql://root:s%40nha@127.0.0.1:3398/demo?ssl=false").unwrap();
        assert_eq!(
            (c.host.as_str(), c.port, c.user.as_str(), c.password.as_str()),
            ("127.0.0.1", 3398, "root", "s@nha")
        );
        assert_eq!(c.db.as_deref(), Some("demo"));
        assert!(!c.ssl);
        assert!(ConnInfo::from_url("mysql://u@h/?ssl=true").unwrap().ssl);
        assert_eq!(c.label(), "root@127.0.0.1:3398/demo");
    }

    #[test]
    fn opts_configura_timeouts_e_keepalive() {
        let info = ConnInfo::from_url("mysql://root:demo@127.0.0.1:3398/app").unwrap();
        let opts = mysql::Opts::from(info.opts());
        assert_eq!(opts.get_db_name(), Some("app"));
        assert_eq!(opts.get_tcp_connect_timeout(), Some(CONNECT_TIMEOUT));
        assert_eq!(opts.get_read_timeout(), Some(&READ_TIMEOUT));
        assert_eq!(opts.get_write_timeout(), Some(&WRITE_TIMEOUT));
        assert_eq!(opts.get_tcp_keepalive_time_ms(), Some(TCP_KEEPALIVE_TIME_MS));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            assert_eq!(opts.get_tcp_keepalive_probe_interval_secs(), Some(TCP_KEEPALIVE_PROBE_INTERVAL_SECS));
            assert_eq!(opts.get_tcp_keepalive_probe_count(), Some(TCP_KEEPALIVE_PROBE_COUNT));
        }
        #[cfg(target_os = "linux")]
        assert_eq!(opts.get_tcp_user_timeout_ms(), Some(TCP_USER_TIMEOUT_MS));
    }

    #[test]
    fn kill_opts_omite_db_name_e_usa_timeouts_curtos() {
        let info = ConnInfo::from_url("mysql://root:demo@127.0.0.1:3398/banco_removido").unwrap();
        let opts = mysql::Opts::from(info.kill_opts());
        assert_eq!(opts.get_db_name(), None);
        assert_eq!(opts.get_tcp_connect_timeout(), Some(KILL_CONNECT_TIMEOUT));
        assert_eq!(opts.get_read_timeout(), Some(&KILL_IO_TIMEOUT));
        assert_eq!(opts.get_write_timeout(), Some(&KILL_IO_TIMEOUT));
        assert_eq!(opts.get_tcp_keepalive_time_ms(), Some(TCP_KEEPALIVE_TIME_MS));
    }
}
