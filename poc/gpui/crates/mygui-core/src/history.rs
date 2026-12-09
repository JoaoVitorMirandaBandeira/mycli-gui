//! Histórico de consultas no formato da chave `hist` do `state.json` da v1: lista da mais nova
//! para a mais antiga, cada item com `sql`, `alias`, `db` e `t` (milissegundos desde 1970).
//! A v2 acrescenta, quando há, `runs` (duração em ms das últimas execuções bem-sucedidas),
//! `rows` (linhas devolvidas ou afetadas) e `err` (a primeira linha do erro); a v1 os ignora.
use serde_json::{Map, Value, json};

use crate::sql::{TokenKind, lex};

/// Itens guardados, como na v1.
pub const MAX_ENTRIES: usize = 300;

/// Tamanho máximo do SQL de um item, em caracteres, como na v1.
pub const MAX_SQL_CHARS: usize = 12_000;

/// Itens que o modal mostra de uma vez, como na v1.
pub const SHOWN: usize = 80;

/// Durações guardadas por item (as execuções repetidas em seguida caem no mesmo item).
pub const MAX_RUNS: usize = 20;

/// Tamanho máximo da mensagem de erro guardada, em caracteres.
pub const MAX_ERR_CHARS: usize = 300;

/// Pontos do *sparkline* de tempo.
pub const SPARK_POINTS: usize = 12;

/// Itens do topo em que se procura a execução que acabou de terminar.
const FINISH_LOOKBACK: usize = 50;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistEntry {
    pub sql: String,
    pub alias: String,
    pub db: String,
    pub t: u64,
    /// Duração (ms) das execuções bem-sucedidas, da mais antiga para a mais nova.
    pub runs: Vec<u64>,
    /// Linhas devolvidas (ou afetadas) na última execução bem-sucedida.
    pub rows: Option<u64>,
    /// Erro da última execução; `None` quando deu certo (ou ainda não terminou).
    pub error: Option<String>,
}

impl HistEntry {
    /// Duração da última execução bem-sucedida.
    pub fn last_ms(&self) -> Option<u64> {
        self.runs.last().copied()
    }
}

/// Como uma execução terminou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok { ms: u64, rows: Option<u64> },
    Error(String),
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
                runs: h
                    .get("runs")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_u64)
                    .take(MAX_RUNS)
                    .collect(),
                rows: h.get("rows").and_then(Value::as_u64),
                error: h.get("err").and_then(Value::as_str).map(str::to_string),
            })
        })
        .take(MAX_ENTRIES)
        .collect()
}

/// Grava `hist` em `doc` (que já é objeto).
pub fn write_into(doc: &mut Value, hist: &[HistEntry]) {
    let list: Vec<Value> = hist.iter().map(entry_json).collect();
    if let Value::Object(map) = doc {
        map.insert("hist".into(), Value::Array(list));
    }
}

fn entry_json(h: &HistEntry) -> Value {
    let mut m = Map::new();
    m.insert("sql".into(), json!(h.sql));
    m.insert("alias".into(), json!(h.alias));
    m.insert("db".into(), json!(h.db));
    m.insert("t".into(), json!(h.t));
    if !h.runs.is_empty() {
        m.insert("runs".into(), json!(h.runs));
    }
    if let Some(rows) = h.rows {
        m.insert("rows".into(), json!(rows));
    }
    if let Some(err) = &h.error {
        m.insert("err".into(), json!(err));
    }
    Value::Object(m)
}

fn truncate_chars(s: &mut String, max: usize) {
    if let Some((end, _)) = s.char_indices().nth(max) {
        s.truncate(end);
    }
}

/// Põe `entry` no topo. Repetir o SQL do topo não duplica; o SQL é cortado em `MAX_SQL_CHARS`.
/// Devolve se a lista mudou.
pub fn push(hist: &mut Vec<HistEntry>, mut entry: HistEntry) -> bool {
    if hist.first().is_some_and(|h| h.sql == entry.sql) {
        return false;
    }
    truncate_chars(&mut entry.sql, MAX_SQL_CHARS);
    hist.insert(0, entry);
    hist.truncate(MAX_ENTRIES);
    true
}

/// A execução de `sql` terminou: grava duração e linhas (ou o erro) no item mais novo com esse
/// SQL. Devolve se achou o item.
pub fn finish(hist: &mut [HistEntry], sql: &str, outcome: Outcome) -> bool {
    let mut sql = sql.to_string();
    truncate_chars(&mut sql, MAX_SQL_CHARS);
    let Some(h) = hist.iter_mut().take(FINISH_LOOKBACK).find(|h| h.sql == sql) else { return false };
    match outcome {
        Outcome::Ok { ms, rows } => {
            h.error = None;
            h.rows = rows;
            h.runs.push(ms);
            let extra = h.runs.len().saturating_sub(MAX_RUNS);
            h.runs.drain(..extra);
        }
        Outcome::Error(e) => {
            let mut e = e.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("erro").to_string();
            truncate_chars(&mut e, MAX_ERR_CHARS);
            h.error = Some(e);
            h.rows = None;
        }
    }
    true
}

