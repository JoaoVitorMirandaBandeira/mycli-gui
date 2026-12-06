//! `~/.config/my-gui/state.json`: a sessão da janela, no mesmo arquivo e formato da v1.
//! Gravação atômica (temporário 0600 + fsync + rename) e `.bak` com a última versão boa.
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

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Io(#[from] io::Error),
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
        s.hist.insert(0, HistEntry { sql: "novo".into(), alias: "a".into(), db: "d".into(), t: 9 });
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
}
