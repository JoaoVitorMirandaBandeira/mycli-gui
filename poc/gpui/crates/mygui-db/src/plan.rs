//! O que a aba "Plano de execução" pede ao servidor: `EXPLAIN FORMAT=JSON` com a consulta
//! reescrita (`SHOW WARNINGS`) e o EXPLAIN tradicional, e a medição de verdade (`EXPLAIN ANALYZE`).
//! Segue `explain_query` e `measure_query` do `server.py` da v1.
use std::time::Instant;

use mysql::prelude::Queryable;

use crate::{DbError, DbResult, Row, Session};

/// Código do `SHOW WARNINGS` com a consulta como o otimizador a reescreveu.
const NOTE_REWRITTEN: u32 = 1003;

/// Abaixo disso a medição roda duas vezes e fica com o menor tempo (tira o efeito do cache frio).
const REPEAT_BELOW_MS: f64 = 2000.0;

/// Um aviso do `SHOW WARNINGS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub level: String,
    pub code: u32,
    pub message: String,
}

/// O servidor que respondeu: `MySQL` ou `MariaDB` e a versão (`8.4.0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub flavor: String,
    pub version: String,
}

impl ServerInfo {
    pub fn is_mariadb(&self) -> bool {
        self.flavor == "MariaDB"
    }

    /// `maior.menor.patch`; o que faltar vira 0.
    pub fn numbers(&self) -> [u32; 3] {
        let mut out = [0; 3];
        for (slot, n) in out.iter_mut().zip(self.version.split('.')) {
            *slot = n.parse().unwrap_or(0);
        }
        out
    }

    /// O MySQL 8.3+ pode devolver o JSON v2 (o padrão no 9.5); o diagrama lê o v1.
    fn needs_json_v1(&self) -> bool {
        !self.is_mariadb() && self.numbers() >= [8, 3, 0]
    }

    /// `EXPLAIN ANALYZE` (MySQL 8.0.18+) ou `ANALYZE FORMAT=JSON` (MariaDB 10.1+).
    pub fn can_measure(&self) -> bool {
        if self.is_mariadb() { self.numbers() >= [10, 1, 0] } else { self.numbers() >= [8, 0, 18] }
    }

    fn explain_traditional(&self) -> &'static str {
        // `explain_format` (8.0.32+) pode mudar o formato padrão do EXPLAIN simples
        if self.is_mariadb() { "EXPLAIN" } else { "EXPLAIN FORMAT=TRADITIONAL" }
    }
}

/// O EXPLAIN tradicional (a visão Tabela): colunas e linhas já como texto.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tabular {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
}

/// Tudo o que o servidor diz sobre o plano de uma instrução, sem executá-la.
#[derive(Debug, Clone)]
pub struct PlanReport {
    /// A instrução que foi explicada (sem `EXPLAIN` na frente).
    pub sql: String,
    pub plan: serde_json::Value,
    /// A consulta como o otimizador a entendeu (`SHOW WARNINGS`, código 1003).
    pub rewritten: Option<String>,
    /// Os demais avisos (p.ex. o 1739 de comparação com conversão).
    pub notes: Vec<Warning>,
    pub tabular: Tabular,
    pub server: ServerInfo,
    /// Quanto o servidor levou para explicar (o `ms` da v1).
    pub ms: u64,
}

/// O tempo real de uma consulta de leitura.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measure {
    pub ms: f64,
    /// Linhas que a consulta devolveria (só o `EXPLAIN ANALYZE` do MySQL informa).
    pub rows: Option<f64>,
    /// O tempo veio do servidor (senão é o relógio daqui, que inclui a rede).
    pub server_ms: bool,
}

/// `Some(consulta reescrita)` e os outros avisos, separados pelo código 1003.
fn split_warnings(all: Vec<Warning>) -> (Option<String>, Vec<Warning>) {
    let rewritten = all.iter().find(|w| w.code == NOTE_REWRITTEN).map(|w| w.message.clone());
    (rewritten, all.into_iter().filter(|w| w.code != NOTE_REWRITTEN).collect())
}

/// Raiz do `EXPLAIN ANALYZE` do MySQL: `actual time=0.05..12.3 rows=5 loops=2` → (ms total, linhas).
pub(crate) fn parse_analyze_root(text: &str) -> Option<(f64, f64)> {
    let rest = &text[text.find("actual time=")? + "actual time=".len()..];
    let (_, rest) = rest.split_once("..")?;
    let num = |s: &str| -> Option<(f64, usize)> {
        let end = s.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | 'e' | '+' | '-'))).unwrap_or(s.len());
        Some((s[..end].parse().ok()?, end))
    };
    let (end_ms, _) = num(rest)?;
    let rest = &rest[rest.find("rows=")? + "rows=".len()..];
    let (rows, _) = num(rest)?;
    let rest = &rest[rest.find("loops=")? + "loops=".len()..];
    let (loops, _) = num(rest)?;
    Some((end_ms * loops, rows * loops))
}

