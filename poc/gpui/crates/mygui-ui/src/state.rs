//! O estado da janela em `~/.config/my-gui/state.json`, no mesmo formato da v1 (bloco `ui`): as
//! abas com o SQL, a conexão e o banco de cada uma, o último banco de cada conexão e a lateral.
//! A gravação é atômica (temporário 0600 + fsync + `.bak` + rename) e a leitura cai no `.bak` se
//! o arquivo principal estiver ilegível. Tudo que está fora de `ui` (ex.: `hist`) é preservado.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};

/// Uma aba salva: o SQL e a conexão e o banco em que estava. `alias` e `db` vazios = sem nome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabState {
    pub title: String,
    pub sql: String,
    pub alias: String,
    pub db: String,
    pub limit: usize,
}

/// O que a janela reabre com: as abas, a ativa, a lateral e o último banco de cada conexão.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Conexão da aba ativa (a v1 usa para abas sem conexão própria).
    pub alias: String,
    pub dbs: BTreeMap<String, String>,
    pub act: usize,
    pub sidebar: bool,
    pub tabs: Vec<TabState>,
}

impl Default for Session {
    fn default() -> Self {
        Session { alias: String::new(), dbs: BTreeMap::new(), act: 0, sidebar: true, tabs: Vec::new() }
    }
}

impl TabState {
    /// Aba do estado da v1 ou da v2. Sem `sql` (texto) não é aba.
    fn from_value(v: &Value) -> Option<TabState> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let sql = v.get("sql")?.as_str()?.to_string();
        let limit = v.get("limit").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
        Some(TabState {
            title: text("title"),
            sql,
            alias: text("alias"),
            db: text("db"),
            limit: limit.unwrap_or(crate::connection::DEFAULT_LIMIT),
        })
    }

    fn to_value(&self) -> Value {
        json!({
            "title": self.title,
            "sql": self.sql,
            "pinned": false,
            "alias": self.alias,
            "db": self.db,
            "limit": self.limit,
        })
    }
}

impl Session {
    /// Lê o bloco `ui`. Campos ausentes ou de tipo errado ganham o padrão, como na v1.
    fn from_ui(ui: &Value) -> Session {
        let dbs = ui
            .get("dbs")
            .and_then(Value::as_object)
            .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        let tabs =
            ui.get("tabs").and_then(Value::as_array).map(|a| a.iter().filter_map(TabState::from_value).collect());
        Session {
            alias: ui.get("alias").and_then(Value::as_str).unwrap_or_default().to_string(),
            dbs,
            act: ui.get("act").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or(0),
            sidebar: ui.get("sidebar").and_then(Value::as_bool).unwrap_or(true),
            tabs: tabs.unwrap_or_default(),
        }
    }

    fn to_ui(&self) -> Value {
        json!({
            "alias": self.alias,
            "dbs": self.dbs,
            "act": self.act,
            "sidebar": self.sidebar,
            "tabs": self.tabs.iter().map(TabState::to_value).collect::<Vec<_>>(),
        })
    }
}

/// `~/.config/my-gui`, o mesmo lugar da v1. `None` sem `HOME`: nada é lido nem gravado.
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| Path::new(&h).join(".config").join("my-gui"))
}

/// Estado guardado; ausente ou ilegível dá o padrão (uma aba vazia).
pub fn load() -> Session {
    dir().map(|d| load_from(&d)).unwrap_or_default()
}

fn load_from(dir: &Path) -> Session {
    let path = dir.join("state.json");
    match read_root(&path).or_else(|| read_root(&backup_of(&path))) {
        Some(root) => Session::from_ui(root.get("ui").unwrap_or(&Value::Null)),
        None => Session::default(),
    }
}

/// Serializa com a gravação de outra janela (ou de outra thread) em fila: o `.tmp` é único.
static WRITE: Mutex<()> = Mutex::new(());

/// Grava o estado em `~/.config/my-gui/state.json`.
pub fn save(session: &Session) -> io::Result<()> {
    match dir() {
        Some(d) => save_to(&d, session),
        None => Ok(()),
    }
}

fn save_to(dir: &Path, session: &Session) -> io::Result<()> {
    let _queue = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let path = dir.join("state.json");
    // o resto do arquivo (ex.: `hist` da v1) é mantido; só `ui` muda
    let mut root = read_root(&path).or_else(|| read_root(&backup_of(&path))).unwrap_or_else(|| json!({}));
    if !root.is_object() {
        root = json!({});
    }
    root["ui"] = session.to_ui();
    let raw = serde_json::to_string(&root).map_err(io::Error::other)?;

    create_dir(dir)?;
    let tmp = dir.join("state.json.tmp");
    {
        let mut file = create_private(&tmp)?;
        file.write_all(raw.as_bytes())?;
        file.sync_all()?;
    }
    if path.exists() {
        // a versão anterior vira o `.bak`: a leitura cai nele se o principal se perder
        let _ = fs::rename(&path, backup_of(&path));
    }
    fs::rename(&tmp, &path)?;
    sync_dir(dir);
    Ok(())
}

