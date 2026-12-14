//! Seleção retangular de células e resumo estatístico na barra de status (#33), como no Excel:
//! contagem, distintos, soma, média, mínimo e máximo.
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ops::RangeInclusive;

use crate::sort::{cmp_cells, number};

/// Retângulo de células selecionadas na grade (`(data_row, vis_col)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionRange {
    pub anchor: (usize, usize),
    pub end: (usize, usize),
}

impl SelectionRange {
    pub fn bounds(&self) -> (RangeInclusive<usize>, RangeInclusive<usize>) {
        let r0 = self.anchor.0.min(self.end.0);
        let r1 = self.anchor.0.max(self.end.0);
        let c0 = self.anchor.1.min(self.end.1);
        let c1 = self.anchor.1.max(self.end.1);
        (r0..=r1, c0..=c1)
    }

    pub fn contains(&self, row: usize, col: usize) -> bool {
        let (rows, cols) = self.bounds();
        rows.contains(&row) && cols.contains(&col)
    }

    pub fn cell_count(&self) -> usize {
        let (rows, cols) = self.bounds();
        (rows.end() - rows.start() + 1) * (cols.end() - cols.start() + 1)
    }
}

/// Resumo agregado da seleção atual.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionSummary {
    pub cells: usize,
    pub non_null: usize,
    pub distinct: usize,
    pub numeric_count: usize,
    pub sum: Option<f64>,
    pub avg: Option<f64>,
    pub min: Option<String>,
    pub max: Option<String>,
}

/// Calcula o resumo para um iterador de valores de células (`None` = NULL).
pub fn summarize<'a>(cells: impl IntoIterator<Item = Option<&'a str>>) -> SelectionSummary {
    let mut total = 0usize;
    let mut non_null = 0usize;
    let mut distinct_set: HashSet<&'a str> = HashSet::new();
    let mut numeric_count = 0usize;
    let mut sum = 0.0f64;
    let mut min: Option<&'a str> = None;
    let mut max: Option<&'a str> = None;

    for cell in cells {
        total += 1;
        let Some(val) = cell else { continue };
        non_null += 1;
        distinct_set.insert(val);
        if let Some(n) = number(val) {
            sum += n;
            numeric_count += 1;
        }
        if min.is_none_or(|m| cmp_cells(Some(val), Some(m)) == Ordering::Less) {
            min = Some(val);
        }
        if max.is_none_or(|m| cmp_cells(Some(val), Some(m)) == Ordering::Greater) {
            max = Some(val);
        }
    }

    let (sum, avg) = if numeric_count > 0 { (Some(sum), Some(sum / numeric_count as f64)) } else { (None, None) };

    SelectionSummary {
        cells: total,
        non_null,
        distinct: distinct_set.len(),
        numeric_count,
        sum,
        avg,
        min: min.map(str::to_string),
        max: max.map(str::to_string),
    }
}

impl SelectionSummary {
    /// Texto pronto para a barra de status; devolve `None` quando há menos de 2 células.
    pub fn format(&self) -> Option<String> {
        if self.cells < 2 {
            return None;
        }
        let mut parts = vec![format!("{} células", self.cells)];
        let nulls = self.cells - self.non_null;
        if nulls > 0 {
            parts.push(format!("{nulls} NULL"));
        }
        parts.push(format!("{} distintos", self.distinct));
        if let (Some(sum), Some(avg)) = (self.sum, self.avg) {
            parts.push(format!("Soma: {}", format_num(sum)));
            parts.push(format!("Média: {}", format_num(avg)));
        }
        if let Some(min) = &self.min {
            parts.push(format!("Mín: {}", short(min, 20)));
        }
        if let Some(max) = &self.max {
            parts.push(format!("Máx: {}", short(max, 20)));
        }
        Some(parts.join(" · "))
    }
}

fn format_num(v: f64) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    let rounded = if (v - v.round()).abs() < 1e-9 {
        format!("{:.0}", v.round())
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    if rounded == "-0" { "0".into() } else { rounded }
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

    #[test]
    fn uma_celula_ou_vazio_nao_mostra_resumo() {
        assert_eq!(summarize([]).format(), None);
        assert_eq!(summarize([Some("10")]).format(), None);
    }

    #[test]
    fn resumo_numerico_com_null_e_decimais() {
        let s = summarize([Some("10"), Some("20.5"), Some("10"), None, Some("-0.5")]);
        assert_eq!(s.cells, 5);
        assert_eq!(s.non_null, 4);
        assert_eq!(s.distinct, 3);
        assert_eq!(s.numeric_count, 4);
        assert_eq!(
            s.format().as_deref(),
            Some("5 células · 1 NULL · 3 distintos · Soma: 40 · Média: 10 · Mín: -0.5 · Máx: 20.5")
        );
    }

    #[test]
    fn resumo_so_texto_ou_so_nulls() {
        let txt = summarize([Some("Ana"), Some("Eva"), Some("Bia"), Some("Ana")]);
        assert_eq!(txt.format().as_deref(), Some("4 células · 3 distintos · Mín: Ana · Máx: Eva"));

        let nulls = summarize([None, None, None]);
        assert_eq!(nulls.format().as_deref(), Some("3 células · 3 NULL · 0 distintos"));
    }

    #[test]
    fn range_bounds_funciona_em_qualquer_direcao() {
        let r = SelectionRange { anchor: (5, 3), end: (2, 1) };
        assert_eq!(r.bounds(), (2..=5, 1..=3));
        assert_eq!(r.cell_count(), 12);
        assert!(r.contains(3, 2));
        assert!(!r.contains(1, 2));
    }
}
