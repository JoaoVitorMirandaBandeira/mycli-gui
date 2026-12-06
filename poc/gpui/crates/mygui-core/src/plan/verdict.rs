//! O veredito sobre uma reescrita (custo estimado e tempo real) e os textos que o app mostra.
//! Segue `validate`, `realWin`, `pct` e `fmtMs` da v1.
use super::insight::nf;
use super::model::Plan;
use super::rewrite::top_join;

/// A medição só vale para consulta de leitura (`SELECT`, `WITH`, `TABLE`): `EXPLAIN ANALYZE`
/// executa a instrução.
pub fn is_read_only(sql: &str) -> bool {
    let cmd = crate::sql::sql_command(sql);
    let word: String = cmd
        .trim_start_matches(|c: char| c == '(' || c.is_whitespace())
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    matches!(word.to_ascii_lowercase().as_str(), "select" | "with" | "table")
}

/// O que o `EXPLAIN` da consulta nova diz sobre ela.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// O custo estimado cai pelo menos 5%.
    Better,
    Flat,
}

pub fn verdict(before: f64, after: f64) -> Verdict {
    if after < before * 0.95 { Verdict::Better } else { Verdict::Flat }
}

/// A medição de verdade ganha quando o tempo cai mais de 10%.
pub fn real_win(before_ms: f64, after_ms: f64) -> bool {
    after_ms < before_ms * 0.9
}

/// `−42%` / `+8%`, arredondado para baixo: um ganho de 99,6% aparece como −99%, nunca −100%.
pub fn delta_pct(before: f64, after: f64) -> String {
    let sign = if after <= before { '−' } else { '+' };
    format!("{sign}{}%", nf(((1.0 - after / before).abs() * 100.0).floor()))
}

/// `850 ms` ou `1.25 s` (como a v1).
pub fn fmt_ms(ms: f64) -> String {
    if ms < 1000.0 { format!("{} ms", ms.round()) } else { format!("{} s", crate::num::to_fixed(ms / 1000.0, 2)) }
}

/// A ordem em que a junção de cima lê as tabelas.
pub fn join_order(plan: &Plan) -> Option<Vec<String>> {
    top_join(plan).map(|j| j.children.iter().map(|c| c.title.clone().unwrap_or_default()).collect())
}

/// O servidor respeitou o `JOIN_ORDER`? Versão antiga ou `LEFT JOIN` ignoram o hint, e então a
/// reescrita não é uma alternativa de verdade.
pub fn order_applied(plan: &Plan, expect: &[String]) -> bool {
    join_order(plan).is_some_and(|o| o == expect)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_consulta_de_leitura_pode_ser_medida() {
        for ok in [
            "SELECT 1",
            "  select * from t",
            "(SELECT 1) UNION (SELECT 2)",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "TABLE t",
        ] {
            assert!(is_read_only(ok), "{ok}");
        }
        for no in ["UPDATE t SET a = 1", "DELETE FROM t", "INSERT INTO t VALUES (1)", "REPLACE INTO t VALUES (1)"] {
            assert!(!is_read_only(no), "{no}");
        }
        // comentário na frente não esconde o comando
        assert!(is_read_only("/* x */ SELECT 1"));
        assert!(!is_read_only("/* SELECT */ DELETE FROM t"));
    }

    #[test]
    fn custo_cai_5_por_cento_ou_fica_plano() {
        assert_eq!(verdict(100.0, 94.0), Verdict::Better);
        assert_eq!(verdict(100.0, 95.0), Verdict::Flat);
        assert_eq!(verdict(100.0, 130.0), Verdict::Flat);
    }

    #[test]
    fn tempo_real_precisa_cair_mais_de_10_por_cento() {
        assert!(real_win(100.0, 89.0));
        assert!(!real_win(100.0, 90.0));
    }

    #[test]
    fn percentual_arredonda_para_baixo() {
        assert_eq!(delta_pct(1000.0, 4.0), "−99%");
        assert_eq!(delta_pct(100.0, 108.0), "+8%");
        assert_eq!(delta_pct(100.0, 100.0), "−0%");
    }

    #[test]
    fn milissegundos_e_segundos() {
        assert_eq!(fmt_ms(0.4), "0 ms");
        assert_eq!(fmt_ms(850.2), "850 ms");
        assert_eq!(fmt_ms(1250.0), "1.25 s");
        assert_eq!(fmt_ms(12000.0), "12.00 s");
    }
}
