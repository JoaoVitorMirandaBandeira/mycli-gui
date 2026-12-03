/// Chave estrangeira que sai de uma tabela (várias colunas quando composta).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_db: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
}

/// `` `nome` `` com crases dobradas por dentro.
fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// Literal SQL de um valor da grade: número como está, texto entre aspas (como o `lit` da v1).
fn literal(value: &str, numeric: bool) -> String {
    if numeric && value.parse::<f64>().is_ok() {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
    }
}

impl ForeignKey {
    /// O registro apontado: `SELECT * FROM banco.tabela WHERE col = valor … LIMIT 200;`.
    /// `values` vêm na ordem de `columns`, com a indicação de coluna numérica.
    pub fn lookup_sql(&self, values: &[(&str, bool)]) -> String {
        let cond: Vec<String> = self
            .ref_columns
            .iter()
            .zip(values)
            .map(|(c, (v, numeric))| format!("{} = {}", ident(c), literal(v, *numeric)))
            .collect();
        format!(
            "SELECT * FROM {}.{} WHERE {} LIMIT 200;",
            ident(&self.ref_db),
            ident(&self.ref_table),
            cond.join(" AND ")
        )
    }

    /// Agrupa as linhas do `information_schema` (já ordenadas por restrição e posição).
    pub(crate) fn group(rows: Vec<(String, String, String, String, String)>) -> Vec<ForeignKey> {
        let mut out: Vec<ForeignKey> = Vec::new();
        for (name, column, ref_db, ref_table, ref_column) in rows {
            match out.last_mut() {
                Some(fk) if fk.name == name => {
                    fk.columns.push(column);
                    fk.ref_columns.push(ref_column);
                }
                _ => out.push(ForeignKey {
                    name,
                    columns: vec![column],
                    ref_db,
                    ref_table,
                    ref_columns: vec![ref_column],
                }),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_do_registro_apontado() {
        let fk = ForeignKey {
            name: "f".into(),
            columns: vec!["x".into(), "y".into()],
            ref_db: "app".into(),
            ref_table: "pai`s".into(),
            ref_columns: vec!["a".into(), "b".into()],
        };
        assert_eq!(
            fk.lookup_sql(&[("42", true), ("d'Ávila\\", false)]),
            "SELECT * FROM `app`.`pai``s` WHERE `a` = 42 AND `b` = 'd''Ávila\\\\' LIMIT 200;"
        );
    }

    #[test]
    fn agrupa_chave_composta() {
        let r = |n: &str, c: &str, rc: &str| (n.into(), c.into(), "d".into(), "t".into(), rc.into());
        let fks = ForeignKey::group(vec![r("a", "x", "id"), r("b", "y1", "k1"), r("b", "y2", "k2")]);
        assert_eq!(fks.len(), 2);
        assert_eq!(fks[1].columns, ["y1", "y2"]);
        assert_eq!(fks[1].ref_columns, ["k1", "k2"]);
    }
}