/// `r_total_time_ms` do `ANALYZE FORMAT=JSON` do MariaDB.
pub(crate) fn parse_mariadb_analyze(text: &str) -> Option<f64> {
    serde_json::from_str::<serde_json::Value>(text).ok()?.get("query_block")?.get("r_total_time_ms")?.as_f64()
}

fn measure_from(server: &ServerInfo, out: &str, wall_ms: f64) -> Measure {
    let (ms, rows) = if server.is_mariadb() {
        (parse_mariadb_analyze(out), None)
    } else {
        match parse_analyze_root(out) {
            Some((ms, rows)) => (Some(ms), Some(rows)),
            None => (None, None),
        }
    };
    Measure { ms: ms.unwrap_or(wall_ms), rows, server_ms: ms.is_some() }
}

impl Session {
    /// O sabor e a versão de verdade (`VERSION()`); o handshake do MariaDB diz `5.5.5`.
    pub fn server_info(&mut self) -> DbResult<ServerInfo> {
        self.read_server_label()?;
        let label = self.server_label();
        let (flavor, version) = label.split_once(' ').unwrap_or((label, ""));
        Ok(ServerInfo { flavor: flavor.to_string(), version: version.to_string() })
    }

    /// Coloca o JSON do EXPLAIN no formato 1 e devolve o valor a restaurar (`None`: já era 1,
    /// ou o servidor não tem a variável).
    fn force_json_v1(&mut self) -> Option<u32> {
        let conn = self.conn().ok()?;
        let cur: Option<String> =
            conn.query_first("SELECT CAST(@@SESSION.explain_json_format_version AS CHAR)").ok().flatten();
        let old: u32 = cur?.trim().parse().ok().filter(|v| *v != 1)?;
        conn.query_drop("SET @@SESSION.explain_json_format_version = 1").ok()?;
        Some(old)
    }

    fn json_and_warnings(&mut self, target: &str) -> DbResult<(serde_json::Value, Vec<Warning>)> {
        let json: Option<String> = self.conn()?.query_first(format!("EXPLAIN FORMAT=JSON {target}"))?;
        let plan = serde_json::from_str(&json.ok_or(DbError::EmptyPlan)?)?;
        // tem de vir logo depois do EXPLAIN: qualquer outra instrução limpa os avisos
        let rows: Vec<(String, u32, String)> = self.conn()?.query("SHOW WARNINGS")?;
        let warnings = rows.into_iter().map(|(level, code, message)| Warning { level, code, message }).collect();
        Ok((plan, warnings))
    }

    /// `EXPLAIN FORMAT=JSON` da instrução, sem executá-la, com a consulta reescrita pelo otimizador
    /// e o EXPLAIN tradicional. Roda na sessão da aba: enxerga o mesmo banco e as mesmas variáveis.
    pub fn explain(&mut self, sql: &str) -> DbResult<PlanReport> {
        let start = Instant::now();
        let nbe = self.conn()?.no_backslash_escape();
        let target = mygui_core::sql::explain_target_with_mode(sql, nbe).map_err(|e| DbError::Explain(e.0))?;
        let server = self.server_info()?;
        let restore = if server.needs_json_v1() { self.force_json_v1() } else { None };
        let got = self.json_and_warnings(&target);
        if let Some(old) = restore {
            // a sessão é da aba: se o servidor recusar, o resultado do EXPLAIN vale mesmo assim
            _ = self.conn()?.query_drop(format!("SET @@SESSION.explain_json_format_version = {old}"));
        }
        let (plan, warnings) = got?;
        let (rewritten, notes) = split_warnings(warnings);
        let tabular = {
            let sets = self.query(&format!("{} {target}", server.explain_traditional()), usize::MAX)?;
            sets.into_iter().next().map(|s| Tabular { columns: s.columns, rows: s.rows }).unwrap_or_default()
        };
        Ok(PlanReport { sql: target, plan, rewritten, notes, tabular, server, ms: start.elapsed().as_millis() as u64 })
    }

