use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use mysql::consts::CapabilityFlags;
use mysql::{ClientIdentity, Conn, OptsBuilder, SslOpts};

use crate::{DbError, DbResult};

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

/// Política TLS da conexão, compatível com `--ssl-mode` do MySQL/mycli (#23).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SslMode {
    /// Sem TLS.
    #[default]
    Disabled,
    /// Tenta TLS (sem validar certificado) e cai para conexão sem TLS se o servidor não suportar.
    Preferred,
    /// Exige TLS sem validar certificado nem hostname (compatível com `?ssl=true` da v1,
    /// certificados autoassinados do MySQL/MariaDB padrão e túneis SSH).
    Required,
    /// Exige TLS e valida a cadeia do certificado (CA customizada ou CAs do sistema + Mozilla),
    /// sem validar o nome do host (útil com túnel SSH ou IP).
    VerifyCa,
    /// Exige TLS e valida a cadeia do certificado e o nome do host.
    VerifyIdentity,
}

impl SslMode {
    /// Todos os modos, na ordem do menu do formulário.
    pub const ALL: [Self; 5] = [Self::Disabled, Self::Preferred, Self::Required, Self::VerifyCa, Self::VerifyIdentity];

    /// Rótulo curto para a interface: o nome do `--ssl-mode` e o que ele faz.
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "DISABLED · sem TLS",
            Self::Preferred => "PREFERRED · tenta TLS, sem validar",
            Self::Required => "REQUIRED · exige TLS, sem validar",
            Self::VerifyCa => "VERIFY_CA · valida a cadeia (CA)",
            Self::VerifyIdentity => "VERIFY_IDENTITY · valida cadeia e host",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "disabled" | "off" | "false" => Some(Self::Disabled),
            "preferred" | "auto" => Some(Self::Preferred),
            "required" | "on" => Some(Self::Required),
            "verify-ca" | "verify_ca" => Some(Self::VerifyCa),
            "verify-identity" | "verify_identity" => Some(Self::VerifyIdentity),
            _ => None,
        }
    }

    /// Valida o certificado do servidor (cadeia, e no `VerifyIdentity` também o host).
    pub fn verifies_cert(self) -> bool {
        matches!(self, Self::VerifyCa | Self::VerifyIdentity)
    }

    /// A conexão só abre com TLS: se o servidor não oferecer, falha em vez de seguir sem.
    pub fn requires_tls(self) -> bool {
        matches!(self, Self::Required | Self::VerifyCa | Self::VerifyIdentity)
    }

    /// O risco do modo, para o aviso do formulário (#174); `None` no `VerifyIdentity`.
    pub fn risk(self) -> Option<&'static str> {
        match self {
            Self::Disabled => Some("⚠ Sem TLS: senha e dados trafegam sem criptografia."),
            Self::Preferred => Some(
                "⚠ Se o servidor não tiver TLS, conecta sem criptografia; com TLS, aceita qualquer \
                 certificado (não protege contra intermediário, MITM). Fora da rede local, prefira VERIFY_IDENTITY.",
            ),
            Self::Required => Some(
                "⚠ Criptografa, mas aceita qualquer certificado: não protege contra intermediário (MITM). \
                 Fora da rede local, prefira VERIFY_IDENTITY.",
            ),
            Self::VerifyCa => Some("Valida a cadeia, mas não o nome do host (útil com túnel SSH ou IP)."),
            Self::VerifyIdentity => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Preferred => "preferred",
            Self::Required => "required",
            Self::VerifyCa => "verify-ca",
            Self::VerifyIdentity => "verify-identity",
        }
    }
}

/// O TLS que a sessão de fato usa, lido de `Ssl_cipher` depois de conectar (#23, #174).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsState {
    /// Sessão com TLS, com esta cifra.
    Cipher(String),
    /// Sessão sem TLS.
    Plain,
    /// Não deu para ler `Ssl_cipher` (sem permissão, servidor que não expõe a variável…).
    Unknown,
}

impl TlsState {
    /// O resultado de [`crate::Session::ssl_cipher`]: erro vira `Unknown`, nunca "sem TLS".
    pub fn from_query(r: DbResult<Option<String>>) -> Self {
        match r {
            Ok(Some(cipher)) => Self::Cipher(cipher),
            Ok(None) => Self::Plain,
            Err(_) => Self::Unknown,
        }
    }

    /// O cadeado do cabeçalho; `None` quando o TLS nem foi pedido (`Disabled`).
    /// Com `Unknown`, os modos que exigem TLS mostram o cadeado mesmo assim: sem TLS a conexão
    /// nem teria aberto. Modos que não validam o certificado avisam disso.
    pub fn badge(&self, mode: SslMode) -> Option<String> {
        if mode == SslMode::Disabled {
            return None;
        }
        let unverified = if mode.verifies_cert() { "" } else { " · ⚠ certificado não validado" };
        Some(match self {
            Self::Cipher(cipher) => format!("🔒 {cipher}{unverified}"),
            Self::Plain => "🔓 sem TLS".into(),
            Self::Unknown if mode.requires_tls() => format!("🔒 TLS{unverified}"),
            Self::Unknown => "❔ TLS não confirmado".into(),
        })
    }
}

