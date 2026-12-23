//! Importação das conexões MySQL/MariaDB do DataGrip (#237): lê `dataSources.xml` e, quando
//! existe, `dataSources.local.xml` da pasta `.idea` de cada projeto e devolve conexões prontas
//! para o `~/.myclirc`. Senha não está nesses arquivos (e a que apareça na URL é descartada): o
//! app pergunta ao conectar. Nada sai da máquina e nenhum segredo vai para log.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use roxmltree::{Document, Node};

use crate::conn_info::{percent_decode, split_host_port};
use crate::dbeaver::alias_of;
use crate::{ConnInfo, SavedConnection, SslMode};

/// Limite de leitura dos XMLs do DataGrip (arquivos reais ficam na casa dos KB).
const MAX_XML_BYTES: u64 = 4 * 1024 * 1024;

/// O que a leitura de uma pasta (ou de todas as pastas padrão) encontrou.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub connections: Vec<SavedConnection>,
    /// Nome exibido de cada conexão no DataGrip, na mesma ordem de `connections`.
    pub names: Vec<String>,
    /// Aliases das conexões que têm SSH ligado no DataGrip: vêm sem túnel (os arquivos não
    /// bastam para montar o túnel) e o resumo avisa quais foram.
    pub without_tunnel: Vec<String>,
    /// Avisos da leitura (pastas/arquivos ilegíveis e conexões ignoradas), sem segredos.
    pub warnings: Vec<String>,
}

#[derive(Debug, Default)]
struct LocalInfo {
    user: Option<String>,
    ssl_enabled: bool,
    ssl_mode: Option<String>,
    ssl_ca: Option<String>,
    ssl_cert: Option<String>,
    ssl_key: Option<String>,
    ssh_enabled: bool,
}

/// Pastas `.idea` de projetos do DataGrip que existem e têm `dataSources.xml`, sem repetir.
/// Inclui a configuração do Linux, macOS e Windows e a pasta `~/DataGripProjects`.
pub fn find_dirs(home: &Path) -> Vec<PathBuf> {
    let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(PathBuf::from);
    find_dirs_in(home, appdata.as_deref())
}

fn find_dirs_in(home: &Path, appdata: Option<&Path>) -> Vec<PathBuf> {
    let mut jetbrains = vec![
        home.join(".config/JetBrains"),
        home.join("Library/Application Support/JetBrains"),
        home.join("AppData/Roaming/JetBrains"),
    ];
    if let Some(appdata) = appdata {
        jetbrains.push(appdata.join("JetBrains"));
    }
    let mut candidates = Vec::new();
    for base in jetbrains {
        for datagrip in child_dirs(&base) {
            if !datagrip.file_name().is_some_and(|n| n.to_string_lossy().starts_with("DataGrip")) {
                continue;
            }
            for project in child_dirs(&datagrip.join("projects")) {
                candidates.push(project.join(".idea"));
            }
        }
    }
    for project in child_dirs(&home.join("DataGripProjects")) {
        candidates.push(project.join(".idea"));
    }
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for dir in candidates {
        if !dir.join("dataSources.xml").is_file() {
            continue;
        }
        // dois caminhos (atalho, link simbólico) para a mesma pasta contam uma vez
        let key = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if seen.insert(key) {
            dirs.push(dir);
        }
    }
    dirs.sort();
    dirs
}

fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

/// Lê as conexões MySQL/MariaDB de uma pasta `.idea`, resolvendo `$USER_HOME$` com `home`.
pub fn read_dir_in(dir: &Path, home: &Path) -> Result<Vec<SavedConnection>, String> {
    Ok(read_report_in(dir, home)?.connections)
}

/// Lê todas as pastas padrão do DataGrip, numa lista só (aliases repetidos ganham `_2`, `_3`…).
/// Pasta com arquivo ruim vira aviso e não interrompe as outras.
pub fn read_home(home: &Path) -> Result<Report, String> {
    let mut out = Report::default();
    for dir in find_dirs(home) {
        match read_report_in(&dir, home) {
            Ok(report) => merge_report(&mut out, report),
            Err(e) => {
                let prefix = dir.display().to_string();
                out.warnings.push(if e.starts_with(&prefix) { e } else { format!("{prefix}: {e}") });
            }
        }
    }
    Ok(out)
}

/// Lê as conexões e os avisos de SSH de uma pasta `.idea`, resolvendo `$USER_HOME$` com `home`.
/// Avisos de conexões ignoradas levam a pasta na frente.
pub fn read_report_in(dir: &Path, home: &Path) -> Result<Report, String> {
    let sources_path = dir.join("dataSources.xml");
    let sources =
        read_bounded(&sources_path)?.ok_or_else(|| format!("{}: arquivo não encontrado", sources_path.display()))?;
    let local_path = dir.join("dataSources.local.xml");
    let local = read_bounded(&local_path)?;
    let mut report = parse(&sources, local.as_deref(), home).map_err(|e| format!("{}: {e}", dir.display()))?;
    let prefix = dir.display().to_string();
    for warning in &mut report.warnings {
        *warning = format!("{prefix}: {warning}");
    }
    Ok(report)
}

