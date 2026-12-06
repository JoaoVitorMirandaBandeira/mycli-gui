use std::collections::HashMap;

use crate::edit::{ident, quote};

/// De onde vem a ligação de uma coluna a um registro.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LinkKind {
    /// FK declarada no banco.
    #[default]
    Declared,
    /// Sem FK no banco: a coluna `<tabela>_id` aponta para a PK (de uma coluna) de `<tabela>`.
    Inferred,
    /// A própria PK da tabela: abre o registro dela (num resultado que mistura tabelas).
    Primary,
}

/// Chave estrangeira que sai de uma tabela (várias colunas quando composta).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_db: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    /// Regra `ON DELETE` (`CASCADE`, `SET NULL`, `RESTRICT`, `NO ACTION`…), de `referential_constraints`.
    pub on_delete: String,
    /// Regra `ON UPDATE`.
    pub on_update: String,
    pub kind: LinkKind,
}

/// Uma linha lida do `information_schema`, já ordenada por restrição e posição: restrição, coluna,
/// banco, tabela e coluna referenciados, regra de exclusão e de atualização.
pub(crate) type FkLine = (String, String, String, String, String, String, String);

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

    /// O selo no cabeçalho da coluna.
    pub fn badge(&self) -> &'static str {
        if self.kind == LinkKind::Primary { "PK" } else { "FK" }
    }

    /// O texto do selo `FK` no cabeçalho (o `fkTitle` da v1).
    pub fn title(&self) -> String {
        let target = format!("{}.{}({})", self.ref_db, self.ref_table, self.ref_columns.join(", "));
        match self.kind {
            LinkKind::Declared => {}
            LinkKind::Inferred => {
                return format!(
                    "{} → {target} · deduzida da consulta (sem FK declarada no banco)",
                    self.columns.join(", ")
                );
            }
            LinkKind::Primary => return format!("PK · abre o registro em {target}"),
        }
        format!(
            "FK {}: {} → {}.{}({}) · ON DELETE {} · ON UPDATE {}",
            self.name,
            self.columns.join(", "),
            self.ref_db,
            self.ref_table,
            self.ref_columns.join(", "),
            self.on_delete,
            self.on_update
        )
    }

    /// Agrupa as linhas do `information_schema` (já ordenadas por restrição e posição).
    pub(crate) fn group(rows: Vec<FkLine>) -> Vec<ForeignKey> {
        let mut out: Vec<ForeignKey> = Vec::new();
        // pelo nome exato, pelo mesmo motivo de `Schema::from_rows`: `FK_a` e `fk_a` podem vir intercalados
        let mut index: HashMap<String, usize> = HashMap::new();
        for (name, column, ref_db, ref_table, ref_column, on_delete, on_update) in rows {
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
                        on_delete,
                        on_update,
                        kind: LinkKind::Declared,
                    });
                }
            }
        }
        out
    }
}

/// Tabelas que uma coluna `<nome>_id` pode apontar: `nome`, `nomes`, `nomees` e, com `y` no fim,
/// `nomies` (`category_id` → `categories`).
pub(crate) fn candidate_tables(column: &str) -> Vec<String> {
    let lower = column.to_ascii_lowercase();
    let Some(stem) = lower.strip_suffix("_id").filter(|s| !s.is_empty()) else { return vec![] };
    let stem = &column[..stem.len()];
    let mut out = vec![stem.to_string(), format!("{stem}s"), format!("{stem}es")];
    if let Some(base) = stem.strip_suffix('y') {
        out.push(format!("{base}ies"));
    }
    out
}