/// Onde e como conectar. Vem de `MYGUI_DSN` ou `~/.myclirc`, nunca da linha de comando (o `ps`
/// mostraria a senha).
#[derive(Clone, PartialEq, Eq)]
pub struct ConnInfo {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// `None` = senha omitida (a interface pergunta ao conectar); `Some("")` = senha vazia de propósito.
    pub password: Option<String>,
    pub db: Option<String>,
    pub ssl_mode: SslMode,
    pub ssl_ca: Option<PathBuf>,
    pub ssl_cert: Option<PathBuf>,
    pub ssl_key: Option<PathBuf>,
    /// Túnel SSH (#29): host do `~/.ssh/config` ou `usuário@bastion`; `None` = conexão direta.
    pub ssh_host: Option<String>,
    /// Permite buscar a chave pública RSA do servidor sem TLS (`sha256_password`).
    pub allow_public_key_retrieval: bool,
    /// Caminho local da chave pública RSA do servidor (`.pem`), evitando busca pela rede.
    pub server_key_path: Option<PathBuf>,
}

impl fmt::Debug for ConnInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnInfo")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &"***")
            .field("db", &self.db)
            .field("ssl_mode", &self.ssl_mode)
            .field("ssl_ca", &self.ssl_ca)
            .field("ssl_cert", &self.ssl_cert)
            .field("ssl_key", &self.ssl_key)
            .field("ssh_host", &self.ssh_host)
            .field("allow_public_key_retrieval", &self.allow_public_key_retrieval)
            .field("server_key_path", &self.server_key_path)
            .finish()
    }
}

impl ConnInfo {
    /// `mysql://usuário:senha@host:porta/banco?ssl=true`, o formato do `~/.myclirc`.
    /// Suporta também `ssl_mode` (`disabled`, `preferred`, `required`, `verify-ca`,
    /// `verify-identity`), `ssl_ca`, `ssl_cert`, `ssl_key` e `ssh_host` (túnel SSH, #29).
    pub fn from_url(url: &str) -> Result<Self, DbError> {
        let bad = |m: &str| DbError::InvalidUrl(m.into());
        // `#` começa um fragmento (como no urlparse da v1): não faz parte da URL
        let url = url.split_once('#').map_or(url, |(u, _)| u);
        let rest = strip_scheme(url).ok_or_else(|| bad("a URL precisa começar com mysql:// ou mariadb://"))?;
        let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
        // sem `@` não há usuário (a v1 lê como usuário vazio)
        let (auth, location) = main.rsplit_once('@').unwrap_or(("", main));
        // `usuário@host` omite a senha (a interface pergunta); `usuário:@host` é senha vazia
        let (user, password) = match auth.split_once(':') {
            Some((user, password)) => (user, Some(password)),
            None => (auth, None),
        };
        let (hostport, db) = location.split_once('/').unwrap_or((location, ""));
        let (host, port) = split_host_port(hostport).ok_or_else(|| bad("endereço do servidor inválido"))?;
        if host.is_empty() {
            return Err(bad("falta o servidor (host)"));
        }
        let port: u16 = match port {
            Some(p) => p.parse().ok().filter(|&p| p > 0).ok_or_else(|| bad("porta inválida"))?,
            None => 3306,
        };
        // o nome do banco não tem `/`: o que vem depois (uma barra final) é ignorado
        let db = db.split('/').next().unwrap_or("");

        let mut ssl_flag: Option<bool> = None;
        let mut ssl_mode: Option<SslMode> = None;
        let mut ssl_ca: Option<PathBuf> = None;
        let mut ssl_cert: Option<PathBuf> = None;
        let mut ssl_key: Option<PathBuf> = None;
        let mut ssh_host: Option<String> = None;
        let mut allow_public_key_retrieval = false;
        let mut server_key_path: Option<PathBuf> = None;

        for kv in query.split('&').filter(|s| !s.is_empty()) {
            let Some((k, v)) = kv.split_once('=') else { continue };
            let v = percent_decode(v);
            match k.to_ascii_lowercase().as_str() {
                "ssl" => {
                    ssl_flag = Some(parse_bool(&v).ok_or_else(|| bad("parâmetro ssl inválido"))?);
                }
                "ssl_mode" | "ssl-mode" => {
                    ssl_mode = Some(SslMode::parse(&v).ok_or_else(|| {
                        bad("ssl_mode inválido (use disabled, preferred, required, verify-ca ou verify-identity)")
                    })?);
                }
                "ssl_ca" | "ssl-ca" if !v.is_empty() => ssl_ca = Some(PathBuf::from(v)),
                "ssl_cert" | "ssl-cert" if !v.is_empty() => ssl_cert = Some(PathBuf::from(v)),
                "ssl_key" | "ssl-key" if !v.is_empty() => ssl_key = Some(PathBuf::from(v)),
                "ssh_host" | "ssh-host" if !v.is_empty() => {
                    if !crate::tunnel::valid_dest(&v) {
                        return Err(bad("ssh_host inválido"));
                    }
                    ssh_host = Some(v);
                }
                "allow_public_key_retrieval" | "allow-public-key-retrieval" | "allowpublickeyretrieval" => {
                    allow_public_key_retrieval =
                        parse_bool(&v).ok_or_else(|| bad("parâmetro allow_public_key_retrieval inválido"))?;
                }
                "server_key_path" | "server-key-path" | "serverrsapublickeyfile" if !v.is_empty() => {
                    server_key_path = Some(PathBuf::from(v));
                }
                _ => {}
            }
        }

        if ssl_cert.is_some() != ssl_key.is_some() {
            return Err(bad("ssl_cert e ssl_key precisam ser informados juntos"));
        }

        let ssl_mode = match (ssl_mode, ssl_flag) {
            (Some(mode), _) => mode,
            (None, Some(false)) => SslMode::Disabled,
            (None, Some(true)) => {
                if ssl_ca.is_some() {
                    SslMode::VerifyCa
                } else {
                    SslMode::Required
                }
            }
            (None, None) => {
                if ssl_ca.is_some() {
                    SslMode::VerifyCa
                } else if ssl_cert.is_some() {
                    SslMode::Required
                } else {
                    SslMode::Disabled
                }
            }
        };

        Ok(ConnInfo {
            host: host.into(),
            port,
            user: percent_decode(user),
            password: password.map(percent_decode),
            db: (!db.is_empty()).then(|| percent_decode(db)),
            ssl_mode,
            ssl_ca,
            ssl_cert,
            ssl_key,
            ssh_host,
            allow_public_key_retrieval,
            server_key_path,
        })
    }