/// O "formato" da consulta: sem comentários, com textos e números trocados por `?`, palavras
/// em minúsculas e espaços normalizados. `WHERE id = 1` e `where id=2` dão o mesmo.
pub fn fingerprint(sql: &str) -> String {
    let mut out = String::new();
    for t in lex(sql) {
        let piece = match t.kind {
            TokenKind::Comment => continue,
            TokenKind::Str | TokenKind::Num => "?".to_string(),
            TokenKind::Word => t.text.to_lowercase(),
            TokenKind::Id | TokenKind::Op => t.text.to_string(),
        };
        if piece == ";" {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&piece);
    }
    out
}

/// Durações de todas as execuções com o mesmo formato de `hist[k]`, da mais antiga para a mais
/// nova (o histórico guarda da mais nova para a mais antiga).
pub fn timings(hist: &[HistEntry], k: usize) -> Vec<u64> {
    let Some(target) = hist.get(k).map(|h| fingerprint(&h.sql)) else { return vec![] };
    let mut out: Vec<u64> = Vec::new();
    for h in hist[k..].iter().rev().filter(|h| !h.runs.is_empty() && fingerprint(&h.sql) == target) {
        out.extend(&h.runs);
    }
    out
}

/// `▁▃▇`: as últimas `SPARK_POINTS` durações, da menor à maior. Menos de duas dá vazio.
pub fn sparkline(ms: &[u64]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if ms.len() < 2 {
        return String::new();
    }
    let tail = &ms[ms.len().saturating_sub(SPARK_POINTS)..];
    let (lo, hi) = (tail.iter().min().copied().unwrap_or(0), tail.iter().max().copied().unwrap_or(0));
    tail.iter().map(|&v| if hi == lo { BARS[0] } else { BARS[((v - lo) * 7 / (hi - lo)) as usize] }).collect()
}

/// "3,0× mais lenta" / "2,5× mais rápida": a última duração contra a mediana das anteriores
/// (pelo menos duas). Variação menor que 1,5× não diz nada.
pub fn trend(ms: &[u64]) -> Option<String> {
    let (&last, before) = ms.split_last()?;
    if before.len() < 2 {
        return None;
    }
    let mut sorted = before.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    let median = if sorted.len() % 2 == 0 { (sorted[mid - 1] + sorted[mid]) as f64 / 2.0 } else { sorted[mid] as f64 };
    let (last, median) = ((last as f64).max(1.0), median.max(1.0));
    let ratio = last / median;
    let fmt = |r: f64| format!("{r:.1}").replace('.', ",");
    if ratio >= 1.5 {
        Some(format!("{}× mais lenta", fmt(ratio)))
    } else if ratio <= 1.0 / 1.5 {
        Some(format!("{}× mais rápida", fmt(1.0 / ratio)))
    } else {
        None
    }
}

/// "12 ms", "3,4 s", "2 min 5 s".
pub fn duration_label(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms} ms"),
        1000..60_000 => format!("{:.1} s", ms as f64 / 1000.0).replace('.', ","),
        _ => format!("{} min {} s", ms / 60_000, ms % 60_000 / 1000),
    }
}

