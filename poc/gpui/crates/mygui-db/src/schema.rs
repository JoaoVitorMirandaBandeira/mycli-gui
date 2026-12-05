use std::collections::HashMap;

/// Tabelas do banco atual e colunas de cada uma, para o autocomplete e a lista lateral.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    /// Banco atual (`DATABASE()`); vazio quando nenhum está selecionado.
    pub db: String,
    pub tables: Vec<TableInfo>,
}

#[derive(Debug, Clone)]
pub struct TableInfo {
    pub name: String,
    /// `true` para views (`SHOW FULL TABLES` devolve `VIEW`).
    pub view: bool,
    pub columns: Vec<ColumnInfo>,
}

#[derive(Debug, Clone)]
pub struct ColumnInfo {
    pub name: String,
    pub ty: String,
    /// `column_key` do servidor: `PRI`, `UNI`, `MUL` ou vazio.
    pub key: String,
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
                    schema.tables.push(TableInfo { name: table, view: false, columns: vec![] });
                    schema.tables.len() - 1
                }
            };
            schema.tables[i].columns.push(ColumnInfo { name: column, ty, primary: key == "PRI", key });
        }
        schema
    }

    /// Junta o banco atual e o resultado de `SHOW FULL TABLES` (nome, tipo): marca as views e
    /// acrescenta o que não tem coluna lida (view quebrada), como a lista da v1.
    pub(crate) fn with_tables(mut self, db: String, listed: impl IntoIterator<Item = (String, String)>) -> Self {
        self.db = db;
        let mut index: HashMap<String, usize> =
            self.tables.iter().enumerate().map(|(i, t)| (t.name.clone(), i)).collect();
        for (name, kind) in listed {
            let view = kind.eq_ignore_ascii_case("VIEW");
            match index.get(&name) {
                Some(&i) => self.tables[i].view = view,
                None => {
                    index.insert(name.clone(), self.tables.len());
                    self.tables.push(TableInfo { name, view, columns: vec![] });
                }
            }
        }
        self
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

    #[test]
    fn marca_views_e_acrescenta_tabelas_sem_coluna() {
        let schema = Schema::from_rows(vec![row("a", "id", "PRI"), row("v", "id", "")]).with_tables(
            "app".into(),
            [("a".into(), "BASE TABLE".into()), ("v".into(), "VIEW".into()), ("quebrada".into(), "VIEW".into())],
        );
        assert_eq!(schema.db, "app");
        let seen: Vec<(&str, bool, usize)> =
            schema.tables.iter().map(|t| (t.name.as_str(), t.view, t.columns.len())).collect();
        assert_eq!(seen, [("a", false, 1), ("v", true, 1), ("quebrada", true, 0)]);
        assert_eq!(schema.tables[0].columns[0].key, "PRI");
    }
}