    /// A URL do `~/.myclirc` que `from_url` lê de volta igual: usuário, senha e banco com
    /// `%`-escape, IPv6 entre colchetes e o TLS como `?ssl=false`/`?ssl=true` (o que o `mycli`
    /// entende) ou `ssl_mode`/`ssl_ca`/`ssl_cert`/`ssl_key` nos modos que isso não expressa.
    /// Senha omitida sai sem os dois pontos; senha vazia, com eles (`usuário:@host`).
    pub fn to_url(&self) -> String {
        let mut url = String::from("mysql://");
        if !self.user.is_empty() || self.password.is_some() {
            url.push_str(&percent_encode(&self.user));
            if let Some(password) = &self.password {
                url.push(':');
                url.push_str(&percent_encode(password));
            }
            url.push('@');
        }
        if self.host.contains(':') {
            url.push_str(&format!("[{}]", self.host));
        } else {
            url.push_str(&self.host);
        }
        url.push_str(&format!(":{}/", self.port));
        if let Some(db) = &self.db {
            url.push_str(&percent_encode(db));
        }
        let plain = self.ssl_ca.is_none() && self.ssl_cert.is_none() && self.ssl_key.is_none();
        // o mycli não lê `ssl_mode` da URL (só `--ssl-mode`/config, com auto/on/off): nos modos que
        // exigem TLS, `ssl=true` junto faz o mycli criptografar também; aqui `ssl_mode` vence
        let mut params: Vec<String> = match (self.ssl_mode, plain) {
            (SslMode::Disabled, true) => vec!["ssl=false".into()],
            (SslMode::Required, true) => vec!["ssl=true".into()],
            (mode, _) if mode.requires_tls() => vec!["ssl=true".into(), format!("ssl_mode={}", mode.as_str())],
            (mode, _) => vec![format!("ssl_mode={}", mode.as_str())],
        };
        for (key, path) in [("ssl_ca", &self.ssl_ca), ("ssl_cert", &self.ssl_cert), ("ssl_key", &self.ssl_key)] {
            if let Some(path) = path {
                params.push(format!("{key}={}", percent_encode(&path.to_string_lossy())));
            }
        }
        if let Some(ssh) = &self.ssh_host {
            params.push(format!("ssh_host={}", percent_encode(ssh)));
        }
        if self.allow_public_key_retrieval {
            params.push("allow_public_key_retrieval=true".into());
        }
        if let Some(path) = &self.server_key_path {
            params.push(format!("server_key_path={}", percent_encode(&path.to_string_lossy())));
        }
        url.push('?');
        url.push_str(&params.join("&"));
        url
    }

    /// `true` quando TLS está habilitado (qualquer modo diferente de `Disabled`).
    pub fn ssl(&self) -> bool {
        self.ssl_mode != SslMode::Disabled
    }

    /// `usuário@host:porta/banco`, sem a senha, para o cabeçalho da janela; com túnel SSH,
    /// termina em ` via bastion` (#29).
    pub fn label(&self) -> String {
        format!(
            "{}@{}:{}{}{}",
            self.user,
            self.host,
            self.port,
            self.db.as_deref().map(|d| format!("/{d}")).unwrap_or_default(),
            self.ssh_host.as_deref().map(|s| format!(" via {s}")).unwrap_or_default()
        )
    }