    /// Tempo real de uma consulta de leitura (`EXPLAIN ANALYZE` no MySQL 8.0.18+, `ANALYZE
    /// FORMAT=JSON` no MariaDB 10.1+). EXECUTA a consulta, mas não traz as linhas. Abaixo de 2 s
    /// roda duas vezes e fica com o menor tempo. `cancelled` é perguntado entre as duas.
    pub fn measure_query(&mut self, sql: &str, cancelled: &dyn Fn() -> bool) -> DbResult<Measure> {
        let nbe = self.conn()?.no_backslash_escape();
        let target = mygui_core::sql::explain_target_with_mode(sql, nbe).map_err(|e| DbError::Explain(e.0))?;
        if !mygui_core::plan::is_read_only(&target) {
            return Err(DbError::Explain("Medir só está disponível para consultas de leitura (SELECT).".into()));
        }
        let server = self.server_info()?;
        if !server.can_measure() {
            return Err(DbError::Explain(
                "Medir exige MySQL 8.0.18+ (EXPLAIN ANALYZE) ou MariaDB 10.1+ (ANALYZE).".into(),
            ));
        }
        let prefix = if server.is_mariadb() { "ANALYZE FORMAT=JSON" } else { "EXPLAIN ANALYZE" };
        let mut run = || -> DbResult<Measure> {
            let start = Instant::now();
            let out: Option<String> = self.conn()?.query_first(format!("{prefix} {target}"))?;
            Ok(measure_from(&server, &out.unwrap_or_default(), start.elapsed().as_secs_f64() * 1000.0))
        };
        let first = run()?;
        if first.ms >= REPEAT_BELOW_MS || cancelled() {
            return Ok(first);
        }
        let second = run()?;
        Ok(if second.ms < first.ms { second } else { first })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(code: u32, message: &str) -> Warning {
        Warning { level: "Note".into(), code, message: message.into() }
    }

    fn server(flavor: &str, version: &str) -> ServerInfo {
        ServerInfo { flavor: flavor.into(), version: version.into() }
    }

    #[test]
    fn separa_a_consulta_reescrita_dos_outros_avisos() {
        let (rw, rest) = split_warnings(vec![w(1739, "Cannot use ref access"), w(1003, "/* select#1 */ select 1")]);
        assert_eq!(rw.as_deref(), Some("/* select#1 */ select 1"));
        assert_eq!(rest, vec![w(1739, "Cannot use ref access")]);
        let (rw, rest) = split_warnings(vec![]);
        assert!(rw.is_none() && rest.is_empty());
    }

    #[test]
    fn le_a_raiz_do_explain_analyze_do_mysql() {
        let out = "-> Nested loop inner join  (cost=1.2 rows=5) (actual time=0.05..12.5 rows=5 loops=2)\n    -> Table scan on a  (actual time=0.01..0.02 rows=3 loops=1)";
        assert_eq!(parse_analyze_root(out), Some((25.0, 10.0)));
        assert_eq!(parse_analyze_root("-> Rows fetched before execution  (cost=0..0 rows=1)"), None);
        assert_eq!(parse_analyze_root("(actual time=1.5e-3..2.5e-3 rows=1 loops=1)"), Some((2.5e-3, 1.0)));
    }

    #[test]
    fn le_o_tempo_do_analyze_do_mariadb() {
        assert_eq!(parse_mariadb_analyze(r#"{"query_block":{"r_total_time_ms":3.25}}"#), Some(3.25));
        assert_eq!(parse_mariadb_analyze(r#"{"query_block":{}}"#), None);
        assert_eq!(parse_mariadb_analyze("não é json"), None);
    }

    #[test]
    fn sem_tempo_do_servidor_vale_o_relogio() {
        let m = measure_from(&server("MySQL", "8.4.0"), "-> Rows fetched before execution", 7.0);
        assert_eq!(m, Measure { ms: 7.0, rows: None, server_ms: false });
        let m = measure_from(&server("MariaDB", "10.11.6"), r#"{"query_block":{"r_total_time_ms":2}}"#, 7.0);
        assert_eq!(m, Measure { ms: 2.0, rows: None, server_ms: true });
        let m = measure_from(&server("MySQL", "8.4.0"), "(actual time=0.1..4.0 rows=3 loops=1)", 9.0);
        assert_eq!(m, Measure { ms: 4.0, rows: Some(3.0), server_ms: true });
    }

    #[test]
    fn versao_decide_json_v1_e_medicao() {
        assert!(server("MySQL", "8.3.0").needs_json_v1());
        assert!(server("MySQL", "9.5.0").needs_json_v1());
        assert!(!server("MySQL", "8.0.36").needs_json_v1());
        assert!(!server("MariaDB", "11.4.2").needs_json_v1());
        assert!(server("MySQL", "8.0.18").can_measure());
        assert!(!server("MySQL", "8.0.17").can_measure());
        assert!(!server("MySQL", "5.7.44").can_measure());
        assert!(server("MariaDB", "10.1.0").can_measure());
        assert!(!server("MariaDB", "5.5.60").can_measure());
        assert_eq!(server("MariaDB", "10.11").numbers(), [10, 11, 0]);
    }
}
