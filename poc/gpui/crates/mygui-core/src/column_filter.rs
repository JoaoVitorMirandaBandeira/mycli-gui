//! Filtros por coluna no cabeçalho da grade (#33): operadores `=`, `≠`, contém, começa com,
//! `IS NULL`, `IS NOT NULL` e intervalo, com avaliação local e geração de SQL para reexecutar ou
//! aplicar no editor.
use std::cmp::Ordering;

use crate::sort::{cmp_cells, number};
use crate::value_filter::ValueFilter;

/// Operador de filtro de uma coluna.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterOp {
    #[default]
    Eq,
    Ne,
    Contains,
    StartsWith,
    IsNull,
    IsNotNull,
    Between,
}

impl FilterOp {
    pub const ALL: [Self; 7] =
        [Self::Eq, Self::Ne, Self::Contains, Self::StartsWith, Self::IsNull, Self::IsNotNull, Self::Between];

    pub fn label(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Ne => "≠",
            Self::Contains => "contém",
            Self::StartsWith => "começa com",
            Self::IsNull => "IS NULL",
            Self::IsNotNull => "IS NOT NULL",
            Self::Between => "intervalo",
        }
    }

    pub fn needs_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::IsNotNull)
    }

    pub fn needs_end_value(self) -> bool {
        matches!(self, Self::Between)
    }
}

/// Filtro ativo em uma coluna do resultado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnFilter {
    pub col: usize,
    pub op: FilterOp,
    pub value: String,
    pub value_end: String,
}

impl ColumnFilter {
    /// O filtro tem efeito (ou falta valor para aplicar)?
    pub fn is_active(&self) -> bool {
        match self.op {
            FilterOp::IsNull | FilterOp::IsNotNull | FilterOp::Eq | FilterOp::Ne => true,
            FilterOp::Contains | FilterOp::StartsWith => !self.value.is_empty(),
            FilterOp::Between => !self.value.is_empty() || !self.value_end.is_empty(),
        }
    }

    /// A linha com `cell` nesta coluna continua visível?
    pub fn keeps(&self, cell: Option<&str>) -> bool {
        match self.op {
            FilterOp::IsNull => cell.is_none(),
            FilterOp::IsNotNull => cell.is_some(),
            FilterOp::Eq => cell.is_some_and(|c| cells_equal(c, &self.value)),
            FilterOp::Ne => cell.is_none_or(|c| !cells_equal(c, &self.value)),
            FilterOp::Contains => {
                let needle = self.value.to_lowercase();
                cell.is_some_and(|c| c.to_lowercase().contains(&needle))
            }
            FilterOp::StartsWith => {
                let needle = self.value.to_lowercase();
                cell.is_some_and(|c| c.to_lowercase().starts_with(&needle))
            }
            FilterOp::Between => {
                let Some(c) = cell else { return false };
                let after_start =
                    self.value.is_empty() || cmp_cells(Some(c), Some(self.value.as_str())) != Ordering::Less;
                let before_end =
                    self.value_end.is_empty() || cmp_cells(Some(c), Some(self.value_end.as_str())) != Ordering::Greater;
                after_start && before_end
            }
        }
    }

    /// Condição SQL equivalente para `WHERE`.
    pub fn to_sql(&self, column: &str, numeric: bool) -> Option<String> {
        let col = ident(column);
        match self.op {
            FilterOp::IsNull => Some(format!("{col} IS NULL")),
            FilterOp::IsNotNull => Some(format!("{col} IS NOT NULL")),
            FilterOp::Eq => Some(format!("{col} = {}", literal(&self.value, numeric))),
            FilterOp::Ne => Some(format!("({col} <> {} OR {col} IS NULL)", literal(&self.value, numeric))),
            FilterOp::Contains => {
                if self.value.is_empty() {
                    return None;
                }
                let pat = format!("%{}%", escape_like(&self.value));
                Some(format!("{col} LIKE {} ESCAPE '!'", quote_sql(&pat)))
            }
            FilterOp::StartsWith => {
                if self.value.is_empty() {
                    return None;
                }
                let pat = format!("{}%", escape_like(&self.value));
                Some(format!("{col} LIKE {} ESCAPE '!'", quote_sql(&pat)))
            }
            FilterOp::Between => match (self.value.is_empty(), self.value_end.is_empty()) {
                (true, true) => None,
                (false, false) => Some(format!(
                    "{col} BETWEEN {} AND {}",
                    literal(&self.value, numeric),
                    literal(&self.value_end, numeric)
                )),
                (false, true) => Some(format!("{col} >= {}", literal(&self.value, numeric))),
                (true, false) => Some(format!("{col} <= {}", literal(&self.value_end, numeric))),
            },
        }
    }

