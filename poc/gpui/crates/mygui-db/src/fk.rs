use std::collections::HashMap;

use crate::edit::{ident, quote};

/// Chave estrangeira que sai de uma tabela (várias colunas quando composta).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_db: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
}

/// Literal SQL de um valor da grade: número finito como está, texto escapado sem barra invertida.
fn literal(value: &str, numeric: bool) -> String {
    if numeric && value.parse::<f64>().is_ok_and(f64::is_finite) { value.to_string() } else { quote(value) }
}

impl ForeignKey {
    /// O registro apontado: `SELECT * FROM banco.tabela WHERE col = valor … LIMIT 200;`.
    /// `values` vêm na ordem de `columns`, com a indicação de coluna numérica.
    /// Devolve `None` se a FK não tem colunas ou se a quantidade de valores não bate.
    pub fn lookup_sql(&self, values: &[(&str, bool)]) -> Option<String> {
        if self.ref_columns.is_empty() || values.len() != self.ref_columns.len() {
            return None;
        }
        let cond: Vec<String> = self
            .ref_columns
            .iter()
            .zip(values)
            .map(|(c, (v, numeric))| format!("{} = {}", ident(c), literal(v, *numeric)))
            .collect();
        Some(format!(
            "SELECT * FROM {}.{} WHERE {} LIMIT 200;",
            ident(&self.ref_db),
            ident(&self.ref_table),
            cond.join(" AND ")
        ))
    }

    /// Agrupa as linhas do `information_schema` (já ordenadas por restrição e posição).
    pub(crate) fn group(rows: Vec<(String, String, String, String, String)>) -> Vec<ForeignKey> {
        let mut out: Vec<ForeignKey> = Vec::new();
        // pelo nome exato, pelo mesmo motivo de `Schema::from_rows`: `FK_a` e `fk_a` podem vir intercalados
        let mut index: HashMap<String, usize> = HashMap::new();
        for (name, column, ref_db, ref_table, ref_column) in rows {
            match index.get(&name) {
                Some(&i) => {
                    out[i].columns.push(column);
                    out[i].ref_columns.push(ref_column);
                }
                None => {
                    index.insert(name.clone(), out.len());
                    out.push(ForeignKey {
                        name,
                        columns: vec![column],
                        ref_db,
                        ref_table,
                        ref_columns: vec![ref_column],
                    });
                }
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
            fk.lookup_sql(&[("42", true), ("d'Ávila\\", false)]).as_deref(),
            Some(
                "SELECT * FROM `app`.`pai``s` WHERE `a` = 42 AND `b` = CONCAT('d''Ávila', CHAR(92 USING ascii)) LIMIT 200;"
            )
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

    #[test]
    fn agrupa_restricoes_com_nomes_so_de_caixa_diferente() {
        let r = |n: &str, c: &str, rc: &str| (n.into(), c.into(), "d".into(), "t".into(), rc.into());
        let fks = ForeignKey::group(vec![r("FK_a", "x1", "k1"), r("fk_a", "y1", "j1"), r("FK_a", "x2", "k2")]);
        assert_eq!(fks.len(), 2);
        assert_eq!(fks[0].name, "FK_a");
        assert_eq!(fks[0].columns, ["x1", "x2"]);
        assert_eq!(fks[1].columns, ["y1"]);
    }

    #[test]
    fn lookup_rejeita_nan_inf_e_escapa_sem_barra_invertida() {
        let fk = ForeignKey {
            name: "f".into(),
            columns: vec!["x".into()],
            ref_db: "app".into(),
            ref_table: "t".into(),
            ref_columns: vec!["a".into()],
        };
        for bad_num in ["NaN", "nan", "inf", "-inf", "+inf", "Infinity", "-Infinity", "1e9999"] {
            let sql = fk.lookup_sql(&[(bad_num, true)]).unwrap();
            assert!(sql.contains(&format!("`a` = '{bad_num}'")), "esperava {bad_num} entre aspas, veio: {sql}");
        }
        let sql_bs = fk.lookup_sql(&[("a\\b\0c", false)]).unwrap();
        assert_eq!(
            sql_bs,
            "SELECT * FROM `app`.`t` WHERE `a` = CONCAT('a', CHAR(92 USING ascii), 'b', CHAR(0 USING ascii), 'c') LIMIT 200;"
        );
        assert!(!sql_bs.contains('\\'), "não deve conter barra invertida: {sql_bs}");
        assert!(!sql_bs.contains('\0'), "não deve conter byte nulo cru: {sql_bs}");
    }

    #[test]
    fn lookup_valida_cardinalidade_da_chave() {
        let fk = ForeignKey {
            name: "f".into(),
            columns: vec!["x".into(), "y".into()],
            ref_db: "app".into(),
            ref_table: "t".into(),
            ref_columns: vec!["a".into(), "b".into()],
        };
        assert_eq!(fk.lookup_sql(&[]), None);
        assert_eq!(fk.lookup_sql(&[("1", true)]), None);
        assert_eq!(fk.lookup_sql(&[("1", true), ("2", true), ("3", true)]), None);
        assert!(fk.lookup_sql(&[("1", true), ("2", true)]).is_some());

        let empty_fk = ForeignKey {
            name: "vazia".into(),
            columns: vec![],
            ref_db: "app".into(),
            ref_table: "t".into(),
            ref_columns: vec![],
        };
        assert_eq!(empty_fk.lookup_sql(&[]), None);
    }
}