/// Lê o arquivo inteiro até o limite; `Ok(None)` quando não existe (ausente não é erro).
fn read_bounded(path: &Path) -> Result<Option<String>, String> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let len = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
    if len > MAX_XML_BYTES {
        return Err(format!("{}: arquivo grande demais (limite de 4 MB)", path.display()));
    }
    let mut raw = Vec::with_capacity(len as usize);
    file.by_ref().take(MAX_XML_BYTES + 1).read_to_end(&mut raw).map_err(|e| format!("{}: {e}", path.display()))?;
    if raw.len() as u64 > MAX_XML_BYTES {
        return Err(format!("{}: arquivo grande demais (limite de 4 MB)", path.display()));
    }
    String::from_utf8(raw).map(Some).map_err(|_| format!("{}: conteúdo não está em UTF-8", path.display()))
}

/// Parte pura da importação: `dataSources.xml` + `dataSources.local.xml` (opcional) já lidos.
/// Só entram conexões MySQL/MariaDB com URL reconhecida; alias repetido vira `_2`, `_3`…
pub fn parse(sources: &str, local: Option<&str>, home: &Path) -> Result<Report, String> {
    let sources_doc = Document::parse(sources).map_err(|e| format!("dataSources.xml inválido: {e}"))?;
    let locals = parse_local(local)?;
    let mut taken = HashSet::new();
    let mut out = Vec::new();
    let mut without_tunnel = Vec::new();
    let mut warnings = Vec::new();
    for (index, ds) in sources_doc.descendants().filter(|n| n.has_tag_name("data-source")).enumerate() {
        let Some(url) = descendant_text(ds, "jdbc-url") else { continue };
        let uuid = ds.attribute("uuid").map(str::trim).unwrap_or("");
        let name = ds.attribute("name").map(str::trim).unwrap_or("");
        let id = if uuid.is_empty() { format!("datagrip_{}", index + 1) } else { uuid.to_string() };
        let display_name = if name.is_empty() { id.clone() } else { name.to_string() };
        let parsed = match parse_jdbc_url(url) {
            Ok(parsed) => parsed,
            Err(UrlError::OtherDriver) => continue,
            Err(UrlError::Invalid(reason)) => {
                warnings.push(format!("{display_name}: {reason}"));
                continue;
            }
        };
        let local = (!uuid.is_empty()).then(|| locals.get(uuid)).flatten();
        let user =
            local.and_then(|l| l.user.clone()).filter(|u| !u.trim().is_empty()).or(parsed.user).unwrap_or_default();
        let ssl_mode = local.map_or(SslMode::Disabled, ssl_mode_of);
        let (ssl_ca, ssl_cert, ssl_key) = if ssl_mode == SslMode::Disabled {
            (None, None, None)
        } else {
            let path = |raw: Option<&String>| raw.and_then(|p| resolve_path(p, home));
            let (cert, key) =
                match (path(local.and_then(|l| l.ssl_cert.as_ref())), path(local.and_then(|l| l.ssl_key.as_ref()))) {
                    (Some(cert), Some(key)) => (Some(cert), Some(key)),
                    // par incompleto não vira URL inválida no ~/.myclirc
                    _ => (None, None),
                };
            (path(local.and_then(|l| l.ssl_ca.as_ref())), cert, key)
        };
        let base = alias_of(name, &id);
        let mut alias = base.clone();
        let mut n = 2;
        while !taken.insert(alias.clone()) {
            alias = format!("{base}_{n}");
            n += 1;
        }
        if local.is_some_and(|l| l.ssh_enabled) {
            without_tunnel.push(alias.clone());
        }
        out.push((
            SavedConnection {
                alias,
                info: ConnInfo {
                    host: parsed.host,
                    port: parsed.port,
                    user,
                    password: None,
                    db: parsed.db,
                    ssl_mode,
                    ssl_ca,
                    ssl_cert,
                    ssl_key,
                    // os arquivos guardam só o id da configuração SSH, não o túnel pronto
                    ssh_host: None,
                    allow_public_key_retrieval: false,
                    server_key_path: None,
                },
            },
            display_name,
        ));
    }
    out.sort_by_key(|(s, _)| s.alias.to_lowercase());
    without_tunnel.sort();
    let (connections, names) = out.into_iter().unzip();
    Ok(Report { connections, names, without_tunnel, warnings })
}

fn merge_report(out: &mut Report, report: Report) {
    let Report { connections, names: report_names, without_tunnel, warnings } = report;
    out.warnings.extend(warnings);
    let ssh: HashSet<String> = without_tunnel.into_iter().collect();
    let mut taken: HashSet<String> = out.connections.iter().map(|s| s.alias.clone()).collect();
    let mut entries: Vec<(SavedConnection, String)> = out.connections.drain(..).zip(out.names.drain(..)).collect();
    let mut names = report_names.into_iter();
    for conn in connections {
        let name = names.next().unwrap_or_else(|| conn.alias.clone());
        let old = conn.alias;
        // a mesma conexão (nome e dados iguais) em outra pasta/versão do DataGrip entra uma vez só
        if let Some(existing_alias) = entries
            .iter()
            .find(|(s, n)| n.as_str() == name.as_str() && s.info == conn.info)
            .map(|(s, _)| s.alias.clone())
        {
            if ssh.contains(&old) && !out.without_tunnel.contains(&existing_alias) {
                out.without_tunnel.push(existing_alias);
            }
            continue;
        }
        let mut alias = old.clone();
        let mut n = 2;
        while !taken.insert(alias.clone()) {
            alias = format!("{old}_{n}");
            n += 1;
        }
        if ssh.contains(&old) {
            out.without_tunnel.push(alias.clone());
        }
        entries.push((SavedConnection { alias, info: conn.info }, name));
    }
    entries.sort_by_key(|(s, _)| s.alias.to_lowercase());
    let (connections, names) = entries.into_iter().unzip();
    out.connections = connections;
    out.names = names;
    out.without_tunnel.sort();
}

