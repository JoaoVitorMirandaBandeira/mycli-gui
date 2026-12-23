//! `~/.config/my-gui/state.json`: a sessão da janela, no mesmo arquivo e formato da v1.
//! Gravação atômica (temporário 0600 + fsync + rename) e `.bak` com a última versão boa.
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use mygui_core::session::{Session, SessionError};
use serde_json::Value;

/// `$HOME/.config/my-gui/state.json`.
pub fn path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| Path::new(&h).join(".config").join("my-gui").join("state.json"))
}

/// Lê o documento; se o arquivo estiver corrompido, usa o `.bak`. Nada legível dá `{}`.
pub fn load(path: &Path) -> Value {
    for p in [path.to_path_buf(), bak(path)] {
        if let Some(doc) = read_object(&p) {
            return doc;
        }
    }
    Value::Object(Default::default())
}

/// Como [`load`], mas sem o `{}` silencioso: se `state.json` ou o `.bak` existe e nenhum dos dois lê
/// como objeto, erro. Sem nenhum dos dois, `{}`. Quem decide por uma marca de segurança (o MCP, #41)
/// usa esta; o resto do app segue com [`load`].
pub fn load_checked(path: &Path) -> Result<Value, StateError> {
    let mut present = false;
    for p in [path.to_path_buf(), bak(path)] {
        if let Some(doc) = read_object(&p) {
            return Ok(doc);
        }
        // `exists()` dá `false` também em erro de permissão: aqui só a ausência conta como ausência
        present |= !matches!(fs::symlink_metadata(&p), Err(e) if e.kind() == io::ErrorKind::NotFound);
    }
    if present { Err(StateError::Unreadable(path.to_path_buf())) } else { Ok(Value::Object(Default::default())) }
}

/// Leitura estrita, só do `state.json`, sem cair no `.bak`: o `.bak` é o estado anterior, e numa decisão ou
/// numa gravação de permissão ele pode trazer uma marca de Produção que já saiu ou uma permissão já retirada.
/// Sem o arquivo e sem `.bak`: `{}`. Sem o arquivo mas com `.bak`, ou com o arquivo ilegível ou que não seja
/// objeto: erro.
pub fn load_estrito(path: &Path) -> Result<Value, StateError> {
    if existe(path) {
        return read_object(path).ok_or_else(|| StateError::Unreadable(path.to_path_buf()));
    }
    if existe(&bak(path)) {
        return Err(StateError::Ausente(path.to_path_buf()));
    }
    Ok(Value::Object(Default::default()))
}

/// Sessão salva; sem arquivo (ou sem `ui`) dá sessão vazia.
pub fn load_session(path: &Path) -> Session {
    Session::from_doc(&load(path))
}

/// Grava a sessão (com o histórico) e mantém o resto do documento.
pub fn save_session(path: &Path, session: &Session) -> Result<(), StateError> {
    let mut doc = load(path);
    session.write_into(&mut doc)?;
    save(path, &doc)?;
    Ok(())
}

/// Conexões marcadas como somente leitura (#30): `connections.<alias>.read_only` no documento.
/// Fica no `state.json` e não no `~/.myclirc`, que o mycli também lê.
pub fn read_only_aliases(doc: &Value) -> HashSet<String> {
    let Some(map) = doc.get("connections").and_then(Value::as_object) else { return HashSet::new() };
    map.iter()
        .filter(|(_, v)| v.get("read_only").and_then(Value::as_bool) == Some(true))
        .map(|(alias, _)| alias.clone())
        .collect()
}

/// Ambiente explícito de uma conexão salva. Conexões legadas começam sem rótulo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Environment {
    #[default]
    Unspecified,
    Local,
    Staging,
    Production,
}

impl Environment {
    pub const ALL: [Self; 4] = [Self::Unspecified, Self::Local, Self::Staging, Self::Production];

