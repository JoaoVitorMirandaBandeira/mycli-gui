//! Sessão da janela (abas, SQL, aba ativa, último banco por conexão) no formato da seção `ui` do
//! `state.json` da v1. Só converte entre `Value` e `Session`; o arquivo fica no `mygui-db`.
//! As demais chaves do documento (ex.: `hist`, o histórico da v1) são preservadas.
use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

/// Limite do documento, como na v1.
pub const MAX_BYTES: usize = 8_000_000;

/// Título usado quando a aba está vazia, como na v1.
const DEFAULT_TITLE: &str = "consulta";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabState {
    pub title: String,
    pub sql: String,
    pub pinned: bool,
    /// Conexão e banco da aba (a v1 guarda por aba; a v2 ainda usa uma conexão por janela).
    pub alias: String,
    pub db: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    /// Conexão salva em uso.
    pub alias: String,
    /// Último banco usado em cada conexão salva.
    pub dbs: BTreeMap<String, String>,
    /// Índice da aba ativa.
    pub act: usize,
    pub tabs: Vec<TabState>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SessionError {
    #[error("estado grande demais ({0} bytes)")]
    TooLarge(usize),
}

impl Session {
    /// Lê a seção `ui` do documento como a v1: abas sem SQL de texto são ignoradas, e a aba
    /// ativa é limitada ao que existe. Documento sem `ui` dá sessão vazia.
    pub fn from_doc(doc: &Value) -> Session {
        let ui = doc.get("ui").unwrap_or(&Value::Null);
        let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let dbs = ui
            .get("dbs")
            .and_then(Value::as_object)
            .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        let tabs: Vec<TabState> = ui
            .get("tabs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| {
                let sql = t.get("sql")?.as_str()?.to_string();
                let title = t.get("title").and_then(Value::as_str).filter(|s| !s.is_empty());
                Some(TabState {
                    title: title.unwrap_or(DEFAULT_TITLE).to_string(),
                    sql,
                    pinned: t.get("pinned").and_then(Value::as_bool).unwrap_or(false),
                    alias: text(t, "alias"),
                    db: text(t, "db"),
                })
            })
            .collect();
        let act = ui.get("act").and_then(Value::as_u64).unwrap_or(0) as usize;
        Session {
            alias: text(ui, "alias"),
            dbs,
            act: act.min(tabs.len().saturating_sub(1)),
            tabs,
        }
    }

    /// Grava a seção `ui` em `doc` e mantém o resto. `dbs` de outras conexões, já salvos,
    /// continuam; os desta sessão são atualizados.
    pub fn write_into(&self, doc: &mut Value) -> Result<(), SessionError> {
        if !doc.is_object() {
            *doc = Value::Object(Map::new());
        }
        let mut dbs = doc
            .pointer("/ui/dbs")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (alias, db) in &self.dbs {
            dbs.insert(alias.clone(), json!(db));
        }
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .map(|t| json!({"title": t.title, "sql": t.sql, "pinned": t.pinned, "alias": t.alias, "db": t.db}))
            .collect();
        let ui = json!({"alias": self.alias, "dbs": dbs, "act": self.act, "tabs": tabs});
        if let Value::Object(map) = doc {
            map.insert("ui".into(), ui);
        }
        let size = serde_json::to_string(doc).map(|s| s.len()).unwrap_or(0);
        if size > MAX_BYTES {
            return Err(SessionError::TooLarge(size));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v1_doc() -> Value {
        json!({
            "ui": {
                "alias": "local",
                "dbs": {"local": "demo", "prod": "x"},
                "act": 1,
                "tabs": [
                    {"title": "select", "sql": "select 1", "pinned": true, "alias": "local", "db": "demo"},
                    {"sql": 42},
                    {"sql": "", "alias": "prod"},
                ]
            },
            "hist": [{"sql": "select 0", "ms": 3}]
        })
    }

    #[test]
    fn le_a_secao_ui_da_v1() {
        let s = Session::from_doc(&v1_doc());
        assert_eq!(s.alias, "local");
        assert_eq!(s.dbs.get("prod").map(String::as_str), Some("x"));
        // a aba com `sql` não-texto some; a vazia continua, com título padrão
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.tabs[0].title, "select");
        assert!(s.tabs[0].pinned);
        assert_eq!(s.tabs[1].title, "consulta");
        assert_eq!(s.tabs[1].alias, "prod");
        assert_eq!(s.act, 1);
    }

    #[test]
    fn limita_a_aba_ativa() {
        let doc = json!({"ui": {"act": 9, "tabs": [{"sql": "a"}]}});
        assert_eq!(Session::from_doc(&doc).act, 0);
        assert_eq!(Session::from_doc(&json!({})).tabs, vec![]);
    }

    #[test]
    fn grava_preservando_hist_e_outros_bancos() {
        let mut doc = v1_doc();
        let s = Session {
            alias: "local".into(),
            dbs: BTreeMap::from([("local".into(), "outro".into())]),
            act: 0,
            tabs: vec![TabState {
                title: "consulta".into(),
                sql: "select 2".into(),
                pinned: false,
                alias: "local".into(),
                db: "outro".into(),
            }],
        };
        s.write_into(&mut doc).unwrap();
        assert_eq!(doc["hist"], v1_doc()["hist"]);
        assert_eq!(doc["ui"]["dbs"]["prod"], "x");
        assert_eq!(doc["ui"]["dbs"]["local"], "outro");
        assert_eq!(Session::from_doc(&doc).tabs, s.tabs);
    }

    #[test]
    fn documento_que_nao_e_objeto_vira_objeto() {
        let mut doc = json!([1, 2]);
        Session::default().write_into(&mut doc).unwrap();
        assert!(doc["ui"].is_object());
    }

    #[test]
    fn recusa_documento_grande() {
        let s = Session {
            tabs: vec![TabState {
                title: String::new(),
                sql: "x".repeat(MAX_BYTES),
                pinned: false,
                alias: String::new(),
                db: String::new(),
            }],
            ..Session::default()
        };
        assert!(matches!(s.write_into(&mut json!({})), Err(SessionError::TooLarge(_))));
    }
}