/// Ligações sem FK no banco, para `db.table`: cada coluna `<nome>_id` fora de uma FK declarada
/// aponta para a PK de uma coluna da primeira candidata que existe (`pks`: tabela → colunas da
/// PK); e a PK da própria tabela abre o registro dela.
pub(crate) fn inferred_links(
    db: &str,
    table: &str,
    columns: &[String],
    declared: &[ForeignKey],
    pks: &HashMap<String, Vec<String>>,
) -> Vec<ForeignKey> {
    let pk_of =
        |name: &str| pks.get(name).or_else(|| pks.iter().find(|(t, _)| t.eq_ignore_ascii_case(name)).map(|(_, v)| v));
    let mut out = Vec::new();
    for column in columns {
        if declared.iter().any(|fk| fk.columns.contains(column)) {
            continue;
        }
        let found = candidate_tables(column).into_iter().find_map(|t| {
            let (name, pk) = pks.get_key_value(&t).or_else(|| pks.iter().find(|(n, _)| n.eq_ignore_ascii_case(&t)))?;
            (pk.len() == 1 && name != table).then(|| (name.clone(), pk[0].clone()))
        });
        if let Some((ref_table, ref_column)) = found {
            out.push(ForeignKey {
                name: format!("{column} (pelo nome)"),
                columns: vec![column.clone()],
                ref_db: db.to_string(),
                ref_table,
                ref_columns: vec![ref_column],
                on_delete: String::new(),
                on_update: String::new(),
                kind: LinkKind::Inferred,
            });
        }
    }
    if let Some(pk) = pk_of(table).filter(|pk| !pk.is_empty()) {
        out.push(ForeignKey {
            name: "PRIMARY".into(),
            columns: pk.clone(),
            ref_db: db.to_string(),
            ref_table: table.to_string(),
            ref_columns: pk.clone(),
            on_delete: String::new(),
            on_update: String::new(),
            kind: LinkKind::Primary,
        });
    }
    out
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
            on_delete: "CASCADE".into(),
            on_update: "RESTRICT".into(),
            kind: LinkKind::Declared,
        };
        assert_eq!(
            fk.lookup_sql(&[("42", true), ("d'Ávila\\", false)]).as_deref(),
            Some(
                "SELECT * FROM `app`.`pai``s` WHERE `a` = 42 AND `b` = CONCAT('d''Ávila', CHAR(92 USING ascii)) LIMIT 200;"
            )
        );
    }

    #[test]
    fn titulo_do_selo_traz_as_regras() {
        let fk = ForeignKey {
            name: "fk_pai".into(),
            columns: vec!["x".into(), "y".into()],
            ref_db: "app".into(),
            ref_table: "pai".into(),
            ref_columns: vec!["a".into(), "b".into()],
            on_delete: "CASCADE".into(),
            on_update: "SET NULL".into(),
            kind: LinkKind::Declared,
        };
        assert_eq!(fk.title(), "FK fk_pai: x, y → app.pai(a, b) · ON DELETE CASCADE · ON UPDATE SET NULL");
    }

    #[test]
    fn agrupa_chave_composta() {
        let r = |n: &str, c: &str, rc: &str| -> FkLine {
            (n.into(), c.into(), "d".into(), "t".into(), rc.into(), "CASCADE".into(), "SET NULL".into())
        };
        let fks = ForeignKey::group(vec![r("a", "x", "id"), r("b", "y1", "k1"), r("b", "y2", "k2")]);
        assert_eq!(fks.len(), 2);
        assert_eq!(fks[1].columns, ["y1", "y2"]);
        assert_eq!(fks[1].ref_columns, ["k1", "k2"]);
    }

    #[test]
    fn agrupa_restricoes_com_nomes_so_de_caixa_diferente() {
        let r = |n: &str, c: &str, rc: &str| -> FkLine {
            (n.into(), c.into(), "d".into(), "t".into(), rc.into(), "CASCADE".into(), "SET NULL".into())
        };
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
            on_delete: "CASCADE".into(),
            on_update: "RESTRICT".into(),
            kind: LinkKind::Declared,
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
            on_delete: "CASCADE".into(),
            on_update: "RESTRICT".into(),
            kind: LinkKind::Declared,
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
            on_delete: String::new(),
            on_update: String::new(),
            kind: LinkKind::Declared,
        };
        assert_eq!(empty_fk.lookup_sql(&[]), None);
    }

    #[test]
    fn candidatas_pelo_nome_da_coluna() {
        assert_eq!(candidate_tables("sentence_id"), ["sentence", "sentences", "sentencees"]);
        assert_eq!(candidate_tables("category_ID"), ["category", "categorys", "categoryes", "categories"]);
        assert!(candidate_tables("id").is_empty());
        assert!(candidate_tables("_id").is_empty());
        assert!(candidate_tables("nome").is_empty());
    }

    #[test]
    fn deduz_pelo_nome_e_liga_a_propria_pk() {
        let pks: HashMap<String, Vec<String>> = [
            ("jobs".to_string(), vec!["id".to_string()]),
            ("sentence".to_string(), vec!["id".to_string()]),
            ("users".to_string(), vec!["id".to_string()]),
            ("pares".to_string(), vec!["a".to_string(), "b".to_string()]),
        ]
        .into();
        let cols: Vec<String> =
            ["id", "sentence_id", "user_id", "par_id", "queue_id", "client_id"].iter().map(|c| c.to_string()).collect();
        let declared = vec![ForeignKey {
            name: "fk_client".into(),
            columns: vec!["client_id".into()],
            ref_db: "app".into(),
            ref_table: "client".into(),
            ref_columns: vec!["id".into()],
            on_delete: "CASCADE".into(),
            on_update: "CASCADE".into(),
            kind: LinkKind::Declared,
        }];
        let links = inferred_links("app", "jobs", &cols, &declared, &pks);
        let got: Vec<(&str, &str, &str, LinkKind)> = links
            .iter()
            .map(|l| (l.columns[0].as_str(), l.ref_table.as_str(), l.ref_columns[0].as_str(), l.kind))
            .collect();
        // par_id: PK composta não serve; queue_id: sem tabela; client_id: já tem FK declarada
        assert_eq!(
            got,
            [
                ("sentence_id", "sentence", "id", LinkKind::Inferred),
                ("user_id", "users", "id", LinkKind::Inferred),
                ("id", "jobs", "id", LinkKind::Primary),
            ]
        );
        assert_eq!(
            links[0].lookup_sql(&[("10498", true)]).unwrap(),
            "SELECT * FROM `app`.`sentence` WHERE `id` = 10498 LIMIT 200;"
        );
        assert_eq!(links[2].badge(), "PK");
        assert!(links[0].title().contains("sem FK declarada"));
    }
}