fn read_root(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&text).ok().filter(Value::is_object)
}

fn backup_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Diretório próprio de cada teste, apagado no fim.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let p = std::env::temp_dir().join(format!("mygui-state-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            Scratch(p)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample(sql: &str) -> Session {
        Session {
            alias: "prod".into(),
            dbs: BTreeMap::from([("prod".to_string(), "vendas".to_string())]),
            act: 1,
            sidebar: false,
            tabs: vec![
                TabState {
                    title: "select 1".into(),
                    sql: "select 1".into(),
                    alias: "prod".into(),
                    db: "vendas".into(),
                    limit: 5000,
                },
                TabState {
                    title: "consulta".into(),
                    sql: sql.into(),
                    alias: String::new(),
                    db: String::new(),
                    limit: 1000,
                },
            ],
        }
    }

    #[test]
    fn ida_e_volta_preserva_as_abas() {
        let s = Scratch::new("ida-volta");
        let session = sample("select * from clientes");
        save_to(&s.0, &session).unwrap();
        assert_eq!(load_from(&s.0), session);
    }

    #[test]
    fn sem_arquivo_abre_uma_aba_vazia() {
        let s = Scratch::new("vazio");
        assert_eq!(load_from(&s.0), Session::default());
    }

    #[test]
    fn le_o_estado_gravado_pela_v1() {
        let s = Scratch::new("v1");
        fs::create_dir_all(&s.0).unwrap();
        let v1 = r#"{"ui":{"alias":"local","dbs":{"local":"demo"},"act":0,
            "tabs":[{"title":"consulta","sql":"SELECT 1","pinned":true,"alias":"local","db":"demo","sid":""}]},
            "hist":[{"sql":"SELECT 1","alias":"local","db":"demo","t":1}]}"#;
        fs::write(s.0.join("state.json"), v1).unwrap();
        let loaded = load_from(&s.0);
        assert_eq!(loaded.alias, "local");
        assert_eq!(loaded.dbs.get("local").map(String::as_str), Some("demo"));
        assert_eq!(loaded.tabs.len(), 1);
        assert_eq!(loaded.tabs[0].sql, "SELECT 1");
        assert_eq!(loaded.tabs[0].limit, crate::connection::DEFAULT_LIMIT, "v1 não guarda o limite");
    }

    #[test]
    fn grava_sem_perder_o_historico_da_v1() {
        let s = Scratch::new("hist");
        fs::create_dir_all(&s.0).unwrap();
        fs::write(s.0.join("state.json"), r#"{"hist":[{"sql":"SELECT 2","t":2}],"ui":{}}"#).unwrap();
        save_to(&s.0, &sample("select 3")).unwrap();
        let root: Value = serde_json::from_str(&fs::read_to_string(s.0.join("state.json")).unwrap()).unwrap();
        assert_eq!(root["hist"][0]["sql"], "SELECT 2");
        assert_eq!(load_from(&s.0), sample("select 3"));
    }

    #[test]
    fn arquivo_corrompido_cai_no_bak() {
        let s = Scratch::new("bak");
        let antiga = sample("select antiga");
        save_to(&s.0, &antiga).unwrap();
        save_to(&s.0, &sample("select nova")).unwrap();
        fs::write(s.0.join("state.json"), "{ truncado").unwrap();
        assert_eq!(load_from(&s.0), antiga);
    }

    #[test]
    fn campos_de_tipo_errado_ganham_o_padrao() {
        let ui = json!({"act": "x", "sidebar": "sim", "dbs": [1, 2], "tabs": [{"sql": 7}, {"sql": "ok"}, "lixo"]});
        let s = Session::from_ui(&ui);
        assert_eq!(s.act, 0);
        assert!(s.sidebar);
        assert!(s.dbs.is_empty());
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.tabs[0].sql, "ok");
    }

    #[cfg(unix)]
    #[test]
    fn gravacao_e_privada() {
        use std::os::unix::fs::PermissionsExt as _;
        let s = Scratch::new("perm");
        save_to(&s.0, &sample("select 1")).unwrap();
        let mode = fs::metadata(s.0.join("state.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