/// Índices dos itens que combinam com a busca (no SQL, no alias, no banco ou no erro, sem
/// diferenciar caixa), até `SHOWN`. Busca vazia mostra os mais novos; `only_errors` deixa só os
/// que falharam na última execução.
pub fn search(hist: &[HistEntry], query: &str, only_errors: bool) -> Vec<usize> {
    let q = query.to_lowercase();
    let has = |s: &str| s.to_lowercase().contains(&q);
    hist.iter()
        .enumerate()
        .filter(|(_, h)| !only_errors || h.error.is_some())
        .filter(|(_, h)| {
            q.is_empty() || has(&h.sql) || has(&h.alias) || has(&h.db) || h.error.as_deref().is_some_and(has)
        })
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
        HistEntry { sql: sql.into(), alias: "local".into(), db: "demo".into(), t: 1, ..Default::default() }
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
            HistEntry {
                sql: "select 1".into(),
                alias: "local".into(),
                db: "demo".into(),
                t: 1_700_000_000_000,
                ..Default::default()
            }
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
            HistEntry {
                sql: "SELECT * FROM Users".into(),
                alias: "prod".into(),
                db: "x".into(),
                t: 1,
                ..Default::default()
            },
            HistEntry {
                sql: "select 1".into(),
                alias: "local".into(),
                db: "vendas".into(),
                t: 2,
                error: Some("Unknown column 'x'".into()),
                ..Default::default()
            },
        ];
        assert_eq!(search(&h, "users", false), [0]);
        assert_eq!(search(&h, "LOCAL", false), [1]);
        assert_eq!(search(&h, "", false), [0, 1]);
        assert_eq!(search(&h, "vendas", false), [1], "busca no banco");
        assert_eq!(search(&h, "unknown column", false), [1], "busca no erro");
        assert_eq!(search(&h, "", true), [1], "só com erro");
        assert!(search(&h, "users", true).is_empty());
        assert!(search(&h, "nada", false).is_empty());
    }

    #[test]
    fn grava_e_le_duracao_linhas_e_erro() {
        let mut h = vec![entry("select 1")];
        assert!(finish(&mut h, "select 1", Outcome::Ok { ms: 12, rows: Some(3) }));
        assert!(finish(&mut h, "select 1", Outcome::Ok { ms: 20, rows: Some(4) }));
        assert_eq!((h[0].runs.as_slice(), h[0].rows, h[0].last_ms()), (&[12, 20][..], Some(4), Some(20)));
        let mut doc = json!({});
        write_into(&mut doc, &h);
        assert_eq!(doc["hist"][0]["runs"], json!([12, 20]));
        assert_eq!(doc["hist"][0]["rows"], 4);
        assert!(doc["hist"][0].get("err").is_none(), "sem erro, sem a chave");
        assert_eq!(from_doc(&doc), h);

        assert!(finish(&mut h, "select 1", Outcome::Error("\n  Unknown table 'x'\nmais detalhes".into())));
        assert_eq!(h[0].error.as_deref(), Some("Unknown table 'x'"), "só a primeira linha útil");
        assert_eq!((h[0].rows, h[0].runs.len()), (None, 2), "erro não entra no tempo");
        write_into(&mut doc, &h);
        assert_eq!(doc["hist"][0]["err"], "Unknown table 'x'");
        assert_eq!(from_doc(&doc), h);

        assert!(!finish(&mut h, "select 2", Outcome::Ok { ms: 1, rows: None }), "SQL que não está no histórico");
    }

    #[test]
    fn duracoes_sao_limitadas_e_acham_o_mais_novo() {
        let mut h = vec![entry("a"), entry("b"), entry("a")];
        for i in 0..MAX_RUNS as u64 + 5 {
            finish(&mut h, "a", Outcome::Ok { ms: i, rows: None });
        }
        assert_eq!(h[0].runs.len(), MAX_RUNS);
        assert_eq!(h[0].runs[0], 5);
        assert!(h[2].runs.is_empty(), "só o mais novo recebe");
        let long = "x".repeat(MAX_SQL_CHARS + 3);
        push(&mut h, entry(&long));
        assert!(finish(&mut h, &long, Outcome::Ok { ms: 1, rows: None }), "SQL cortado ainda acha o item");
        finish(&mut h, &long, Outcome::Error("é".repeat(MAX_ERR_CHARS + 9)));
        assert_eq!(h[0].error.as_ref().map(|e| e.chars().count()), Some(MAX_ERR_CHARS));
    }

    #[test]
    fn formato_ignora_literais_caixa_e_espacos() {
        assert_eq!(
            fingerprint("SELECT * FROM t WHERE id = 1 AND nome = 'ana' -- x\n;"),
            fingerprint("select *\n  from t where id=42 and nome=\"bia\"")
        );
        assert_ne!(fingerprint("select a from t"), fingerprint("select b from t"));
        assert!(fingerprint("select 1").contains('?'));
    }

    #[test]
    fn tempos_da_mesma_consulta_do_mais_antigo_ao_mais_novo() {
        let with = |sql: &str, runs: &[u64]| HistEntry { runs: runs.to_vec(), ..entry(sql) };
        let h = vec![
            with("select * from t where id = 3", &[90]),
            with("select 1", &[5]),
            with("select * from t where id = 2", &[30, 31]),
            with("select * from t where id = 1", &[10]),
        ];
        assert_eq!(timings(&h, 0), [10, 30, 31, 90]);
        assert_eq!(timings(&h, 2), [10, 30, 31], "só do item para trás");
        assert_eq!(timings(&h, 1), [5]);
        assert!(timings(&h, 9).is_empty());
    }

    #[test]
    fn sparkline_e_tendencia() {
        assert_eq!(sparkline(&[5]), "");
        assert_eq!(sparkline(&[1, 8]), "▁█");
        assert_eq!(sparkline(&[3, 3, 3]), "▁▁▁");
        assert_eq!(sparkline(&(0..30).collect::<Vec<_>>()).chars().count(), SPARK_POINTS);
        assert_eq!(trend(&[10, 10]), None, "precisa de duas anteriores");
        assert_eq!(trend(&[10, 10, 30]).as_deref(), Some("3,0× mais lenta"));
        assert_eq!(trend(&[100, 100, 40]).as_deref(), Some("2,5× mais rápida"));
        assert_eq!(trend(&[10, 12, 13]), None, "variação pequena");
        assert_eq!(trend(&[0, 0, 5]).as_deref(), Some("5,0× mais lenta"), "zero não divide");
    }

    #[test]
    fn rotulo_de_duracao() {
        assert_eq!(duration_label(12), "12 ms");
        assert_eq!(duration_label(3_400), "3,4 s");
        assert_eq!(duration_label(125_000), "2 min 5 s");
    }
}
