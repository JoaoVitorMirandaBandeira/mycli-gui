//! Busca `Ctrl+F` na grade de resultados (#33): posição e contagem de ocorrências.

/// Ocorrência encontrada na grade (`data_row` após filtros, `col` índice no resultado).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GridMatch {
    pub data_row: usize,
    pub col: usize,
}

/// Limite de ocorrências mantidas em memória para busca em grades grandes.
pub const MAX_MATCHES: usize = 50_000;

/// Próxima ou anterior ocorrência (circular).
pub fn step_match(total: usize, current: Option<usize>, forward: bool) -> Option<usize> {
    if total == 0 {
        return None;
    }
    Some(match (current, forward) {
        (None, true) => 0,
        (None, false) => total - 1,
        (Some(i), true) => (i + 1) % total,
        (Some(0), false) => total - 1,
        (Some(i), false) => i - 1,
    })
}

/// Rótulo `atual / total` para a barra de busca.
pub fn label(total: usize, current: Option<usize>, capped: bool) -> String {
    if total == 0 {
        return "0 / 0".into();
    }
    let pos = current.map_or(0, |i| i.min(total - 1) + 1);
    let plus = if capped { "+" } else { "" };
    format!("{pos} / {total}{plus}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_navega_circularmente() {
        assert_eq!(step_match(0, None, true), None);
        assert_eq!(step_match(3, None, true), Some(0));
        assert_eq!(step_match(3, None, false), Some(2));
        assert_eq!(step_match(3, Some(2), true), Some(0));
        assert_eq!(step_match(3, Some(0), false), Some(2));
        assert_eq!(step_match(3, Some(1), true), Some(2));
    }

    #[test]
    fn label_formata_com_e_sem_teto() {
        assert_eq!(label(0, None, false), "0 / 0");
        assert_eq!(label(18, Some(2), false), "3 / 18");
        assert_eq!(label(50_000, Some(0), true), "1 / 50000+");
    }
}
