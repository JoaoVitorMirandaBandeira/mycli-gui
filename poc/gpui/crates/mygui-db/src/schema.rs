use std::collections::HashMap;

/// Tabelas do banco atual e colunas de cada uma, para o autocomplete e a lista lateral.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub tables: Vec<TableInfo>,
}

#[derive(Debug, Clone)]
pub struct TableInfo {
    pub name: String,
    pub columns: Vec<ColumnInfo>,
}

#[derive(Debug, Clone)]
pub struct ColumnInfo {
    pub name: String,
    pub ty: String,
    pub primary: bool,
}

impl Schema {
    /// Monta a partir de linhas (tabela, coluna, tipo, chave) já ordenadas por tabela.
    pub(crate) fn from_rows(rows: impl IntoIterator<Item = (String, String, String, String)>) -> Self {
        let mut schema = Schema::default();
        // Índice pelo nome exato: o ORDER BY da colação sem diferença de caixa pode intercalar
        // `Users` e `users`, e são tabelas diferentes no Linux.
        let mut index: HashMap<String, usize> = HashMap::new();
        for (table, column, ty, key) in rows {
            let i = match index.get(&table) {
                Some(&i) => i,
                None => {
                    index.insert(table.clone(), schema.tables.len());
                    schema.tables.push(TableInfo { name: table, columns: vec![] });
                    schema.tables.len() - 1
                }
            };
            schema.tables[i].columns.push(ColumnInfo { name: column, ty, primary: key == "PRI" });
        }
        schema
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(t: &str, c: &str, key: &str) -> (String, String, String, String) {
        (t.into(), c.into(), "int".into(), key.into())
    }

    #[test]
    fn tabelas_com_nomes_so_de_caixa_diferente_nao_se_misturam() {
        // ordenado pela colação sem diferença de caixa: as colunas de `Users` e `users` se intercalam
        let rows = vec![
            row("Users", "id", "PRI"),
            row("users", "id", "PRI"),
            row("Users", "nome", ""),
            row("users", "email", ""),
        ];
        let schema = Schema::from_rows(rows);
        let names: Vec<(&str, Vec<&str>)> = schema
            .tables
            .iter()
            .map(|t| (t.name.as_str(), t.columns.iter().map(|c| c.name.as_str()).collect()))
            .collect();
        assert_eq!(names, [("Users", vec!["id", "nome"]), ("users", vec!["id", "email"])]);
        assert!(schema.tables[0].columns[0].primary);
        assert!(!schema.tables[0].columns[1].primary);
    }
}