    pub fn label(self) -> &'static str {
        match self {
            Self::Unspecified => "Sem ambiente",
            Self::Local => "Local",
            Self::Staging => "Homologação",
            Self::Production => "Produção",
        }
    }

    fn key(self) -> Option<&'static str> {
        match self {
            Self::Unspecified => None,
            Self::Local => Some("local"),
            Self::Staging => Some("staging"),
            Self::Production => Some("production"),
        }
    }
}

pub fn environments(doc: &Value) -> HashMap<String, Environment> {
    doc.get("connections")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(alias, options)| {
            let key = options.get("environment")?.as_str()?;
            Environment::ALL.into_iter().find(|e| e.key() == Some(key)).map(|e| (alias.clone(), e))
        })
        .collect()
}

pub fn set_read_only(path: &Path, old: Option<&str>, alias: &str, on: bool) -> io::Result<()> {
    let doc = load(path);
    let env = environments(&doc).get(old.unwrap_or(alias)).copied().unwrap_or_default();
    write_protection(path, doc, old, alias, on, env)
}

pub fn set_protection(path: &Path, old: Option<&str>, alias: &str, on: bool, env: Environment) -> io::Result<()> {
    write_protection(path, load(path), old, alias, on, env)
}

fn write_protection(
    path: &Path,
    mut doc: Value,
    old: Option<&str>,
    alias: &str,
    on: bool,
    env: Environment,
) -> io::Result<()> {
    let root = doc.as_object_mut().expect("load devolve objeto");
    let map = root.entry("connections").or_insert_with(|| Value::Object(Default::default()));
    if !map.is_object() {
        *map = Value::Object(Default::default());
    }
    let map = map.as_object_mut().expect("objeto");
    for name in old.into_iter().chain([alias]) {
        if let Some(entry) = map.get_mut(name).and_then(Value::as_object_mut) {
            entry.remove("read_only");
            entry.remove("environment");
        }
        if map.get(name).and_then(Value::as_object).is_some_and(|e| e.is_empty()) {
            map.remove(name);
        }
    }
    if on || env.key().is_some() {
        let entry = map.entry(alias).or_insert_with(|| Value::Object(Default::default()));
        if !entry.is_object() {
            *entry = Value::Object(Default::default());
        }
        let entry = entry.as_object_mut().expect("objeto");
        if on {
            entry.insert("read_only".into(), Value::Bool(true));
        }
        if let Some(key) = env.key() {
            entry.insert("environment".into(), key.into());
        }
    }
    save(path, &doc)
}

/// Preferência da interface ligada ou não: `prefs.<key>` no documento. Fica fora da seção `ui`,
/// que a sessão regrava inteira. Sem a chave (ou com valor estranho) vale desligada.
pub fn pref_flag(doc: &Value, key: &str) -> bool {
    pref(doc, key).and_then(Value::as_bool) == Some(true)
}

pub fn pref<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    doc.get("prefs")?.get(key)
}

/// Grava `prefs.<key>` e mantém o resto do documento.
pub fn set_pref_flag(path: &Path, key: &str, on: bool) -> io::Result<()> {
    set_pref(path, key, Value::Bool(on))
}

/// Grava um valor em `prefs.<key>`, preservando as outras preferências.
pub fn set_pref(path: &Path, key: &str, value: Value) -> io::Result<()> {
    let mut doc = load(path);
    let root = doc.as_object_mut().expect("load devolve objeto");
    let prefs = root.entry("prefs").or_insert_with(|| Value::Object(Default::default()));
    if !prefs.is_object() {
        *prefs = Value::Object(Default::default());
    }
    prefs.as_object_mut().expect("objeto").insert(key.into(), value);
    save(path, &doc)
}

/// Grava uma seção de topo (`<key>`) no `state.json` de forma atômica, mantendo `ui`, `hist` e o resto.
pub fn set_section(path: &Path, key: &str, value: Value) -> io::Result<()> {
    let mut doc = load(path);
    let root = doc.as_object_mut().expect("load devolve objeto");
    root.insert(key.into(), value);
    save(path, &doc)
}

