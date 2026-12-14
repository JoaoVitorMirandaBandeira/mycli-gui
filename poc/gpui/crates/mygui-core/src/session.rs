//! Sessão da janela (abas, SQL, aba ativa, último banco por conexão) no formato da seção `ui` do
//! `state.json` da v1. Só converte entre `Value` e `Session`; o arquivo fica no `mygui-db`.
//! O histórico (`hist`, formato da v1) vai junto; as demais chaves do documento são preservadas.
use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::history::{self, HistEntry};

/// Limite do documento, como na v1.
pub const MAX_BYTES: usize = 8_000_000;

/// Título usado quando a aba está vazia, como na v1.
const DEFAULT_TITLE: &str = "consulta";

/// "linhas máx." de uma aba que não tem o campo (documentos da v1 e sessões antigas).
pub const DEFAULT_LIMIT: usize = 1000;

/// "linhas máx." ilimitado: a consulta traz o resultado inteiro. No `state.json` vira `0`.
pub const UNLIMITED: usize = usize::MAX;

/// `limit` do `state.json` → "linhas máx." da aba (`0` é ilimitado).
fn limit_from_doc(n: u64) -> usize {
    if n == 0 { UNLIMITED } else { usize::try_from(n).unwrap_or(UNLIMITED) }
}

/// "linhas máx." da aba → `limit` do `state.json` (ilimitado grava `0`).
fn limit_to_doc(limit: usize) -> u64 {
    if limit == UNLIMITED { 0 } else { limit as u64 }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabState {
    pub title: String,
    pub sql: String,
    pub pinned: bool,
    /// Conexão e banco da aba (a v1 guarda por aba; a v2 ainda usa uma conexão por janela).
    pub alias: String,
    pub db: String,
    /// "linhas máx." da aba (v2; a v1 não grava, então sem o campo vale `DEFAULT_LIMIT`).
    pub limit: usize,
    /// Configuração opcional do gráfico ligado ao SQL da aba.
    pub chart: Option<Value>,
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
    /// Lateral escondida. Falso (padrão) quando o documento não diz nada: lateral aberta.
    pub sidebar_hidden: bool,
    /// Histórico de consultas (chave `hist` da v1), da mais nova para a mais antiga.
    pub hist: Vec<HistEntry>,
    /// Largura da lateral em px (v2); `None` quando o documento não diz (largura padrão).
    pub sidebar_width: Option<u32>,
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
                    limit: t.get("limit").and_then(Value::as_u64).map_or(DEFAULT_LIMIT, limit_from_doc),
                    chart: t.get("chart").filter(|value| value.is_object()).cloned(),
                })
            })
            .collect();
        let act = ui.get("act").and_then(Value::as_u64).unwrap_or(0) as usize;
        let sidebar_hidden = ui.get("sidebar").and_then(Value::as_bool) == Some(false);
        let sidebar_width = ui.get("sidebarW").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
        Session {
            alias: text(ui, "alias"),
            dbs,
            act: act.min(tabs.len().saturating_sub(1)),
            tabs,
            sidebar_hidden,
            hist: history::from_doc(doc),
            sidebar_width,
        }
    }

    /// Grava a seção `ui` em `doc` e mantém o resto. `dbs` de outras conexões, já salvos,
    /// continuam; os desta sessão são atualizados.
    pub fn write_into(&self, doc: &mut Value) -> Result<(), SessionError> {
        if !doc.is_object() {
            *doc = Value::Object(Map::new());
        }
        let mut dbs = doc.pointer("/ui/dbs").and_then(Value::as_object).cloned().unwrap_or_default();
        for (alias, db) in &self.dbs {
            dbs.insert(alias.clone(), json!(db));
        }
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .map(|t| {
                let limit = limit_to_doc(t.limit);
                let mut tab = json!({"title": t.title, "sql": t.sql, "pinned": t.pinned, "alias": t.alias, "db": t.db, "limit": limit});
                if let Some(chart) = &t.chart {
                    tab["chart"] = chart.clone();
                }
                tab
            })
            .collect();
        let mut ui =
            json!({"alias": self.alias, "dbs": dbs, "act": self.act, "tabs": tabs, "sidebar": !self.sidebar_hidden});
        if let (Some(w), Some(map)) = (self.sidebar_width, ui.as_object_mut()) {
            map.insert("sidebarW".into(), json!(w));
        }
        if let Value::Object(map) = doc {
            map.insert("ui".into(), ui);
        }
        history::write_into(doc, &self.hist);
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
    fn guarda_limite_e_lateral() {
        let mut doc = json!({});
        let s = Session {
            tabs: vec![TabState {
                title: "consulta".into(),
                sql: "select 1".into(),
                pinned: false,
                alias: "local".into(),
                db: "demo".into(),
                limit: 20000,
                chart: Some(json!({"sql": "select 2", "settings": {}})),
            }],
            sidebar_hidden: true,
            ..Session::default()
        };
        s.write_into(&mut doc).unwrap();
        let back = Session::from_doc(&doc);
        assert_eq!(back.tabs[0].limit, 20000);
        assert_eq!(back.tabs[0].chart, s.tabs[0].chart);
        assert!(back.sidebar_hidden);
    }

    #[test]
    fn limite_ilimitado_grava_zero_e_volta_ilimitado() {
        let mut doc = json!({});
        let s = Session {
            tabs: vec![TabState {
                title: "consulta".into(),
                sql: "select 1".into(),
                pinned: false,
                alias: "local".into(),
                db: "demo".into(),
                limit: UNLIMITED,
                chart: None,
            }],
            ..Session::default()
        };
        s.write_into(&mut doc).unwrap();
        assert_eq!(doc.pointer("/ui/tabs/0/limit"), Some(&json!(0)));
        assert_eq!(Session::from_doc(&doc).tabs[0].limit, UNLIMITED);
    }

    #[test]
    fn sem_limite_nem_lateral_usa_padrao() {
        let s = Session::from_doc(&v1_doc());
        assert!(s.tabs.iter().all(|t| t.limit == DEFAULT_LIMIT));
        assert!(!s.sidebar_hidden, "documento sem a chave: lateral aberta");
        assert_eq!(s.sidebar_width, None);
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
                limit: 5000,
                chart: None,
            }],
            sidebar_hidden: true,
            hist: Session::from_doc(&doc).hist,
            sidebar_width: Some(320),
        };
        s.write_into(&mut doc).unwrap();
        assert_eq!(doc["hist"][0]["sql"], "select 0");
        assert_eq!(Session::from_doc(&doc).sidebar_width, Some(320));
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
                limit: DEFAULT_LIMIT,
                chart: None,
            }],
            ..Session::default()
        };
        assert!(matches!(s.write_into(&mut json!({})), Err(SessionError::TooLarge(_))));
    }
}
