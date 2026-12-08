//! Filtro por valor da grade (#33): botão direito numa célula, "Filtrar por este valor" ou
//! "Excluir este valor". Filtra só o que já está em tela, sem reexecutar nem reescrever o SQL.

/// Uma condição numa coluna do resultado: igual a `value` (ou, com `exclude`, diferente dele).
/// `value == None` é NULL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueFilter {
    pub col: usize,
    pub value: Option<String>,
    pub exclude: bool,
}

impl ValueFilter {
    /// A linha com `cell` nesta coluna continua na grade? A comparação é exata (o valor como veio
    /// do banco), e excluir um valor não esconde os NULL, nem excluir NULL esconde os valores.
    pub fn keeps(&self, cell: Option<&str>) -> bool {
        (cell == self.value.as_deref()) != self.exclude
    }
}

/// Acrescenta `filter`, trocando o que já havia na mesma coluna com o mesmo valor (filtrar e
/// depois excluir o mesmo valor deixa só a última escolha).
pub fn add(filters: &mut Vec<ValueFilter>, filter: ValueFilter) {
    filters.retain(|f| f.col != filter.col || f.value != filter.value);
    filters.push(filter);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(value: Option<&str>, exclude: bool) -> ValueFilter {
        ValueFilter { col: 0, value: value.map(str::to_string), exclude }
    }

    #[test]
    fn filtrar_mantem_so_o_valor_exato() {
        let only = f(Some("Ana"), false);
        assert!(only.keeps(Some("Ana")));
        assert!(!only.keeps(Some("ana")));
        assert!(!only.keeps(Some("Ana ")));
        assert!(!only.keeps(None));
    }

    #[test]
    fn excluir_esconde_so_o_valor_e_mantem_null() {
        let not = f(Some("1"), true);
        assert!(!not.keeps(Some("1")));
        assert!(not.keeps(Some("10")));
        assert!(not.keeps(None));
    }

    #[test]
    fn null_e_um_valor_como_outro() {
        assert!(f(None, false).keeps(None));
        assert!(!f(None, false).keeps(Some("")));
        assert!(!f(None, true).keeps(None));
        assert!(f(None, true).keeps(Some("")));
    }

    #[test]
    fn add_troca_a_escolha_no_mesmo_valor() {
        let mut v = vec![f(Some("a"), false)];
        add(&mut v, f(Some("a"), true));
        assert_eq!(v, [f(Some("a"), true)]);
        add(&mut v, f(Some("b"), true));
        add(&mut v, ValueFilter { col: 1, value: Some("a".into()), exclude: false });
        assert_eq!(v.len(), 3);
    }
}
