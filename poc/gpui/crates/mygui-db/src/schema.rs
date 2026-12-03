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
        for (table, column, ty, key) in rows {
            if schema.tables.last().is_none_or(|t| t.name != table) {
                schema.tables.push(TableInfo { name: table, columns: vec![] });
            }
            if let Some(t) = schema.tables.last_mut() {
                t.columns.push(ColumnInfo { name: column, ty, primary: key == "PRI" });
            }
        }
        schema
    }
}