/// Só as conexões marcadas na lista (`true`), na ordem em que apareceram.
pub fn select(found: &[SavedConnection], chosen: &[bool]) -> Vec<SavedConnection> {
    found
        .iter()
        .enumerate()
        .filter(|(i, _)| chosen.get(*i).copied().unwrap_or(false))
        .map(|(_, conn)| conn.clone())
        .collect()
}

fn parse_local(local: Option<&str>) -> Result<HashMap<String, LocalInfo>, String> {
    let Some(text) = local else { return Ok(HashMap::new()) };
    let doc = Document::parse(text).map_err(|e| format!("dataSources.local.xml inválido: {e}"))?;
    let mut out = HashMap::new();
    for ds in doc.descendants().filter(|n| n.has_tag_name("data-source")) {
        let Some(uuid) = ds.attribute("uuid").map(str::trim).filter(|u| !u.is_empty()) else {
            continue;
        };
        let mut info = LocalInfo { user: descendant_text(ds, "user-name").map(str::to_string), ..LocalInfo::default() };
        if let Some(ssl) = ds.descendants().find(|n| n.has_tag_name("ssl-config")) {
            let mode = descendant_text(ssl, "mode");
            let enabled = descendant_text(ssl, "enabled")
                .map(parse_bool)
                .unwrap_or_else(|| mode.is_some_and(|m| !m.eq_ignore_ascii_case("DISABLE")));
            info.ssl_enabled = enabled;
            if enabled {
                info.ssl_mode = mode.map(str::to_string);
                info.ssl_ca = descendant_text(ssl, "ca-cert").map(str::to_string);
                info.ssl_cert = descendant_text(ssl, "client-cert").map(str::to_string);
                info.ssl_key = descendant_text(ssl, "client-key").map(str::to_string);
            }
        }
        if let Some(ssh) = ds.descendants().find(|n| n.has_tag_name("ssh-properties")) {
            info.ssh_enabled = descendant_text(ssh, "enabled").is_some_and(parse_bool);
        }
        out.insert(uuid.to_string(), info);
    }
    Ok(out)
}

fn ssl_mode_of(local: &LocalInfo) -> SslMode {
    if !local.ssl_enabled {
        return SslMode::Disabled;
    }
    match local.ssl_mode.as_deref().map(str::trim).map(str::to_ascii_uppercase).as_deref() {
        Some("DISABLE") | Some("DISABLED") | Some("OFF") => SslMode::Disabled,
        Some("VERIFY_CA") | Some("VERIFY-CA") => SslMode::VerifyCa,
        Some("VERIFY_FULL") | Some("VERIFY-IDENTITY") | Some("VERIFY_IDENTITY") => SslMode::VerifyIdentity,
        _ => SslMode::Required,
    }
}

fn parse_bool(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on")
}

