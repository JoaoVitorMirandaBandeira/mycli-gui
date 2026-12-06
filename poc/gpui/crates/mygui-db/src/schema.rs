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
    /// As colunas já foram lidas (a lista lateral e o autocomplete as pedem sob demanda).
    pub loaded: bool,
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
    /// Banco atual e o resultado de `SHOW FULL TABLES` (nome, tipo): só os nomes e as views.
    /// As colunas vêm depois, tabela a tabela (`Schema::set_columns`), sem a consulta única e
    /// pesada em `information_schema.columns` que travava bancos grandes.
    pub(crate) fn from_listed(db: String, listed: impl IntoIterator<Item = (String, String)>) -> Self {
        let tables = listed
            .into_iter()
            .map(|(name, kind)| TableInfo {
                name,
                view: kind.eq_ignore_ascii_case("VIEW"),
                loaded: false,
                columns: vec![],
            })
            .collect();
        Schema { db, tables }
    }

    pub fn table(&self, name: &str) -> Option<&TableInfo> {
        self.tables.iter().find(|t| t.name == name)
    }

    /// Dos nomes pedidos, os de tabelas que existem e ainda não têm as colunas lidas.
    pub fn missing_columns<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for n in names {
            if self.table(n).is_some_and(|t| !t.loaded) && !out.iter().any(|o| o == n) {
                out.push(n.to_string());
            }
        }
        out
    }

    /// Guarda as colunas lidas de `tables`. Tabela pedida sem nenhuma coluna (view quebrada)
    /// também fica como lida, para não ser pedida de novo a cada tecla.
    pub fn set_columns(&mut self, tables: &[String], rows: impl IntoIterator<Item = (String, ColumnInfo)>) {
        for t in self.tables.iter_mut().filter(|t| tables.contains(&t.name)) {
            t.columns.clear();
            t.loaded = true;
        }
        // pelo nome exato: o ORDER BY da colação sem diferença de caixa pode intercalar
        // `Users` e `users`, e são tabelas diferentes no Linux
        for (table, column) in rows {
            if let Some(t) = self.tables.iter_mut().find(|t| t.name == table && t.loaded) {
                t.columns.push(column);
            }
        }
    }
}

impl ColumnInfo {
    pub(crate) fn from_row(name: String, ty: String, key: String) -> Self {
        ColumnInfo { name, ty, primary: key == "PRI", key }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(c: &str, key: &str) -> ColumnInfo {
        ColumnInfo::from_row(c.into(), "int".into(), key.into())
    }

    fn listed(items: &[(&str, &str)]) -> Schema {
        Schema::from_listed("app".into(), items.iter().map(|(n, k)| (n.to_string(), k.to_string())))
    }

    #[test]
    fn lista_marca_views_e_nao_traz_colunas() {
        let schema = listed(&[("a", "BASE TABLE"), ("v", "VIEW"), ("quebrada", "view")]);
        assert_eq!(schema.db, "app");
        let seen: Vec<(&str, bool, bool)> = schema.tables.iter().map(|t| (t.name.as_str(), t.view, t.loaded)).collect();
        assert_eq!(seen, [("a", false, false), ("v", true, false), ("quebrada", true, false)]);
    }

    #[test]
    fn colunas_de_nomes_so_de_caixa_diferente_nao_se_misturam() {
        let mut schema = listed(&[("Users", "BASE TABLE"), ("users", "BASE TABLE")]);
        // ordenado pela colação sem diferença de caixa: as colunas se intercalam
        let rows = vec![
            ("Users".to_string(), col("id", "PRI")),
            ("users".to_string(), col("id", "PRI")),
            ("Users".to_string(), col("nome", "")),
            ("users".to_string(), col("email", "")),
        ];
        schema.set_columns(&["Users".into(), "users".into()], rows);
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
    fn so_pede_o_que_falta_e_view_sem_coluna_conta_como_lida() {
        let mut schema = listed(&[("a", "BASE TABLE"), ("quebrada", "VIEW")]);
        assert_eq!(schema.missing_columns(["a", "quebrada", "a", "inexistente"]), ["a", "quebrada"]);
        schema.set_columns(&["a".into(), "quebrada".into()], vec![("a".to_string(), col("id", "PRI"))]);
        assert!(schema.missing_columns(["a", "quebrada"]).is_empty());
        assert!(schema.table("quebrada").unwrap().columns.is_empty());
        assert_eq!(schema.table("a").unwrap().columns[0].key, "PRI");
    }
}