    /// Rótulo curto para exibir no chip da grade.
    pub fn badge(&self, column: &str) -> String {
        let col = short(column, 20);
        match self.op {
            FilterOp::IsNull => format!("`{col}` IS NULL"),
            FilterOp::IsNotNull => format!("`{col}` IS NOT NULL"),
            FilterOp::Eq => format!("`{col}` = '{}'", short(&self.value, 18)),
            FilterOp::Ne => format!("`{col}` ≠ '{}'", short(&self.value, 18)),
            FilterOp::Contains => format!("`{col}` contém '{}'", short(&self.value, 18)),
            FilterOp::StartsWith => format!("`{col}` começa '{}'", short(&self.value, 18)),
            FilterOp::Between => match (self.value.is_empty(), self.value_end.is_empty()) {
                (false, false) => format!("`{col}` ∈ [{}, {}]", short(&self.value, 12), short(&self.value_end, 12)),
                (false, true) => format!("`{col}` ≥ {}", short(&self.value, 18)),
                (true, false) => format!("`{col}` ≤ {}", short(&self.value_end, 18)),
                (true, true) => format!("`{col}` intervalo"),
            },
        }
    }
}

/// Condição SQL equivalente a um [`ValueFilter`] (para reexecutar no servidor ou aplicar ao SQL).
pub fn value_filter_to_sql(filter: &ValueFilter, column: &str, numeric: bool) -> String {
    let col = ident(column);
    match (&filter.value, filter.exclude) {
        (None, false) => format!("{col} IS NULL"),
        (None, true) => format!("{col} IS NOT NULL"),
        (Some(v), false) => format!("{col} = {}", literal(v, numeric)),
        (Some(v), true) => format!("({col} <> {} OR {col} IS NULL)", literal(v, numeric)),
    }
}

/// Insere ou substitui o filtro da coluna `filter.col`.
pub fn upsert(filters: &mut Vec<ColumnFilter>, filter: ColumnFilter) {
    if let Some(existing) = filters.iter_mut().find(|f| f.col == filter.col) {
        *existing = filter;
    } else {
        filters.push(filter);
    }
}

/// Remove o filtro da coluna `col`.
pub fn remove(filters: &mut Vec<ColumnFilter>, col: usize) {
    filters.retain(|f| f.col != col);
}

fn cells_equal(a: &str, b: &str) -> bool {
    match (number(a), number(b)) {
        (Some(na), Some(nb)) => na == nb,
        _ => a.to_lowercase() == b.to_lowercase(),
    }
}

pub(crate) fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn literal(v: &str, numeric: bool) -> String {
    if numeric && number(v).is_some() { v.to_string() } else { quote_sql(v) }
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(ch);
    }
    out
}

/// Literal SQL seguro em qualquer `sql_mode` (sem barra invertida nem byte nulo cru).
pub(crate) fn quote_sql(v: &str) -> String {
    if !v.contains(['\\', '\0']) {
        return format!("'{}'", v.replace('\'', "''"));
    }
    let mut parts: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut codes: Vec<&'static str> = Vec::new();
    let flush_text = |text: &mut String, parts: &mut Vec<String>| {
        if !text.is_empty() {
            parts.push(format!("'{}'", text.replace('\'', "''")));
            text.clear();
        }
    };
    let flush_codes = |codes: &mut Vec<&'static str>, parts: &mut Vec<String>| {
        if !codes.is_empty() {
            parts.push(format!("CHAR({} USING ascii)", codes.join(", ")));
            codes.clear();
        }
    };
    for ch in v.chars() {
        match ch {
            '\\' => {
                flush_text(&mut text, &mut parts);
                codes.push("92");
            }
            '\0' => {
                flush_text(&mut text, &mut parts);
                codes.push("0");
            }
            _ => {
                flush_codes(&mut codes, &mut parts);
                text.push(ch);
            }
        }
    }
    flush_text(&mut text, &mut parts);
    flush_codes(&mut codes, &mut parts);
    if parts.len() == 1 { parts.pop().unwrap_or_else(|| "''".into()) } else { format!("CONCAT({})", parts.join(", ")) }
}