    /// Onde o socket TCP conecta: o próprio servidor ou, com `ssh_host`, a ponta local do túnel
    /// (que é aberto aqui, se preciso).
    fn tcp_target(&self) -> DbResult<(String, u16)> {
        match &self.ssh_host {
            None => Ok((self.host.clone(), self.port)),
            Some(dest) => Ok(("127.0.0.1".into(), crate::tunnel::local_port(dest, &self.host, self.port)?)),
        }
    }

    pub(crate) fn ssl_opts(&self) -> Option<SslOpts> {
        let mut opts = match self.ssl_mode {
            SslMode::Disabled => return None,
            SslMode::Preferred | SslMode::Required => {
                SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true)
            }
            SslMode::VerifyCa => SslOpts::default()
                .with_danger_skip_domain_validation(true)
                .with_root_cert_path(self.effective_root_cert_path()),
            SslMode::VerifyIdentity => SslOpts::default().with_root_cert_path(self.effective_root_cert_path()),
        };
        if let (Some(cert), Some(key)) = (&self.ssl_cert, &self.ssl_key) {
            opts = opts.with_client_identity(Some(ClientIdentity::new(cert.clone(), key.clone())));
        }
        Some(opts)
    }

    fn effective_root_cert_path(&self) -> Option<PathBuf> {
        if let Some(ca) = &self.ssl_ca {
            return Some(ca.clone());
        }
        system_ca_bundle()
    }

    fn base_opts(
        &self,
        (host, port): (String, u16),
        ssl_opts: Option<SslOpts>,
        db: Option<String>,
        connect_timeout: Duration,
        read_timeout: Duration,
        write_timeout: Duration,
    ) -> OptsBuilder {
        // pelo túnel o 127.0.0.1 é a ponta do `ssh`: o socket Unix local seria outro servidor
        let prefer_socket = ssl_opts.is_none() && self.ssh_host.is_none();
        let opts = OptsBuilder::new()
            .ip_or_hostname(Some(host))
            .tcp_port(port)
            .user(Some(self.user.clone()))
            .pass(self.password.clone())
            .db_name(db)
            .tcp_connect_timeout(Some(connect_timeout))
            .read_timeout(Some(read_timeout))
            .write_timeout(Some(write_timeout))
            .tcp_keepalive_time_ms(Some(TCP_KEEPALIVE_TIME_MS))
            .prefer_socket(prefer_socket)
            .ssl_opts(ssl_opts)
            .allow_public_key_retrieval(self.allow_public_key_retrieval)
            .server_key_path(self.server_key_path.clone());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let opts = opts
            .tcp_keepalive_probe_interval_secs(Some(TCP_KEEPALIVE_PROBE_INTERVAL_SECS))
            .tcp_keepalive_probe_count(Some(TCP_KEEPALIVE_PROBE_COUNT));
        #[cfg(target_os = "linux")]
        let opts = opts.tcp_user_timeout_ms(Some(TCP_USER_TIMEOUT_MS));
        opts
    }

    fn opts_with_ssl(&self, target: (String, u16), ssl_opts: Option<SslOpts>) -> OptsBuilder {
        self.base_opts(target, ssl_opts, self.db.clone(), CONNECT_TIMEOUT, READ_TIMEOUT, WRITE_TIMEOUT)
    }

    fn kill_opts_with_ssl(&self, target: (String, u16), ssl_opts: Option<SslOpts>) -> OptsBuilder {
        self.base_opts(target, ssl_opts, None, KILL_CONNECT_TIMEOUT, KILL_IO_TIMEOUT, KILL_IO_TIMEOUT)
    }

    #[cfg(test)]
    pub(crate) fn opts(&self) -> OptsBuilder {
        self.opts_with_ssl((self.host.clone(), self.port), self.ssl_opts())
    }

    /// Opções para `KILL QUERY`: sem `db_name` (funciona mesmo se o banco foi removido) e timeouts curtos.
    #[cfg(test)]
    pub(crate) fn kill_opts(&self) -> OptsBuilder {
        self.kill_opts_with_ssl((self.host.clone(), self.port), self.ssl_opts())
    }

    /// Abre a conexão respeitando `ssl_mode` (incluindo fallback sem TLS em `Preferred`) e o
    /// túnel SSH, se houver.
    pub(crate) fn connect(&self) -> DbResult<Conn> {
        let target = self.tcp_target()?;
        match Conn::new(self.opts_with_ssl(target.clone(), self.ssl_opts())) {
            Ok(conn) => Ok(conn),
            Err(mysql::Error::DriverError(mysql::DriverError::TlsNotSupported))
                if self.ssl_mode == SslMode::Preferred =>
            {
                Ok(Conn::new(self.opts_with_ssl(target, None))?)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Abre conexão para `KILL QUERY` sem `db_name`, com timeouts curtos e respeitando `ssl_mode`.
    pub(crate) fn connect_kill(&self) -> DbResult<Conn> {
        let target = self.tcp_target()?;
        match Conn::new(self.kill_opts_with_ssl(target.clone(), self.ssl_opts())) {
            Ok(conn) => Ok(conn),
            Err(mysql::Error::DriverError(mysql::DriverError::TlsNotSupported))
                if self.ssl_mode == SslMode::Preferred =>
            {
                Ok(Conn::new(self.kill_opts_with_ssl(target, None))?)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Conexão da troca de senha expirada (#288). Anuncia `CLIENT_CAN_HANDLE_EXPIRED_PASSWORDS`, que
    /// só esta conexão anuncia, e não faz as consultas de preparo do driver (`max_allowed_packet` e
    /// `@@socket`): numa sessão restrita o servidor recusa qualquer consulta que não seja a troca.
    /// Mesmos TLS, túnel e timeouts da conexão normal, sem banco.
    pub(crate) fn connect_troca(&self) -> DbResult<Conn> {
        let target = self.tcp_target()?;
        let opts = |ssl_opts: Option<SslOpts>| {
            self.base_opts(target.clone(), ssl_opts, None, CONNECT_TIMEOUT, READ_TIMEOUT, WRITE_TIMEOUT)
                .prefer_socket(false)
                .max_allowed_packet(Some(TROCA_MAX_ALLOWED_PACKET))
                .additional_capabilities(CapabilityFlags::CLIENT_CAN_HANDLE_EXPIRED_PASSWORDS)
        };
        match Conn::new(opts(self.ssl_opts())) {
            Ok(conn) => Ok(conn),
            Err(mysql::Error::DriverError(mysql::DriverError::TlsNotSupported))
                if self.ssl_mode == SslMode::Preferred =>
            {
                Ok(Conn::new(opts(None))?)
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// Tamanho que o driver assume sem consultar `@@max_allowed_packet`: a troca manda uma instrução pequena.
const TROCA_MAX_ALLOWED_PACKET: usize = 16 * 1024 * 1024;

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" | "" => Some(false),
        _ => None,
    }
}

fn system_ca_bundle() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("SSL_CERT_FILE").filter(|v| !v.is_empty()).map(PathBuf::from)
        && p.is_file()
    {
        return Some(p);
    }
    const CANDIDATES: &[&str] = &[
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
        "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
        "/etc/ssl/cert.pem",
    ];
    CANDIDATES.iter().map(PathBuf::from).find(|p| p.is_file())
}

/// `mysql://` ou `mariadb://`, sem diferenciar maiúsculas (o `MYSQL://` do usuário também vale).
fn strip_scheme(url: &str) -> Option<&str> {
    ["mysql://", "mariadb://"].into_iter().find_map(|scheme| {
        let head = url.get(..scheme.len())?;
        head.eq_ignore_ascii_case(scheme).then(|| &url[scheme.len()..])
    })
}

/// `host`, `host:porta`, `[ipv6]` ou `[ipv6]:porta`. `None` quando a sintaxe não fecha
/// (colchete sem par, texto depois do `]` que não é `:porta`).
pub(crate) fn split_host_port(hostport: &str) -> Option<(&str, Option<&str>)> {
    if let Some(inner) = hostport.strip_prefix('[') {
        let (host, after) = inner.split_once(']')?;
        return match after {
            "" => Some((host, None)),
            _ => Some((host, Some(after.strip_prefix(':')?))),
        };
    }
    // mais de um `:` sem colchetes é um IPv6 cru (`fe80::1`): não há porta para separar
    if hostport.matches(':').count() > 1 {
        return Some((hostport, None));
    }
    match hostport.split_once(':') {
        Some((h, p)) => Some((h, Some(p))),
        None => Some((hostport, None)),
    }
}

/// `%`-escape de tudo que não é letra, dígito ou `_.-~` (o `quote(s, safe='')` da v1).
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn percent_decode(s: &str) -> String {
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
            (c.host.as_str(), c.port, c.user.as_str(), c.password.as_deref()),
            ("127.0.0.1", 3398, "root", Some("s@nha"))
        );
        assert_eq!(c.db.as_deref(), Some("demo"));
        assert!(!c.ssl());
        assert_eq!(c.ssl_mode, SslMode::Disabled);
        let ssl_on = ConnInfo::from_url("mysql://u@h/?ssl=true").unwrap();
        assert!(ssl_on.ssl());
        assert_eq!(ssl_on.ssl_mode, SslMode::Required);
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

    #[test]
    fn ssl_modes_and_paths_from_url() {
        let cases = [
            ("mysql://u@h/", SslMode::Disabled),
            ("mysql://u@h/?ssl=false", SslMode::Disabled),
            ("mysql://u@h/?ssl=true", SslMode::Required),
            ("mysql://u@h/?ssl_mode=disabled", SslMode::Disabled),
            ("mysql://u@h/?ssl_mode=preferred", SslMode::Preferred),
            ("mysql://u@h/?ssl_mode=auto", SslMode::Preferred),
            ("mysql://u@h/?ssl_mode=required", SslMode::Required),
            ("mysql://u@h/?ssl_mode=verify-ca", SslMode::VerifyCa),
            ("mysql://u@h/?ssl-mode=VERIFY_CA", SslMode::VerifyCa),
            ("mysql://u@h/?ssl_mode=verify-identity", SslMode::VerifyIdentity),
            ("mysql://u@h/?ssl_mode=VERIFY_IDENTITY", SslMode::VerifyIdentity),
            ("mysql://u@h/?ssl=true&ssl_mode=disabled", SslMode::Disabled),
            ("mysql://u@h/?ssl=true&ssl_ca=/etc/ca.pem", SslMode::VerifyCa),
            ("mysql://u@h/?ssl_ca=/etc/ca.pem", SslMode::VerifyCa),
        ];
        for (url, expected) in cases {
            let info = ConnInfo::from_url(url).unwrap();
            assert_eq!(info.ssl_mode, expected, "url: {url}");
        }

        let mtls = ConnInfo::from_url(
            "mysql://u@h/db?ssl_mode=verify-identity&ssl_ca=%2Ftmp%2Fca.pem&ssl_cert=/tmp/c.pem&ssl_key=/tmp/k.pem",
        )
        .unwrap();
        assert_eq!(mtls.ssl_ca, Some(PathBuf::from("/tmp/ca.pem")));
        assert_eq!(mtls.ssl_cert, Some(PathBuf::from("/tmp/c.pem")));
        assert_eq!(mtls.ssl_key, Some(PathBuf::from("/tmp/k.pem")));

        let err = ConnInfo::from_url("mysql://u@h/?ssl_cert=/tmp/c.pem").unwrap_err();
        assert!(err.to_string().contains("ssl_cert e ssl_key"));
    }

    #[test]
    fn ssl_opts_match_mode_policy() {
        let disabled = ConnInfo::from_url("mysql://u@h/").unwrap();
        assert!(disabled.ssl_opts().is_none());

        let required = ConnInfo::from_url("mysql://u@h/?ssl=true").unwrap();
        let req_opts = required.ssl_opts().unwrap();
        assert!(req_opts.accept_invalid_certs());
        assert!(req_opts.skip_domain_validation());

        let verify_ca = ConnInfo::from_url("mysql://u@h/?ssl_mode=verify-ca&ssl_ca=/tmp/ca.pem").unwrap();
        let ca_opts = verify_ca.ssl_opts().unwrap();
        assert!(!ca_opts.accept_invalid_certs());
        assert!(ca_opts.skip_domain_validation());
        assert_eq!(ca_opts.root_cert_path(), Some(std::path::Path::new("/tmp/ca.pem")));

        let verify_id = ConnInfo::from_url("mysql://u@h/?ssl_mode=verify-identity&ssl_ca=/tmp/ca.pem").unwrap();
        let id_opts = verify_id.ssl_opts().unwrap();
        assert!(!id_opts.accept_invalid_certs());
        assert!(!id_opts.skip_domain_validation());
        assert_eq!(id_opts.root_cert_path(), Some(std::path::Path::new("/tmp/ca.pem")));
    }

    #[test]
    fn debug_redacts_password() {
        let secret = "s3nha_super_secreta_64";
        let info = ConnInfo::from_url(&format!("mysql://root:{secret}@127.0.0.1:3306/demo")).unwrap();
        let dbg_info = format!("{info:?}");
        assert!(!dbg_info.contains(secret), "ConnInfo Debug vazou a senha: {dbg_info}");
        assert!(dbg_info.contains("***"), "ConnInfo Debug deveria redigir a senha com ***: {dbg_info}");

        let saved = crate::SavedConnection { alias: "prod".into(), info };
        let dbg_saved = format!("{saved:?}");
        assert!(!dbg_saved.contains(secret), "SavedConnection Debug vazou a senha: {dbg_saved}");
        assert!(dbg_saved.contains("***"), "SavedConnection Debug deveria redigir a senha com ***: {dbg_saved}");
    }

    #[test]
    fn aceita_mariadb_e_esquema_em_maiusculas() {
        let c = ConnInfo::from_url("MARIADB://u:p@h:3307/db").unwrap();
        assert_eq!((c.host.as_str(), c.port, c.db.as_deref()), ("h", 3307, Some("db")));
        let c = ConnInfo::from_url("MySQL://u@h/").unwrap();
        assert_eq!((c.host.as_str(), c.port), ("h", 3306));
        assert!(ConnInfo::from_url("postgres://u@h/").is_err());
    }

    #[test]
    fn fragmento_e_barra_final_nao_entram_no_banco() {
        let c = ConnInfo::from_url("mysql://u:p@h/db#comentario").unwrap();
        assert_eq!(c.db.as_deref(), Some("db"));
        let c = ConnInfo::from_url("mysql://u:p@h/db/").unwrap();
        assert_eq!(c.db.as_deref(), Some("db"));
        let c = ConnInfo::from_url("mysql://u@h/?ssl=true#x").unwrap();
        assert!(c.ssl());
    }

    #[test]
    fn sem_arroba_nao_ha_usuario() {
        let c = ConnInfo::from_url("mysql://servidor:3307/db").unwrap();
        assert_eq!((c.user.as_str(), c.host.as_str(), c.port), ("", "servidor", 3307));
    }

    #[test]
    fn ipv6_com_e_sem_colchetes() {
        let c = ConnInfo::from_url("mysql://u@[::1]:3307/db").unwrap();
        assert_eq!((c.host.as_str(), c.port), ("::1", 3307));
        let c = ConnInfo::from_url("mysql://u@[::1]/").unwrap();
        assert_eq!((c.host.as_str(), c.port), ("::1", 3306));
        let c = ConnInfo::from_url("mysql://u@fe80::1/db").unwrap();
        assert_eq!((c.host.as_str(), c.port), ("fe80::1", 3306));
        assert!(ConnInfo::from_url("mysql://u@[::1/db").is_err());
        assert!(ConnInfo::from_url("mysql://u@[::1]x/db").is_err());
    }

    #[test]
    fn rejeita_host_vazio_e_porta_invalida() {
        for url in [
            "mysql://u@:3306/db",
            "mysql:///db",
            "mysql://u@h:0/db",
            "mysql://u@h:70000/db",
            "mysql://u@h:/db",
            "mysql://u@h:abc/db",
        ] {
            assert!(ConnInfo::from_url(url).is_err(), "deveria rejeitar: {url}");
        }
    }

    #[test]
    fn invalid_url_does_not_leak_password_fragment() {
        for url in [
            "mysql://user:p@ss:segredo_nao_vazar",
            "mysql://user:p@ss:segredo_nao_vazar/db",
            "mysql://user:pass@host/db?ssl_mode=segredo_nao_vazar",
            "mysql://user:pass@host/db?ssl=segredo_nao_vazar",
        ] {
            let err = ConnInfo::from_url(url).unwrap_err();
            let msg = err.to_string();
            assert!(!msg.contains("segredo_nao_vazar"), "erro de URL vazou trecho da senha ({url}): {msg}");
            assert!(!msg.contains("p@ss"), "erro de URL vazou trecho da senha ({url}): {msg}");
            let dbg = format!("{err:?}");
            assert!(!dbg.contains("segredo_nao_vazar"), "Debug do erro vazou trecho da senha ({url}): {dbg}");
        }
    }

    #[test]
    fn to_url_volta_igual() {
        let urls = [
            "mysql://root:demo@127.0.0.1:3398/demo?ssl=false",
            "mysql://app:s%40nh%3Aa%2F%23%25@db.exemplo:3306/vendas?ssl=true",
            "mysql://u@[::1]:3307/?ssl=false",
            "mysql://u:p@h:3306/?ssl_mode=preferred",
            "mysql://u:p@h:3306/db?ssl=true&ssl_mode=verify-identity&ssl_ca=%2Fetc%2Fssl%2Fca%20x.pem&ssl_cert=%2Ft%2Fc.pem&ssl_key=%2Ft%2Fk.pem",
            "mysql://u:p@h:3306/?ssl_mode=required&ssl_ca=%2Fca.pem",
            "mysql://u:p@db.interno:3306/app?ssl=false&ssh_host=joao%40bastion",
            "mysql://u:p@h:3306/db?ssl=false&allow_public_key_retrieval=true&server_key_path=%2Fetc%2Fmysql%2Fpub.pem",
        ];
        for url in urls {
            let info = ConnInfo::from_url(url).unwrap();
            let back = ConnInfo::from_url(&info.to_url()).unwrap();
            assert_eq!(back, info, "{url} -> {}", info.to_url());
        }
    }

    #[test]
    fn ssh_host_na_url() {
        let c = ConnInfo::from_url("mysql://u@db.interno/app?ssh_host=bastion-prod").unwrap();
        assert_eq!(c.ssh_host.as_deref(), Some("bastion-prod"));
        assert_eq!(c.label(), "u@db.interno:3306/app via bastion-prod");
        assert_eq!(ConnInfo::from_url("mysql://u@h/?ssh_host=").unwrap().ssh_host, None);
        assert!(ConnInfo::from_url("mysql://u@h/?ssh_host=-oProxyCommand%3Dx").is_err());
        // sem túnel, nada muda no rótulo nem na URL
        assert_eq!(ConnInfo::from_url("mysql://u@h/").unwrap().to_url(), "mysql://u@h:3306/?ssl=false");
    }

    #[test]
    fn senha_omitida_difere_de_senha_vazia() {
        assert_eq!(ConnInfo::from_url("mysql://root@h/").unwrap().password, None);
        assert_eq!(ConnInfo::from_url("mysql://root:@h/").unwrap().password.as_deref(), Some(""));
        assert_eq!(ConnInfo::from_url("mysql://root:x@h/").unwrap().password.as_deref(), Some("x"));
        assert_eq!(ConnInfo::from_url("mysql://h/").unwrap().password, None);
        for url in ["mysql://root@h:3306/?ssl=false", "mysql://root:@h:3306/?ssl=false"] {
            assert_eq!(ConnInfo::from_url(url).unwrap().to_url(), url);
        }
    }

    #[test]
    fn to_url_formato_da_v1() {
        let info = ConnInfo::from_url("mysql://joao:s%40nha@127.0.0.1:3306/?ssl=true").unwrap();
        assert_eq!(info.to_url(), "mysql://joao:s%40nha@127.0.0.1:3306/?ssl=true");
        let sem_senha = ConnInfo::from_url("mysql://joao@h:3306/?ssl=false").unwrap();
        assert_eq!(sem_senha.to_url(), "mysql://joao@h:3306/?ssl=false");
        let sem_nada = ConnInfo::from_url("mysql://h/").unwrap();
        assert_eq!(sem_nada.to_url(), "mysql://h:3306/?ssl=false");
    }

    #[test]
    fn url_dos_modos_que_exigem_tls_tambem_liga_o_ssl_do_mycli() {
        // o mycli ignora `ssl_mode` na URL: sem o `ssl=true`, VERIFY_IDENTITY sem CA abriria sem TLS nele
        let url = ConnInfo::from_url("mysql://u@h/?ssl_mode=verify-identity").unwrap().to_url();
        assert_eq!(url, "mysql://u@h:3306/?ssl=true&ssl_mode=verify-identity");
        // `ssl_mode` vence o `ssl` ao ler de volta, em qualquer ordem
        let info = ConnInfo::from_url("mysql://u@h/?ssl_mode=verify-ca&ssl=false").unwrap();
        assert_eq!(info.ssl_mode, SslMode::VerifyCa);
        // PREFERRED não tem equivalente na URL do mycli (lá vira sem TLS): fica só o `ssl_mode`
        let url = ConnInfo::from_url("mysql://u@h/?ssl_mode=auto").unwrap().to_url();
        assert_eq!(url, "mysql://u@h:3306/?ssl_mode=preferred");
    }

    #[test]
    fn modos_que_validam_e_que_exigem_tls() {
        use SslMode::*;
        let verifies: Vec<_> = SslMode::ALL.into_iter().filter(|m| m.verifies_cert()).collect();
        assert_eq!(verifies, [VerifyCa, VerifyIdentity]);
        let requires: Vec<_> = SslMode::ALL.into_iter().filter(|m| m.requires_tls()).collect();
        assert_eq!(requires, [Required, VerifyCa, VerifyIdentity]);
        // só o modo que valida cadeia e host fica sem aviso
        let quiet: Vec<_> = SslMode::ALL.into_iter().filter(|m| m.risk().is_none()).collect();
        assert_eq!(quiet, [VerifyIdentity]);
        assert!(Required.risk().unwrap().contains("MITM"));
    }

    #[test]
    fn falha_ao_ler_a_cifra_nao_vira_sem_tls() {
        let unknown = TlsState::from_query(Err(DbError::InvalidUrl("x".into())));
        assert_eq!(unknown, TlsState::Unknown);
        assert_eq!(TlsState::from_query(Ok(None)), TlsState::Plain);
        let aes = TlsState::from_query(Ok(Some("TLS_AES_256_GCM_SHA384".into())));
        // REQUIRED e VERIFY_*: sem TLS a conexão nem abriria, então o cadeado aparece
        assert_eq!(unknown.badge(SslMode::Required).as_deref(), Some("🔒 TLS · ⚠ certificado não validado"));
        assert_eq!(unknown.badge(SslMode::VerifyIdentity).as_deref(), Some("🔒 TLS"));
        // PREFERRED pode ter caído para sem TLS: não afirma nada
        assert_eq!(unknown.badge(SslMode::Preferred).as_deref(), Some("❔ TLS não confirmado"));
        assert_eq!(TlsState::Plain.badge(SslMode::Preferred).as_deref(), Some("🔓 sem TLS"));
        assert_eq!(aes.badge(SslMode::VerifyCa).as_deref(), Some("🔒 TLS_AES_256_GCM_SHA384"));
        assert_eq!(
            aes.badge(SslMode::Preferred).as_deref(),
            Some("🔒 TLS_AES_256_GCM_SHA384 · ⚠ certificado não validado")
        );
        // DISABLED: TLS nem foi pedido, não há cadeado
        for state in [unknown, TlsState::Plain, aes] {
            assert_eq!(state.badge(SslMode::Disabled), None);
        }
    }

    #[test]
    fn public_key_retrieval_e_server_key_path_na_url() {
        let def = ConnInfo::from_url("mysql://u:p@h/").unwrap();
        assert!(!def.allow_public_key_retrieval);
        assert_eq!(def.server_key_path, None);
        assert_eq!(def.to_url(), "mysql://u:p@h:3306/?ssl=false");

        let c =
            ConnInfo::from_url("mysql://u:p@h/?allowPublicKeyRetrieval=true&serverRSAPublicKeyFile=%2Ftmp%2Fpub.pem")
                .unwrap();
        assert!(c.allow_public_key_retrieval);
        assert_eq!(c.server_key_path, Some(PathBuf::from("/tmp/pub.pem")));
        assert_eq!(
            c.to_url(),
            "mysql://u:p@h:3306/?ssl=false&allow_public_key_retrieval=true&server_key_path=%2Ftmp%2Fpub.pem"
        );
        assert!(ConnInfo::from_url("mysql://u:p@h/?allow_public_key_retrieval=talvez").is_err());
    }
}