/// Grava a configuração da IA na seção `ai`: troca as chaves de configuração e mantém
/// `result_grants` (as permissões de "Perguntar ao resultado"), que a tela de configurações não edita.
pub fn set_ai_settings(path: &Path, settings: Value) -> io::Result<()> {
    let mut doc = load(path);
    let root = doc.as_object_mut().expect("load devolve objeto");
    let mut section = match settings {
        Value::Object(map) => map,
        _ => Default::default(),
    };
    if let Some(grants) = root.get("ai").and_then(|ai| ai.get("result_grants")) {
        section.insert("result_grants".into(), grants.clone());
    }
    root.insert("ai".into(), Value::Object(section));
    save(path, &doc)
}

const MIN_COL_WIDTH: f32 = 36.0;
const MAX_COL_WIDTH: f32 = 1200.0;
const MAX_GRID_TABLES: usize = 200;

/// Chave estável para guardar as larguras das colunas de uma tabela (`db.table`).
pub fn grid_table_key(db: &str, table: &str) -> String {
    if db.is_empty() { table.to_string() } else { format!("{db}.{table}") }
}

/// Larguras salvas das colunas de `table_key` (`grid_widths.<table_key>.<col>`), ignorando
/// valores corrompidos ou fora de `36.0..=1200.0`.
pub fn table_column_widths(doc: &Value, table_key: &str) -> HashMap<String, f32> {
    doc.get("grid_widths")
        .and_then(|g| g.get(table_key))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(col, v)| {
            let w = v.as_f64()? as f32;
            (w.is_finite() && (MIN_COL_WIDTH..=MAX_COL_WIDTH).contains(&w)).then(|| (col.clone(), w))
        })
        .collect()
}

/// Grava as larguras de `table_key` de forma atômica, preservando `ui`, `hist` e o resto.
/// Mapa vazio remove a entrada da tabela; o histórico de tabelas fica limitado a 200 entradas.
pub fn set_table_column_widths(path: &Path, table_key: &str, widths: &HashMap<String, f32>) -> io::Result<()> {
    let mut doc = load(path);
    let root = doc.as_object_mut().expect("load devolve objeto");
    let valid: serde_json::Map<String, Value> = widths
        .iter()
        .filter(|(_, w)| w.is_finite() && (MIN_COL_WIDTH..=MAX_COL_WIDTH).contains(w))
        .filter_map(|(k, w)| serde_json::Number::from_f64(f64::from(w.round())).map(|n| (k.clone(), Value::Number(n))))
        .collect();
    if valid.is_empty() {
        if let Some(map) = root.get_mut("grid_widths").and_then(Value::as_object_mut) {
            map.remove(table_key);
        }
    } else {
        let grid_widths = root.entry("grid_widths").or_insert_with(|| Value::Object(Default::default()));
        if !grid_widths.is_object() {
            *grid_widths = Value::Object(Default::default());
        }
        let map = grid_widths.as_object_mut().expect("objeto");
        map.remove(table_key);
        map.insert(table_key.to_string(), Value::Object(valid));
        while map.len() > MAX_GRID_TABLES {
            let Some(oldest) = map.keys().next().cloned() else { break };
            map.remove(&oldest);
        }
    }
    save(path, &doc)
}

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Io(#[from] io::Error),
    /// O arquivo existe, mas nem ele nem o `.bak` leem como objeto JSON (#41).
    #[error("{} existe, mas não pôde ser lido como objeto JSON (nem o .bak)", .0.display())]
    Unreadable(PathBuf),
    /// O arquivo sumiu, mas o `.bak` existe (ex.: no meio de uma gravação): o estado atual não se sabe (#40).
    #[error("{} não existe, mas o .bak existe: o estado atual não se sabe", .0.display())]
    Ausente(PathBuf),
}

/// Grava o documento de forma atômica. A versão anterior vira `.bak`, mas só se ela for legível:
/// um arquivo corrompido não substitui o `.bak` bom.
pub fn save(path: &Path, doc: &Value) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let raw = serde_json::to_string(doc).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(raw.as_bytes())?;
        f.sync_all()?;
    }
    if read_object(path).is_some() {
        fs::rename(path, bak(path))?;
    }
    fs::rename(&tmp, path)?;
    // fsync do diretório: o rename sobrevive a queda de energia
    if let Ok(d) = fs::File::open(dir) {
        _ = d.sync_all();
    }
    Ok(())
}

