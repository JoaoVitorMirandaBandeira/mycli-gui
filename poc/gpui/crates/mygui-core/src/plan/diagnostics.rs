//! O que a faixa de diagnósticos mostra: os diagnósticos do plano mais os conselhos do texto da
//! consulta, com o ajuste do aviso 1739 e sem sugestão repetida. Segue `model()` e `convFix()` da v1.
use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use super::insight::{Aliases, Insight, clean_cond, insights, sort_insights};
use super::model::Plan;
use super::rewrite::{Note, advice};

/// Colunas citadas nos avisos 1739 (`... on field 'nome' ...`).
fn conversion_fields(notes: &[Note]) -> Vec<String> {
    static FIELD: OnceLock<Regex> = OnceLock::new();
    let re = FIELD.get_or_init(|| Regex::new(r"on field '([^']+)'").expect("regex"));
    notes.iter().filter(|n| n.code == 1739).filter_map(|n| re.captures(&n.message).map(|m| m[1].to_string())).collect()
}

/// `[(,\s]coluna\b` no SQL da sugestão, sem diferença de caixa.
fn mentions(sql: &str, column: &str) -> bool {
    Regex::new(&format!(r"(?i)[(,\s]{}\b", regex::escape(column))).is_ok_and(|re| re.is_match(sql))
}

/// Coluna de texto comparada com número (aviso 1739): o índice já existe, o problema é o tipo do
/// valor. Tira as sugestões de criar índice ou histograma nela e aponta para a aba Sugestões.
pub fn conv_fix(list: Vec<Insight>, notes: &[Note]) -> Vec<Insight> {
    let fields = conversion_fields(notes);
    if fields.is_empty() {
        return list;
    }
    let on_field = |sql: &str| fields.iter().any(|c| mentions(sql, c));
    list.into_iter()
        .filter(|i| !i.fix.as_ref().is_some_and(|f| f.sql.contains("HISTOGRAM ON") && on_field(&f.sql)))
        .map(|mut i| {
            if i.fix.as_ref().is_some_and(|f| f.sql.starts_with("CREATE INDEX") && on_field(&f.sql)) {
                i.fix = None;
                i.text += &format!(
                    " Já existe índice em {}, mas o valor comparado é número e o MySQL não consegue usá-lo: veja a aba Sugestões.",
                    fields.join(", ")
                );
            }
            i
        })
        .collect()
}

/// Diagnósticos do plano e conselhos da consulta, ordenados por gravidade; a mesma sugestão de
/// SQL aparece uma vez só (nos demais diagnósticos o texto fica, sem a sugestão).
pub fn diagnostics(sql: &str, plan: &Plan, aliases: &Aliases, notes: &[Note]) -> Vec<Insight> {
    let mut all = insights(plan, aliases);
    all.extend(advice(sql, plan, aliases));
    sort_insights(&mut all);
    let mut seen = HashSet::new();
    conv_fix(all, notes)
        .into_iter()
        .map(|mut i| {
            if i.fix.as_ref().is_some_and(|f| !seen.insert(f.sql.clone())) {
                i.fix = None;
            }
            i
        })
        .collect()
}

/// A consulta reescrita do `SHOW WARNINGS` pronta para mostrar: sem os `/* select#1 */`, sem o
/// nome do banco repetido na frente de cada tabela e formatada.
pub fn rewritten_for_display(raw: &str, db: Option<&str>) -> String {
    static MARK: OnceLock<Regex> = OnceLock::new();
    let mark = MARK.get_or_init(|| Regex::new(r"/\* select#\d+ \*/\s*").expect("regex"));
    let mut sql = mark.replace_all(raw, "").into_owned();
    if let Some(db) = db.filter(|d| !d.is_empty()) {
        sql = sql.replace(&format!("`{}`.", db.replace('`', "``")), "");
    }
    crate::sql::format_sql(&clean_cond(&sql))
}

/// Onde `tabela` (com o `alias`, se houver) aparece no SQL, como o duplo clique no nó da v1:
/// o nome inteiro, com ou sem crases, seguido do apelido (com ou sem `AS`).
pub fn locate_table(sql: &str, table: &str, alias: Option<&str>) -> Option<Range<usize>> {
    let quoted = |s: &str| format!(r"`?\b{}\b`?", regex::escape(s));
    let mut pattern = format!("(?i){}", quoted(table));
    if let Some(a) = alias.filter(|a| !a.is_empty()) {
        pattern += &format!(r"(?:\s+(?:as\s+)?{})?", quoted(a));
    }
    let m = Regex::new(&pattern).ok()?.find(sql)?;
    Some(m.range())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Fix, Severity};

    fn ins(title: &str, fix: Option<&str>) -> Insight {
        Insight {
            sev: Severity::Medium,
            node: 0,
            title: title.into(),
            text: "texto.".into(),
            fix: fix.map(|sql| Fix { sql: sql.into(), why: "porque".into() }),
            pct: 0.5,
        }
    }

    fn note(code: i64, message: &str) -> Note {
        Note { level: "Warning".into(), code, message: message.into() }
    }

    #[test]
    fn aviso_1739_troca_o_indice_pelo_conselho_de_tipo() {
        let notes =
            [note(1739, "Cannot use ref access on index 'ix' due to type or collation conversion on field 'cpf'")];
        let list = vec![
            ins("a", Some("CREATE INDEX ix ON t (cpf)")),
            ins("b", Some("ANALYZE TABLE t UPDATE HISTOGRAM ON cpf WITH 100 BUCKETS")),
            ins("c", Some("CREATE INDEX iy ON t (nome)")),
        ];
        let out = conv_fix(list, &notes);
        assert_eq!(out.len(), 2, "o histograma da coluna sai");
        assert!(out[0].fix.is_none());
        assert!(out[0].text.contains("Já existe índice em cpf"));
        assert!(out[1].fix.is_some(), "outra coluna não muda");
    }

    #[test]
    fn sem_aviso_1739_nada_muda() {
        let out = conv_fix(vec![ins("a", Some("CREATE INDEX ix ON t (cpf)"))], &[note(1003, "select 1")]);
        assert!(out[0].fix.is_some() && out[0].text == "texto.");
    }

    #[test]
    fn consulta_reescrita_sem_ruido() {
        let raw = "/* select#1 */ select `app`.`t`.`id` AS `id` from `app`.`t` where (`app`.`t`.`id` = 1)";
        let out = rewritten_for_display(raw, Some("app"));
        assert!(!out.contains("select#1") && !out.contains("`app`."), "{out}");
        assert!(out.to_lowercase().contains("from"));
    }

    #[test]
    fn acha_a_tabela_e_o_apelido_no_texto() {
        let sql = "SELECT * FROM `pedidos` AS p JOIN clientes c ON c.id = p.cliente";
        let r = locate_table(sql, "pedidos", Some("p")).unwrap();
        assert_eq!(&sql[r], "`pedidos` AS p");
        let r = locate_table(sql, "clientes", Some("c")).unwrap();
        assert_eq!(&sql[r], "clientes c");
        let r = locate_table(sql, "clientes", None).unwrap();
        assert_eq!(&sql[r], "clientes");
        assert!(locate_table(sql, "produtos", None).is_none());
        // o nome inteiro: `ped` não casa dentro de `pedidos`
        assert!(locate_table(sql, "ped", None).is_none());
    }
}