fn short(s: &str, max_chars: usize) -> String {
    let flat = s.replace("\r\n", "⏎").replace(['\n', '\r'], "⏎");
    if flat.chars().count() > max_chars {
        let mut out: String = flat.chars().take(max_chars).collect();
        out.push('…');
        out
    } else {
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cf(op: FilterOp, value: &str, value_end: &str) -> ColumnFilter {
        ColumnFilter { col: 0, op, value: value.into(), value_end: value_end.into() }
    }

    #[test]
    fn operadores_locais_cobrem_texto_numero_e_null() {
        assert!(cf(FilterOp::Eq, "sp", "").keeps(Some("SP")));
        assert!(cf(FilterOp::Eq, "10.0", "").keeps(Some("10")));
        assert!(!cf(FilterOp::Eq, "sp", "").keeps(None));

        assert!(cf(FilterOp::Ne, "sp", "").keeps(Some("RJ")));
        assert!(!cf(FilterOp::Ne, "sp", "").keeps(Some("SP")));
        assert!(cf(FilterOp::Ne, "sp", "").keeps(None));

        assert!(cf(FilterOp::Contains, "bra", "").keeps(Some("Brasília")));
        assert!(!cf(FilterOp::Contains, "sil", "").keeps(None));

        assert!(cf(FilterOp::StartsWith, "ana", "").keeps(Some("Ana Paula")));
        assert!(!cf(FilterOp::StartsWith, "paula", "").keeps(Some("Ana Paula")));

        assert!(cf(FilterOp::IsNull, "", "").keeps(None));
        assert!(!cf(FilterOp::IsNull, "", "").keeps(Some("")));

        assert!(cf(FilterOp::IsNotNull, "", "").keeps(Some("")));
        assert!(!cf(FilterOp::IsNotNull, "", "").keeps(None));

        let range = cf(FilterOp::Between, "10", "50");
        assert!(range.keeps(Some("10")));
        assert!(range.keeps(Some("25.5")));
        assert!(range.keeps(Some("50")));
        assert!(!range.keeps(Some("9")));
        assert!(!range.keeps(Some("51")));
        assert!(!range.keeps(None));

        assert!(cf(FilterOp::Between, "10", "").keeps(Some("100")));
        assert!(!cf(FilterOp::Between, "10", "").keeps(Some("5")));
        assert!(cf(FilterOp::Between, "", "50").keeps(Some("5")));
        assert!(!cf(FilterOp::Between, "", "50").keeps(Some("51")));
    }

    #[test]
    fn gera_sql_seguro_para_todos_os_operadores() {
        assert_eq!(cf(FilterOp::Eq, "42", "").to_sql("id", true).as_deref(), Some("`id` = 42"));
        assert_eq!(cf(FilterOp::Eq, "O'Neil", "").to_sql("nome", false).as_deref(), Some("`nome` = 'O''Neil'"));
        assert_eq!(cf(FilterOp::Ne, "SP", "").to_sql("uf", false).as_deref(), Some("(`uf` <> 'SP' OR `uf` IS NULL)"));
        assert_eq!(
            cf(FilterOp::Contains, "100%_a!", "").to_sql("obs", false).as_deref(),
            Some("`obs` LIKE '%100!%!_a!!%' ESCAPE '!'")
        );
        assert_eq!(
            cf(FilterOp::StartsWith, "A_1", "").to_sql("cod", false).as_deref(),
            Some("`cod` LIKE 'A!_1%' ESCAPE '!'")
        );
        assert_eq!(cf(FilterOp::IsNull, "", "").to_sql("x", false).as_deref(), Some("`x` IS NULL"));
        assert_eq!(cf(FilterOp::IsNotNull, "", "").to_sql("x", false).as_deref(), Some("`x` IS NOT NULL"));
        assert_eq!(cf(FilterOp::Between, "10", "50").to_sql("v", true).as_deref(), Some("`v` BETWEEN 10 AND 50"));
        assert_eq!(cf(FilterOp::Between, "10", "").to_sql("v", true).as_deref(), Some("`v` >= 10"));
        assert_eq!(cf(FilterOp::Between, "", "50").to_sql("v", true).as_deref(), Some("`v` <= 50"));
        assert_eq!(cf(FilterOp::Between, "", "").to_sql("v", true), None);
    }

    #[test]
    fn value_filter_para_sql_trata_null_e_exclusao() {
        let eq = ValueFilter { col: 0, value: Some("ativo".into()), exclude: false };
        let ne = ValueFilter { col: 0, value: Some("ativo".into()), exclude: true };
        let is_null = ValueFilter { col: 0, value: None, exclude: false };
        let not_null = ValueFilter { col: 0, value: None, exclude: true };
        assert_eq!(value_filter_to_sql(&eq, "status", false), "`status` = 'ativo'");
        assert_eq!(value_filter_to_sql(&ne, "status", false), "(`status` <> 'ativo' OR `status` IS NULL)");
        assert_eq!(value_filter_to_sql(&is_null, "status", false), "`status` IS NULL");
        assert_eq!(value_filter_to_sql(&not_null, "status", false), "`status` IS NOT NULL");
    }

    #[test]
    fn upsert_e_remove_mantem_um_filtro_por_coluna() {
        let mut v = Vec::new();
        upsert(&mut v, cf(FilterOp::Eq, "a", ""));
        upsert(&mut v, cf(FilterOp::Contains, "b", ""));
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].op, FilterOp::Contains);
        upsert(&mut v, ColumnFilter { col: 2, op: FilterOp::IsNull, value: String::new(), value_end: String::new() });
        assert_eq!(v.len(), 2);
        remove(&mut v, 0);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].col, 2);
    }
}