fn descendant_text<'a, 'input>(node: Node<'a, 'input>, tag: &str) -> Option<&'a str> {
    node.descendants()
        .skip(1)
        .find(|c| c.is_element() && c.has_tag_name(tag))
        .and_then(|c| c.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

struct JdbcUrl {
    host: String,
    port: u16,
    db: Option<String>,
    user: Option<String>,
}

enum UrlError {
    OtherDriver,
    Invalid(&'static str),
}

/// `jdbc:mysql://...` ou `jdbc:mariadb://...`: host, porta, banco e usuário (da URL ou do
/// userinfo). Senha em userinfo ou em `?password=` é simplesmente ignorada, nunca guardada.
fn parse_jdbc_url(url: &str) -> Result<JdbcUrl, UrlError> {
    let trimmed = url.trim();
    let rest = strip_prefix_ci(trimmed, "jdbc:").ok_or(UrlError::OtherDriver)?;
    let rest = strip_prefix_ci(rest, "mysql://")
        .or_else(|| strip_prefix_ci(rest, "mariadb://"))
        .ok_or(UrlError::OtherDriver)?;
    // `@` depois de `?`/`#` viria de senha com esses caracteres (a URL fica ambígua)
    if let Some(delim) = rest.find(['?', '#'])
        && rest[delim + 1..].contains('@')
    {
        return Err(UrlError::Invalid("URL ambígua (possível senha com ? ou #)"));
    }
    let rest = rest.split_once('#').map_or(rest, |(u, _)| u);
    let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
    // separa o userinfo antes do banco, como `ConnInfo::from_url`
    let (userinfo, location) = match main.rsplit_once('@') {
        Some((userinfo, location)) => (Some(userinfo), location),
        None => (None, main),
    };
    let (hostport, db) = location.split_once('/').unwrap_or((location, ""));
    if hostport.contains(',') {
        return Err(UrlError::Invalid("vários hosts não são suportados"));
    }
    let bracketed = hostport.starts_with('[');
    let (host, port) = split_host_port(hostport).ok_or(UrlError::Invalid("endereço do servidor inválido"))?;
    if !valid_host(host, bracketed) {
        return Err(UrlError::Invalid("host inválido"));
    }
    let port = match port {
        None => 3306,
        Some(p) => p.parse::<u16>().ok().filter(|&p| p > 0).ok_or(UrlError::Invalid("porta inválida"))?,
    };
    let db = db.split('/').next().unwrap_or("");
    let db = {
        let db = db.trim();
        (!db.is_empty()).then(|| percent_decode(db)).filter(|s| !s.is_empty())
    };
    let query_user = query.split('&').filter(|kv| !kv.is_empty()).find_map(|kv| {
        let (key, value) = kv.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("user")
            .then(|| percent_decode(value))
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    });
    let url_user = userinfo
        .map(|u| u.split_once(':').map_or(u, |(name, _)| name))
        .map(percent_decode)
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());
    Ok(JdbcUrl { host: host.to_string(), port, db, user: query_user.or(url_user) })
}

/// Host aceito: nome/IPv4 com letras, números, `.`, `-` e `_`, ou IPv6 válido. Colchetes são
/// só o delimitador do IPv6; espaço, controle, vírgula (vários hosts) e outros símbolos não entram.
fn valid_host(host: &str, bracketed: bool) -> bool {
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ',' | '[' | ']')) {
        return false;
    }
    if host.contains(':') {
        host.parse::<std::net::Ipv6Addr>().is_ok()
    } else if bracketed {
        false
    } else {
        host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    }
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// Resolve `file://`, `file://localhost/...` e `$USER_HOME$` dos caminhos de certificado.
fn resolve_path(raw: &str, home: &Path) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let home = home.to_string_lossy();
    let expanded = raw.replace("$USER_HOME$", &home);
    let stripped = strip_prefix_ci(&expanded, "file://").unwrap_or(&expanded);
    let stripped = stripped.strip_prefix("localhost").filter(|p| p.starts_with('/')).unwrap_or(stripped);
    let decoded = percent_decode(stripped);
    let path = strip_windows_file_slash(decoded.trim());
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// `file:///C:/x.pem` vira `C:/x.pem` (o Windows não quer a barra inicial antes da letra do disco).
fn strip_windows_file_slash(path: &str) -> &str {
    let b = path.as_bytes();
    if b.len() >= 3
        && b[0] == b'/'
        && b[1].is_ascii_alphabetic()
        && b[2] == b':'
        && (b.len() == 3 || matches!(b[3], b'/' | b'\\'))
    {
        &path[1..]
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved;

    const HOME: &str = "/home/teste";

    fn sources(inner: &str) -> String {
        format!(r#"<component name="DataSourceManagerImpl" format="xml">{inner}</component>"#)
    }

    fn parse_report(sources_xml: &str, local: Option<&str>) -> Report {
        parse(sources_xml, local, Path::new(HOME)).unwrap()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mygui-datagrip-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn le_mysql_e_mariadb_e_ignora_outro_banco() {
        let xml = sources(
            r#"
            <data-source source="LOCAL" name="Produção MySQL" uuid="u1">
              <driver-ref>mysql.8</driver-ref>
              <jdbc-driver>com.mysql.cj.jdbc.Driver</jdbc-driver>
              <jdbc-url>jdbc:mysql://db.exemplo.com:3307/vendas?useSSL=false</jdbc-url>
            </data-source>
            <data-source source="LOCAL" name="Maria Local" uuid="u2">
              <driver-ref>mariadb</driver-ref>
              <jdbc-url>jdbc:mariadb://127.0.0.1:3306/loja</jdbc-url>
            </data-source>
            <data-source source="LOCAL" name="Postgres" uuid="u3">
              <driver-ref>postgresql</driver-ref>
              <jdbc-driver>org.postgresql.Driver</jdbc-driver>
              <jdbc-url>jdbc:postgresql://pg.exemplo:5432/outro</jdbc-url>
            </data-source>
            "#,
        );
        let local = r#"<component name="LocalDataSourceManagerImpl">
            <data-source uuid="u1"><database><user-name>app</user-name></database></data-source>
            <data-source uuid="u2"><database><user-name>root</user-name></database></data-source>
        </component>"#;
        let found = parse_report(&xml, Some(local));
        let aliases: Vec<&str> = found.connections.iter().map(|s| s.alias.as_str()).collect();
        assert_eq!(aliases, ["Maria_Local", "Produ__o_MySQL"]);
        let prod = found.connections.iter().find(|s| s.alias == "Produ__o_MySQL").unwrap();
        assert_eq!(
            (prod.info.host.as_str(), prod.info.port, prod.info.db.as_deref()),
            ("db.exemplo.com", 3307, Some("vendas"))
        );
        assert_eq!((prod.info.user.as_str(), prod.info.password.as_ref()), ("app", None));
        let maria = found.connections.iter().find(|s| s.alias == "Maria_Local").unwrap();
        assert_eq!((maria.info.host.as_str(), maria.info.port, maria.info.user.as_str()), ("127.0.0.1", 3306, "root"));
    }

    #[test]
    fn ssl_modes_e_caminhos_resolvidos() {
        let xml = sources(
            r#"
            <data-source name="req" uuid="u1"><jdbc-url>jdbc:mysql://h1/db</jdbc-url></data-source>
            <data-source name="ca" uuid="u2"><jdbc-url>jdbc:mysql://h2/db</jdbc-url></data-source>
            <data-source name="full" uuid="u3"><jdbc-url>jdbc:mysql://h3/db</jdbc-url></data-source>
            <data-source name="off" uuid="u4"><jdbc-url>jdbc:mysql://h4/db</jdbc-url></data-source>
            "#,
        );
        let local = r#"<component name="LocalDataSourceManagerImpl">
            <data-source uuid="u1">
              <ssl-config><enabled>true</enabled><mode>REQUIRE</mode></ssl-config>
            </data-source>
            <data-source uuid="u2">
              <ssl-config>
                <enabled>true</enabled><mode>VERIFY_CA</mode>
                <ca-cert>file://$USER_HOME$/certs/ca.pem</ca-cert>
                <client-cert>file:///etc/mysql/client.pem</client-cert>
                <client-key>$USER_HOME$/.ssh/client-key.pem</client-key>
              </ssl-config>
            </data-source>
            <data-source uuid="u3">
              <ssl-config><enabled>true</enabled><mode>VERIFY_FULL</mode></ssl-config>
            </data-source>
            <data-source uuid="u4">
              <ssl-config><enabled>false</enabled><mode>REQUIRE</mode><ca-cert>/ignorado.pem</ca-cert></ssl-config>
            </data-source>
        </component>"#;
        let found = parse_report(&xml, Some(local));
        let by = |alias: &str| found.connections.iter().find(|s| s.alias == alias).unwrap().info.clone();
        assert_eq!(by("req").ssl_mode, SslMode::Required);
        let ca = by("ca");
        assert_eq!(ca.ssl_mode, SslMode::VerifyCa);
        assert_eq!(ca.ssl_ca, Some(PathBuf::from("/home/teste/certs/ca.pem")));
        assert_eq!(ca.ssl_cert, Some(PathBuf::from("/etc/mysql/client.pem")));
        assert_eq!(ca.ssl_key, Some(PathBuf::from("/home/teste/.ssh/client-key.pem")));
        assert_eq!(by("full").ssl_mode, SslMode::VerifyIdentity);
        let off = by("off");
        assert_eq!((off.ssl_mode, off.ssl_ca), (SslMode::Disabled, None));
    }

    #[test]
    fn ssh_ligado_importa_sem_tunel_e_e_listado() {
        let xml = sources(
            r#"
            <data-source name="comssh" uuid="u1"><jdbc-url>jdbc:mysql://h1/db</jdbc-url></data-source>
            <data-source name="semssh" uuid="u2"><jdbc-url>jdbc:mysql://h2/db</jdbc-url></data-source>
            "#,
        );
        let local = r#"<component name="LocalDataSourceManagerImpl">
            <data-source uuid="u1">
              <ssh-properties><enabled>true</enabled><ssh-config-id>abc</ssh-config-id></ssh-properties>
            </data-source>
            <data-source uuid="u2">
              <ssh-properties><enabled>false</enabled></ssh-properties>
            </data-source>
        </component>"#;
        let found = parse_report(&xml, Some(local));
        for conn in &found.connections {
            assert_eq!(conn.info.ssh_host, None);
        }
        assert_eq!(found.without_tunnel, ["comssh"]);
    }

    #[test]
    fn sem_arquivo_local_e_url_sem_porta_ou_banco() {
        let dir = temp_dir("semlocal");
        fs::write(
            dir.join("dataSources.xml"),
            sources(r#"<data-source name="local" uuid="u1"><jdbc-url>jdbc:mysql://host</jdbc-url></data-source>"#),
        )
        .unwrap();
        let found = read_dir_in(&dir, Path::new(HOME)).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].info.host.as_str(), found[0].info.port, found[0].info.db.as_ref()), ("host", 3306, None));
        assert_eq!(found[0].info.ssl_mode, SslMode::Disabled);
        _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ipv6_com_e_sem_porta() {
        let xml = sources(
            r#"
            <data-source name="v6" uuid="u1"><jdbc-url>jdbc:mysql://[::1]:3307/banco</jdbc-url></data-source>
            <data-source name="v6s" uuid="u2"><jdbc-url>jdbc:mariadb://[2001:db8::1]</jdbc-url></data-source>
            "#,
        );
        let found = parse_report(&xml, None);
        let v6 = found.connections.iter().find(|s| s.alias == "v6").unwrap();
        assert_eq!((v6.info.host.as_str(), v6.info.port, v6.info.db.as_deref()), ("::1", 3307, Some("banco")));
        let v6s = found.connections.iter().find(|s| s.alias == "v6s").unwrap();
        assert_eq!((v6s.info.host.as_str(), v6s.info.port, v6s.info.db.as_ref()), ("2001:db8::1", 3306, None));
    }

    #[test]
    fn nome_repetido_ganha_sufixo() {
        let xml = sources(
            r#"
            <data-source name="Prod" uuid="u1"><jdbc-url>jdbc:mysql://h1/db</jdbc-url></data-source>
            <data-source name="Prod" uuid="u2"><jdbc-url>jdbc:mysql://h2/db</jdbc-url></data-source>
            <data-source name="Prod" uuid="u3"><jdbc-url>jdbc:mysql://h3/db</jdbc-url></data-source>
            "#,
        );
        let found = parse_report(&xml, None);
        let aliases: Vec<&str> = found.connections.iter().map(|s| s.alias.as_str()).collect();
        assert_eq!(aliases, ["Prod", "Prod_2", "Prod_3"]);
    }

    #[test]
    fn xml_malformado_e_arquivo_grande_viram_erro_claro() {
        let dir = temp_dir("malformado");
        fs::write(dir.join("dataSources.xml"), "<component><data-source").unwrap();
        let err = read_dir_in(&dir, Path::new(HOME)).unwrap_err();
        assert!(err.contains("dataSources.xml inválido"), "{err}");
        fs::write(
            dir.join("dataSources.xml"),
            sources(r#"<data-source name="a" uuid="u"><jdbc-url>jdbc:mysql://h/db</jdbc-url></data-source>"#),
        )
        .unwrap();
        fs::write(dir.join("dataSources.local.xml"), "<component><data-source").unwrap();
        let err = read_dir_in(&dir, Path::new(HOME)).unwrap_err();
        assert!(err.contains("dataSources.local.xml inválido"), "{err}");
        _ = fs::remove_dir_all(&dir);

        let dir = temp_dir("grande");
        let big = vec![b' '; MAX_XML_BYTES as usize + 1];
        fs::write(dir.join("dataSources.xml"), big).unwrap();
        let err = read_dir_in(&dir, Path::new(HOME)).unwrap_err();
        assert!(err.contains("grande demais"), "{err}");
        assert!(err.contains("dataSources.xml"), "{err}");
        _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn senha_na_url_e_descartada() {
        let xml = sources(
            r#"
            <data-source name="comsenha" uuid="u1">
              <jdbc-url>jdbc:mysql://usuario:segredo_super@db.exemplo:3306/vendas?user=da_url&amp;password=outra_senha</jdbc-url>
            </data-source>
            <data-source name="localvence" uuid="u2">
              <jdbc-url>jdbc:mariadb://root:terceira_senha@h2/db?user=ignorado&amp;password=quarta_senha</jdbc-url>
            </data-source>
            "#,
        );
        let local = r#"<component name="LocalDataSourceManagerImpl">
            <data-source uuid="u2"><database><user-name>dono</user-name></database></data-source>
        </component>"#;
        let found = parse_report(&xml, Some(local));
        let first = found.connections.iter().find(|s| s.alias == "comsenha").unwrap();
        assert_eq!((first.info.host.as_str(), first.info.user.as_str()), ("db.exemplo", "da_url"));
        assert_eq!(first.info.password, None);
        let second = found.connections.iter().find(|s| s.alias == "localvence").unwrap();
        assert_eq!(second.info.user, "dono");
        assert_eq!(second.info.password, None);
        let dump = format!("{found:?} {:?}", first.info.to_url());
        for secret in ["segredo_super", "outra_senha", "terceira_senha", "quarta_senha"] {
            assert!(!dump.contains(secret), "segredo vazou: {secret} / {dump}");
        }
    }

    #[test]
    fn selecao_grava_so_as_marcadas_e_nunca_sobrescreve() {
        let dir = temp_dir("selecao");
        let path = dir.join(".myclirc");
        fs::write(&path, "[alias_dsn]\nexistente = mysql://root:antiga@host_antigo:3306/\n").unwrap();
        let xml = sources(
            r#"
            <data-source name="existente" uuid="u1"><jdbc-url>jdbc:mysql://host_novo/db</jdbc-url></data-source>
            <data-source name="nova" uuid="u2"><jdbc-url>jdbc:mysql://host2/db</jdbc-url></data-source>
            <data-source name="outra" uuid="u3"><jdbc-url>jdbc:mysql://host3/db</jdbc-url></data-source>
            "#,
        );
        let found = parse_report(&xml, None).connections;
        let chosen: Vec<bool> = found.iter().map(|s| s.alias == "nova").collect();
        let selected = select(&found, &chosen);
        let merged = crate::dbeaver::import_into(&path, &selected).unwrap();
        assert_eq!(merged.added, ["nova"]);
        assert!(merged.kept.is_empty());
        let now = saved::load(&path);
        assert_eq!(now.iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["existente", "nova"]);

        // mesmo marcando o alias que já existe, a conexão salva continua a mesma
        let chosen: Vec<bool> = found.iter().map(|s| matches!(s.alias.as_str(), "existente" | "outra")).collect();
        let selected = select(&found, &chosen);
        assert_eq!(selected.iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["existente", "outra"]);
        let merged = crate::dbeaver::import_into(&path, &selected).unwrap();
        assert_eq!(merged.added, ["outra"]);
        assert_eq!(merged.kept, ["existente"]);
        let saved_now = saved::load(&path);
        let existing = saved_now.iter().find(|s| s.alias == "existente").unwrap();
        assert_eq!((existing.info.host.as_str(), existing.info.password.as_deref()), ("host_antigo", Some("antiga")));
        _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn acha_todas_as_pastas_existentes_sem_repetir() {
        let home = temp_dir("pastas");
        let make = |rel: &str| {
            let dir = home.join(rel);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("dataSources.xml"), "<component/>").unwrap();
            dir
        };
        let linux = make(".config/JetBrains/DataGrip2024.1/projects/p1/.idea");
        let linux2 = make(".config/JetBrains/DataGrip2025.1/projects/p2/.idea");
        let mac = make("Library/Application Support/JetBrains/DataGrip2024.2/projects/mac/.idea");
        let win = make("AppData/Roaming/JetBrains/DataGrip2024.3/projects/win/.idea");
        let solto = make("DataGripProjects/meu/.idea");
        // outro produto, projeto sem dataSources e pasta avulsa ficam de fora
        make(".config/JetBrains/IntelliJ2024.1/projects/x/.idea");
        fs::create_dir_all(home.join("DataGripProjects/semxml/.idea")).unwrap();
        fs::create_dir_all(home.join("OutraPasta/proj/.idea")).unwrap();

        let mut expected = vec![linux.clone(), linux2.clone(), mac.clone(), win.clone(), solto.clone()];
        expected.sort();
        assert_eq!(find_dirs_in(&home, None), expected);

        #[cfg(unix)]
        {
            // link simbólico para a mesma pasta não duplica
            fs::create_dir_all(home.join("DataGripProjects/link")).unwrap();
            std::os::unix::fs::symlink(&linux, home.join("DataGripProjects/link/.idea")).unwrap();
            assert_eq!(find_dirs_in(&home, None), expected);
        }
        _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn read_home_junta_pastas_e_renomeia_alias_repetido() {
        let home = temp_dir("readhome");
        let dir1 = home.join(".config/JetBrains/DataGrip2024.1/projects/a/.idea");
        let dir2 = home.join("DataGripProjects/b/.idea");
        fs::create_dir_all(&dir1).unwrap();
        fs::create_dir_all(&dir2).unwrap();
        let db = |host: &str| {
            sources(&format!(
                r#"<data-source name="Prod" uuid="u"><jdbc-url>jdbc:mysql://{host}/db</jdbc-url></data-source>"#
            ))
        };
        fs::write(dir1.join("dataSources.xml"), db("h1")).unwrap();
        fs::write(dir2.join("dataSources.xml"), db("h2")).unwrap();
        let found = read_home(&home).unwrap();
        let pairs: Vec<(&str, &str)> =
            found.connections.iter().map(|s| (s.alias.as_str(), s.info.host.as_str())).collect();
        assert_eq!(pairs, [("Prod", "h1"), ("Prod_2", "h2")]);
        _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn host_com_controle_espaco_virgula_ou_colchetes_e_ignorado() {
        let nl = "jdbc:mysql://host\n/db";
        let cr = "jdbc:mysql://host\r/db";
        let xml = sources(&format!(
            r#"
            <data-source name="nl" uuid="u1"><jdbc-url>{nl}</jdbc-url></data-source>
            <data-source name="cr" uuid="u2"><jdbc-url>{cr}</jdbc-url></data-source>
            <data-source name="ent" uuid="u3"><jdbc-url>jdbc:mysql://host&#10;/db</jdbc-url></data-source>
            <data-source name="entcr" uuid="u4"><jdbc-url>jdbc:mysql://host&#13;/db</jdbc-url></data-source>
            <data-source name="esp" uuid="u5"><jdbc-url>jdbc:mysql://ho st/db</jdbc-url></data-source>
            <data-source name="virg" uuid="u6"><jdbc-url>jdbc:mysql://h1:3306,h2:3306/db</jdbc-url></data-source>
            <data-source name="colh" uuid="u7"><jdbc-url>jdbc:mysql://h[1]/db</jdbc-url></data-source>
            <data-source name="bracket" uuid="u8"><jdbc-url>jdbc:mysql://[host]:3306/db</jdbc-url></data-source>
            <data-source name="igual" uuid="u9"><jdbc-url>jdbc:mysql://h=x/db</jdbc-url></data-source>
            <data-source name="ok" uuid="u10"><jdbc-url>jdbc:mysql://host/db</jdbc-url></data-source>
            "#
        ));
        let found = parse_report(&xml, None);
        let aliases: Vec<&str> = found.connections.iter().map(|s| s.alias.as_str()).collect();
        assert_eq!(aliases, ["ok"]);
        assert_eq!(found.warnings.len(), 9, "{:?}", found.warnings);
        assert!(found.warnings.iter().any(|w| w.contains("host") || w.contains("HOST")), "{:?}", found.warnings);
    }

    #[test]
    fn senha_com_barra_ou_arroba_nao_vira_host_banco_e_interrogacao_hash_ignora() {
        let xml = sources(
            r#"
            <data-source name="barra" uuid="u1"><jdbc-url>jdbc:mysql://usuario:pa/ss@db.exemplo:3306/vendas</jdbc-url></data-source>
            <data-source name="arroba" uuid="u2"><jdbc-url>jdbc:mysql://usuario:p@ss@db.exemplo:3307/loja</jdbc-url></data-source>
            <data-source name="interrogacao" uuid="u3"><jdbc-url>jdbc:mysql://usuario:p?ss@db.exemplo:3306/vendas</jdbc-url></data-source>
            <data-source name="hash" uuid="u4"><jdbc-url>jdbc:mysql://usuario:p#ss@db.exemplo:3306/vendas</jdbc-url></data-source>
            "#,
        );
        let found = parse_report(&xml, None);
        let pairs: Vec<_> = found
            .connections
            .iter()
            .map(|s| {
                (
                    s.alias.as_str(),
                    s.info.host.as_str(),
                    s.info.port,
                    s.info.db.as_deref(),
                    s.info.user.as_str(),
                    s.info.password.as_ref(),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            [
                ("arroba", "db.exemplo", 3307, Some("loja"), "usuario", None),
                ("barra", "db.exemplo", 3306, Some("vendas"), "usuario", None),
            ]
        );
        assert_eq!(found.warnings.len(), 2, "{:?}", found.warnings);
        let dump = format!("{found:?}");
        for secret in ["pa/ss", "p@ss", "p?ss", "p#ss"] {
            assert!(!dump.contains(secret), "trecho da senha vazou: {secret} / {dump}");
        }
    }

    #[test]
    fn read_home_segue_com_pasta_boa_e_avisa_a_ruim() {
        let home = temp_dir("readhome-ruim");
        let good = home.join(".config/JetBrains/DataGrip2025.1/projects/bom/.idea");
        let bad = home.join(".config/JetBrains/DataGrip2024.1/projects/ruim/.idea");
        fs::create_dir_all(&good).unwrap();
        fs::create_dir_all(&bad).unwrap();
        fs::write(
            good.join("dataSources.xml"),
            sources(r#"<data-source name="Prod" uuid="u1"><jdbc-url>jdbc:mysql://h1/db</jdbc-url></data-source>"#),
        )
        .unwrap();
        fs::write(bad.join("dataSources.xml"), "<component><data-source").unwrap();
        let found = read_home(&home).unwrap();
        assert_eq!(found.connections.len(), 1);
        assert_eq!(found.connections[0].info.host, "h1");
        let warnings = found.warnings.join("\n");
        assert!(warnings.contains(&bad.display().to_string()), "{warnings}");
        assert!(warnings.contains("inválido"), "{warnings}");
        _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn read_home_nao_duplica_conexao_igual_entre_pastas() {
        let home = temp_dir("readhome-dup");
        let make = |rel: &str, uuid: &str, host: &str| {
            let dir = home.join(rel);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("dataSources.xml"),
                sources(&format!(
                    r#"<data-source name="Prod" uuid="{uuid}"><jdbc-url>jdbc:mysql://{host}/db</jdbc-url></data-source>"#
                )),
            )
            .unwrap();
        };
        make(".config/JetBrains/DataGrip2024.1/projects/a/.idea", "u1", "h1");
        make(".config/JetBrains/DataGrip2025.1/projects/b/.idea", "u2", "h1");
        make("DataGripProjects/c/.idea", "u3", "h2");
        let found = read_home(&home).unwrap();
        let pairs: Vec<_> = found.connections.iter().map(|s| (s.alias.as_str(), s.info.host.as_str())).collect();
        assert_eq!(pairs, [("Prod", "h1"), ("Prod_2", "h2")]);
        _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn varios_hosts_e_porta_invalida_sao_ignorados_com_aviso() {
        let xml = sources(
            r#"
            <data-source name="varios" uuid="u1"><jdbc-url>jdbc:mysql://h1:3306,h2:3306/db</jdbc-url></data-source>
            <data-source name="letra" uuid="u2"><jdbc-url>jdbc:mysql://h:abc/db</jdbc-url></data-source>
            <data-source name="zero" uuid="u3"><jdbc-url>jdbc:mysql://h:0/db</jdbc-url></data-source>
            <data-source name="grande" uuid="u4"><jdbc-url>jdbc:mysql://h:70000/db</jdbc-url></data-source>
            <data-source name="vazia" uuid="u5"><jdbc-url>jdbc:mysql://h:/db</jdbc-url></data-source>
            <data-source name="padrao" uuid="u6"><jdbc-url>jdbc:mysql://h/db</jdbc-url></data-source>
            <data-source name="outra" uuid="u7"><jdbc-url>jdbc:mysql://h2:3307/db</jdbc-url></data-source>
            "#,
        );
        let found = parse_report(&xml, None);
        let ports: Vec<_> = found.connections.iter().map(|s| (s.alias.as_str(), s.info.port)).collect();
        assert_eq!(ports, [("outra", 3307), ("padrao", 3306)]);
        assert_eq!(found.warnings.len(), 5, "{:?}", found.warnings);
        assert!(found.warnings.iter().any(|w| w.contains("vários hosts")), "{:?}", found.warnings);
        assert_eq!(found.warnings.iter().filter(|w| w.contains("porta inválida")).count(), 4, "{:?}", found.warnings);
    }

    #[test]
    fn caminho_file_windows_vira_caminho_sem_barra_inicial() {
        let xml = sources(r#"<data-source name="win" uuid="u1"><jdbc-url>jdbc:mysql://h/db</jdbc-url></data-source>"#);
        let local = r#"<component name="LocalDataSourceManagerImpl">
            <data-source uuid="u1">
              <ssl-config>
                <enabled>true</enabled><mode>VERIFY_CA</mode>
                <ca-cert>file:///C:/x.pem</ca-cert>
                <client-cert>file://localhost/D:/c.pem</client-cert>
                <client-key>E:\k.pem</client-key>
              </ssl-config>
            </data-source>
        </component>"#;
        let found = parse_report(&xml, Some(local));
        let info = &found.connections[0].info;
        assert_eq!(info.ssl_ca, Some(PathBuf::from("C:/x.pem")));
        assert_eq!(info.ssl_cert, Some(PathBuf::from("D:/c.pem")));
        assert_eq!(info.ssl_key, Some(PathBuf::from(r"E:\k.pem")));
        assert_eq!(resolve_path("file:///etc/ca.pem", Path::new("")), Some(PathBuf::from("/etc/ca.pem")));
    }
}