fn bak(path: &Path) -> PathBuf {
    path.with_extension("json.bak")
}

/// Existe, mesmo sem conseguir ler (permissão, link quebrado): só a ausência conta como ausente.
fn existe(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn read_object(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    let doc: Value = serde_json::from_str(&text).ok()?;
    doc.is_object().then_some(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_core::history::HistEntry;
    use mygui_core::session::TabState;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mygui-state-{}-{name}", std::process::id()));
        _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn session(sql: &str) -> Session {
        Session {
            alias: "local".into(),
            dbs: Default::default(),
            act: 0,
            tabs: vec![TabState {
                title: "consulta".into(),
                sql: sql.into(),
                pinned: false,
                alias: "local".into(),
                db: "demo".into(),
                limit: 1000,
                chart: None,
            }],
            sidebar_hidden: false,
            hist: vec![],
            sidebar_width: None,
        }
    }

    #[test]
    fn ida_e_volta() {
        let p = dir("ida").join("state.json");
        save_session(&p, &session("select 1")).unwrap();
        assert_eq!(load_session(&p).tabs[0].sql, "select 1");
    }

    #[test]
    fn corrompido_cai_no_bak_e_nao_o_sobrescreve() {
        let p = dir("bak").join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap(); // agora o .bak é "bom"
        fs::write(&p, "{ truncado").unwrap();
        assert_eq!(load_session(&p).tabs[0].sql, "bom");
        // salvar em cima do arquivo corrompido não pode trocar o .bak bom por ele
        save_session(&p, &session("novo")).unwrap();
        assert_eq!(read_object(&bak(&p)).unwrap()["ui"]["tabs"][0]["sql"], "bom");
        assert_eq!(load_session(&p).tabs[0].sql, "novo");
    }

    #[test]
    fn preserva_hist_da_v1() {
        let p = dir("hist").join("state.json");
        let old = serde_json::json!({"sql": "antigo", "alias": "a", "db": "d", "t": 5});
        save(&p, &serde_json::json!({ "hist": [old] })).unwrap();
        // abrir e gravar sem mexer no histórico não o perde
        save_session(&p, &load_session(&p)).unwrap();
        assert_eq!(load(&p)["hist"][0], old);
        let mut s = load_session(&p);
        s.hist
            .insert(0, HistEntry { sql: "novo".into(), alias: "a".into(), db: "d".into(), t: 9, ..Default::default() });
        save_session(&p, &s).unwrap();
        assert_eq!(load_session(&p).hist.len(), 2);
        assert_eq!(load_session(&p).hist[0].sql, "novo");
    }

    #[cfg(unix)]
    #[test]
    fn arquivo_so_para_o_dono() {
        use std::os::unix::fs::PermissionsExt as _;
        let p = dir("perm").join("state.json");
        save_session(&p, &session("x")).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn sem_arquivo_da_sessao_vazia() {
        let p = dir("vazio").join("nao-existe.json");
        assert_eq!(load_session(&p), Session::default());
    }

    #[test]
    fn ambiente_segue_a_conexao_renomeada_e_preserva_a_sessao() {
        let p = dir("ambiente").join("state.json");
        save_session(&p, &session("select 1")).unwrap();
        assert!(environments(&load(&p)).is_empty());
        set_protection(&p, None, "prod", true, Environment::Production).unwrap();
        save_session(&p, &load_session(&p)).unwrap();
        set_protection(&p, Some("prod"), "demo", false, Environment::Staging).unwrap();
        assert_eq!(environments(&load(&p)), HashMap::from([("demo".into(), Environment::Staging)]));
        assert!(read_only_aliases(&load(&p)).is_empty());
        assert_eq!(load_session(&p).tabs[0].sql, "select 1");
        set_protection(&p, None, "demo", false, Environment::Unspecified).unwrap();
        assert!(environments(&load(&p)).is_empty());
    }

    #[test]
    fn somente_leitura_por_conexao() {
        let p = dir("ro").join("state.json");
        save_session(&p, &session("x")).unwrap();
        set_read_only(&p, None, "prod", true).unwrap();
        set_read_only(&p, None, "local", false).unwrap();
        assert_eq!(read_only_aliases(&load(&p)), HashSet::from(["prod".to_string()]));
        // gravar a sessão não perde a marca, e a marca não perde a sessão
        save_session(&p, &load_session(&p)).unwrap();
        assert!(read_only_aliases(&load(&p)).contains("prod"));
        assert_eq!(load_session(&p).tabs[0].sql, "x");
        // renomear leva a marca; desligar tira
        set_read_only(&p, Some("prod"), "producao", true).unwrap();
        assert_eq!(read_only_aliases(&load(&p)), HashSet::from(["producao".to_string()]));
        set_read_only(&p, None, "producao", false).unwrap();
        assert!(read_only_aliases(&load(&p)).is_empty());
        assert_eq!(load(&p)["connections"], serde_json::json!({}));
    }

    #[test]
    fn preferencia_sobrevive_a_sessao() {
        let p = dir("pref").join("state.json");
        assert!(!pref_flag(&load(&p), "pvInsOpen"));
        save_session(&p, &session("x")).unwrap();
        set_pref_flag(&p, "pvInsOpen", true).unwrap();
        // gravar a sessão regrava `ui`, mas não mexe em `prefs`; e a preferência não perde a sessão
        save_session(&p, &load_session(&p)).unwrap();
        assert!(pref_flag(&load(&p), "pvInsOpen"));
        assert_eq!(load_session(&p).tabs[0].sql, "x");
        set_pref_flag(&p, "pvInsOpen", false).unwrap();
        assert!(!pref_flag(&load(&p), "pvInsOpen"));
    }

    #[test]
    fn preferencia_ignora_formato_estranho() {
        assert!(!pref_flag(&serde_json::json!({"prefs": [1]}), "pvInsOpen"));
        assert!(!pref_flag(&serde_json::json!({"prefs": {"pvInsOpen": "1"}}), "pvInsOpen"));
        let p = dir("pref-estranho").join("state.json");
        save(&p, &serde_json::json!({"prefs": 3, "hist": []})).unwrap();
        set_pref_flag(&p, "pvInsOpen", true).unwrap();
        assert!(pref_flag(&load(&p), "pvInsOpen"));
        assert_eq!(load(&p)["hist"], serde_json::json!([]));
    }

    #[test]
    fn somente_leitura_ignora_formato_estranho() {
        assert!(read_only_aliases(&serde_json::json!({"connections": [1]})).is_empty());
        assert!(read_only_aliases(&serde_json::json!({"connections": {"a": {"read_only": "sim"}}})).is_empty());
    }

    #[test]
    fn secao_ai_sobrevive_a_sessao() {
        let p = dir("ai-sec").join("state.json");
        save_session(&p, &session("select 1")).unwrap();
        let ai = serde_json::json!({"provider": "claude-cli", "model": "sonnet"});
        set_section(&p, "ai", ai.clone()).unwrap();
        save_session(&p, &load_session(&p)).unwrap();
        assert_eq!(load(&p)["ai"], ai);
        assert_eq!(load_session(&p).tabs[0].sql, "select 1");
    }

    #[test]
    fn larguras_da_grade_sobrevivem_a_sessao_e_ignoram_invalidos() {
        let p = dir("widths").join("state.json");
        save_session(&p, &session("select 1")).unwrap();
        let key = grid_table_key("app", "clientes");
        assert_eq!(key, "app.clientes");
        assert_eq!(grid_table_key("", "t"), "t");

        let mut widths = HashMap::new();
        widths.insert("nome".into(), 240.0);
        widths.insert("id".into(), 64.0);
        widths.insert("lixo".into(), f32::NAN);
        widths.insert("enorme".into(), 9999.0);
        set_table_column_widths(&p, &key, &widths).unwrap();

        save_session(&p, &load_session(&p)).unwrap();
        let loaded = table_column_widths(&load(&p), &key);
        assert_eq!(loaded, HashMap::from([("nome".into(), 240.0), ("id".into(), 64.0)]));

        set_table_column_widths(&p, &key, &HashMap::new()).unwrap();
        assert!(table_column_widths(&load(&p), &key).is_empty());

        let weird = serde_json::json!({"grid_widths": {"app.clientes": {"a": "x", "b": 10.0, "c": 120.0}}});
        assert_eq!(table_column_widths(&weird, "app.clientes"), HashMap::from([("c".into(), 120.0)]));
    }

    #[test]
    fn carregamento_estrito_recusa_arquivo_ilegivel() {
        let p = dir("estrito").join("state.json");
        // sem arquivo nenhum: `{}`, como `load`
        assert_eq!(load_checked(&p).unwrap(), serde_json::json!({}));
        // o principal ilegível e sem `.bak`: erro (`load` daria `{}`, e a marca de Produção sumiria)
        fs::write(&p, "{ truncado").unwrap();
        assert!(matches!(load_checked(&p), Err(StateError::Unreadable(_))));
        assert_eq!(load(&p), serde_json::json!({}));
        // JSON que não é objeto também não conta
        fs::write(&p, "[1, 2]").unwrap();
        assert!(load_checked(&p).is_err());
        // principal ilegível com `.bak` bom: vale o `.bak`, como em `load`
        save(&p, &serde_json::json!({"connections": {"prod": {"environment": "production"}}})).unwrap();
        save(&p, &serde_json::json!({"connections": {}})).unwrap(); // agora o `.bak` é o de cima
        fs::write(&p, "{ truncado").unwrap();
        let doc = load_checked(&p).unwrap();
        assert_eq!(environments(&doc).get("prod"), Some(&Environment::Production));
        // sem o `.bak`, o principal ilegível volta a ser erro
        fs::remove_file(bak(&p)).unwrap();
        assert!(load_checked(&p).is_err());
        // principal ausente (instante do `rename` no `save`) e `.bak` corrompido: erro
        fs::remove_file(&p).unwrap();
        fs::write(bak(&p), "{ truncado").unwrap();
        assert!(load_checked(&p).is_err());
        // os dois ausentes: `{}`
        fs::remove_file(bak(&p)).unwrap();
        assert_eq!(load_checked(&p).unwrap(), serde_json::json!({}));
    }

    #[test]
    fn leitura_estrita_nunca_usa_o_bak() {
        let p = dir("estrito-sem-bak").join("state.json");
        // os dois ausentes: `{}`
        assert_eq!(load_estrito(&p).unwrap(), serde_json::json!({}));
        // o principal bom: lê, e o `.bak` não importa
        save(&p, &serde_json::json!({"a": 1})).unwrap();
        save(&p, &serde_json::json!({"a": 2})).unwrap();
        assert_eq!(load_estrito(&p).unwrap(), serde_json::json!({"a": 2}));
        // o principal ilegível: erro, mesmo com `.bak` bom (o `load_checked` daria o `.bak`)
        fs::write(&p, "{ truncado").unwrap();
        assert!(matches!(load_estrito(&p), Err(StateError::Unreadable(_))));
        assert_eq!(load_checked(&p).unwrap(), serde_json::json!({"a": 1}));
        // JSON que não é objeto: erro
        fs::write(&p, "[1, 2]").unwrap();
        assert!(matches!(load_estrito(&p), Err(StateError::Unreadable(_))));
        // principal ausente com `.bak`: erro
        fs::remove_file(&p).unwrap();
        assert!(matches!(load_estrito(&p), Err(StateError::Ausente(_))));
        // principal ausente e sem `.bak`: `{}`
        fs::remove_file(bak(&p)).unwrap();
        assert_eq!(load_estrito(&p).unwrap(), serde_json::json!({}));
    }
}
