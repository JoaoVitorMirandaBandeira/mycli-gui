//! Histórico de consultas no formato da chave `hist` do `state.json` da v1: lista da mais nova
//! para a mais antiga, cada item com `sql`, `alias`, `db` e `t` (milissegundos desde 1970).
use serde_json::{Value, json};

/// Itens guardados, como na v1.
pub const MAX_ENTRIES: usize = 300;

/// Tamanho máximo do SQL de um item, em caracteres, como na v1.
pub const MAX_SQL_CHARS: usize = 12_000;

/// Itens que o modal mostra de uma vez, como na v1.
pub const SHOWN: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistEntry {
    pub sql: String,
    pub alias: String,
    pub db: String,
    pub t: u64,
}

/// Lê `hist` do documento; item sem `sql` de texto é ignorado e a lista é cortada em `MAX_ENTRIES`.
pub fn from_doc(doc: &Value) -> Vec<HistEntry> {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    doc.get("hist")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|h| {
            Some(HistEntry {
                sql: h.get("sql")?.as_str()?.to_string(),
                alias: text(h, "alias"),
                db: text(h, "db"),
                t: h.get("t").and_then(Value::as_f64).map_or(0, |t| t.max(0.0) as u64),
            })
        })
        .take(MAX_ENTRIES)
        .collect()
}

/// Grava `hist` em `doc` (que já é objeto).
pub fn write_into(doc: &mut Value, hist: &[HistEntry]) {
    let list: Vec<Value> = hist.iter().map(|h| json!({"sql": h.sql, "alias": h.alias, "db": h.db, "t": h.t})).collect();
    if let Value::Object(map) = doc {
        map.insert("hist".into(), Value::Array(list));
    }
}

/// Põe `entry` no topo. Repetir o SQL do topo não duplica; o SQL é cortado em `MAX_SQL_CHARS`.
/// Devolve se a lista mudou.
pub fn push(hist: &mut Vec<HistEntry>, mut entry: HistEntry) -> bool {
    if hist.first().is_some_and(|h| h.sql == entry.sql) {
        return false;
    }
    if let Some((end, _)) = entry.sql.char_indices().nth(MAX_SQL_CHARS) {
        entry.sql.truncate(end);
    }
    hist.insert(0, entry);
    hist.truncate(MAX_ENTRIES);
    true
}

/// Índices dos itens que combinam com a busca (no SQL ou no alias, sem diferenciar caixa),
/// até `SHOWN`. Busca vazia mostra os mais novos.
pub fn search(hist: &[HistEntry], query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    hist.iter()
        .enumerate()
        .filter(|(_, h)| q.is_empty() || h.sql.to_lowercase().contains(&q) || h.alias.to_lowercase().contains(&q))
        .map(|(i, _)| i)
        .take(SHOWN)
        .collect()
}

/// "há 5 min", "há 2 h", "há 3 d": a idade de um item, sem depender do fuso horário.
pub fn age_label(now_ms: u64, t_ms: u64) -> String {
    let secs = now_ms.saturating_sub(t_ms) / 1000;
    match secs {
        0..60 => "agora".into(),
        60..3600 => format!("há {} min", secs / 60),
        3600..86_400 => format!("há {} h", secs / 3600),
        _ if t_ms == 0 => "data desconhecida".into(),
        _ => format!("há {} d", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idade_em_minutos_horas_e_dias() {
        let now = 10_000_000_000;
        assert_eq!(age_label(now, now - 30_000), "agora");
        assert_eq!(age_label(now, now - 5 * 60_000), "há 5 min");
        assert_eq!(age_label(now, now - 2 * 3_600_000), "há 2 h");
        assert_eq!(age_label(now, now - 3 * 86_400_000), "há 3 d");
        assert_eq!(age_label(now, 0), "data desconhecida");
        assert_eq!(age_label(now, now + 1000), "agora", "relógio adiantado não quebra");
    }

    fn entry(sql: &str) -> HistEntry {
        HistEntry { sql: sql.into(), alias: "local".into(), db: "demo".into(), t: 1 }
    }

    #[test]
    fn le_o_formato_da_v1() {
        let doc = json!({"hist": [
            {"sql": "select 1", "alias": "local", "db": "demo", "t": 1700000000000u64},
            {"sql": 5},
            {"sql": "select 2"},
        ]});
        let h = from_doc(&doc);
        assert_eq!(h.len(), 2);
        assert_eq!(
            h[0],
            HistEntry { sql: "select 1".into(), alias: "local".into(), db: "demo".into(), t: 1_700_000_000_000 }
        );
        assert_eq!((h[1].alias.as_str(), h[1].t), ("", 0));
        assert!(from_doc(&json!({})).is_empty());
    }

    #[test]
    fn ida_e_volta() {
        let mut doc = json!({"ui": {"act": 2}});
        write_into(&mut doc, &[entry("a"), entry("b")]);
        assert_eq!(doc["ui"]["act"], 2);
        assert_eq!(doc["hist"][0], json!({"sql": "a", "alias": "local", "db": "demo", "t": 1}));
        assert_eq!(from_doc(&doc), vec![entry("a"), entry("b")]);
    }

    #[test]
    fn novo_vai_para_o_topo_sem_repetir_o_ultimo() {
        let mut h = vec![];
        assert!(push(&mut h, entry("a")));
        assert!(!push(&mut h, entry("a")));
        assert!(push(&mut h, entry("b")));
        assert!(push(&mut h, entry("a")), "só o topo conta: a repetição não adjacente entra");
        assert_eq!(h.iter().map(|e| e.sql.as_str()).collect::<Vec<_>>(), ["a", "b", "a"]);
    }

    #[test]
    fn limita_itens_e_tamanho() {
        let mut h = vec![];
        for i in 0..MAX_ENTRIES + 20 {
            push(&mut h, entry(&format!("select {i}")));
        }
        assert_eq!(h.len(), MAX_ENTRIES);
        assert_eq!(h[0].sql, format!("select {}", MAX_ENTRIES + 19));
        push(&mut h, entry(&"é".repeat(MAX_SQL_CHARS + 5)));
        assert_eq!(h[0].sql.chars().count(), MAX_SQL_CHARS);
    }

    #[test]
    fn busca_no_sql_e_no_alias_sem_caixa() {
        let h = vec![
            HistEntry { sql: "SELECT * FROM Users".into(), alias: "prod".into(), db: "x".into(), t: 1 },
            HistEntry { sql: "select 1".into(), alias: "local".into(), db: "x".into(), t: 2 },
        ];
        assert_eq!(search(&h, "users"), [0]);
        assert_eq!(search(&h, "LOCAL"), [1]);
        assert_eq!(search(&h, ""), [0, 1]);
        assert!(search(&h, "nada").is_empty());
    }
}
