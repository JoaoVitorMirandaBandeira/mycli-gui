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
    /// Monta a partir de linhas (tabela, coluna, tipo, chave). Agrupa pelo nome exato da tabela:
    /// no Linux `Users` e `users` são tabelas distintas, e a colação do `information_schema`
    /// pode intercalar as linhas delas. `NULL` (views quebradas, MariaDB) vira tipo vazio.
    pub(crate) fn from_rows(rows: impl IntoIterator<Item = (String, String, Option<String>, Option<String>)>) -> Self {
        let mut schema = Schema::default();
        let mut index: HashMap<String, usize> = HashMap::new();
        for (table, column, ty, key) in rows {
            let at = *index.entry(table.clone()).or_insert_with(|| {
                schema.tables.push(TableInfo { name: table, columns: vec![] });
                schema.tables.len() - 1
            });
            schema.tables[at].columns.push(ColumnInfo {
                name: column,
                ty: ty.unwrap_or_default(),
                primary: key.as_deref() == Some("PRI"),
            });
        }
        schema
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(t: &str, c: &str, ty: Option<&str>, key: Option<&str>) -> (String, String, Option<String>, Option<String>) {
        (t.into(), c.into(), ty.map(Into::into), key.map(Into::into))
    }

    #[test]
    fn agrupa_pelo_nome_exato_mesmo_intercalado() {
        let schema = Schema::from_rows([
            row("Users", "id", Some("int"), Some("PRI")),
            row("users", "id", Some("int"), Some("PRI")),
            row("Users", "nome", Some("text"), Some("")),
            row("users", "email", Some("text"), None),
        ]);
        let names: Vec<_> = schema.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Users", "users"]);
        let cols = |i: usize| schema.tables[i].columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>();
        assert_eq!(cols(0), ["id", "nome"]);
        assert_eq!(cols(1), ["id", "email"]);
    }

    #[test]
    fn tolera_null() {
        let schema = Schema::from_rows([row("v", "a", None, None), row("v", "b", Some("int"), Some("PRI"))]);
        let cols = &schema.tables[0].columns;
        assert_eq!(cols[0].ty, "");
        assert!(!cols[0].primary);
        assert!(cols[1].primary);
    }
}
