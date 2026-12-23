//! `ALTER TABLE ... ADD CONSTRAINT ... FOREIGN KEY` para uma ligação deduzida. É só texto, para o
//! usuário copiar ou revisar: nada aqui executa SQL. O servidor ainda pode recusar o comando:
//! tipos que não batem exatamente (o InnoDB não aceita `int` com `bigint`), tabelas MyISAM (sem
//! FK), ou dados que já têm valores órfãos.
use super::{ErError, ErTable, Origin, Relation, index, link_ends, link_label};
use crate::column_filter::ident;

/// Tamanho máximo, em caracteres, do nome de uma constraint.
const MAX_NAME: usize = 64;

/// `ALTER TABLE` que cria a FK da ligação deduzida `relation`. Erra se a ligação já é declarada no
/// banco, ou se não bate com o mapa (tabelas, colunas ou tamanhos).
pub fn add_foreign_key_sql(tables: &[ErTable], relation: &Relation) -> Result<String, ErError> {
    if relation.origin == Origin::Declared {
        return Err(ErError::Declared(link_label(relation)));
    }
    let names = index(tables);
    link_ends(tables, &names, relation)?;
    let list = |cols: &[String]| cols.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", ");
    Ok(format!(
        "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({});",
        ident(&relation.from),
        ident(&constraint_name(relation)),
        list(&relation.from_columns),
        ident(&relation.to),
        list(&relation.to_columns),
    ))
}

/// `fk_<tabela>_<colunas>_<destino>`, com o que não é letra, dígito ou `_` trocado por `_`
/// (evita espaço, controle e crase no nome). Acima de 64 caracteres, fica o começo e um hash FNV-1a
/// de 16 dígitos do nome cru, antes da troca: `a b` e `a_b` têm o mesmo nome limpo, mas não colidem
/// quando o nome é longo.
fn constraint_name(r: &Relation) -> String {
    let raw = format!("fk_{}_{}_{}", r.from, r.from_columns.join("_"), r.to);
    let clean: String = raw.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if clean.chars().count() <= MAX_NAME {
        return clean;
    }
    let hash = format!("{:016x}", fnv1a(raw.as_bytes()));
    let head: String = clean.chars().take(MAX_NAME - hash.len() - 1).collect();
    format!("{head}_{hash}")
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::er::Confidence;
    use crate::er::fixtures::{col, link, pk, table};
    use crate::sql::statements;

    fn pedidos() -> (Vec<ErTable>, Relation) {
        let tables = vec![
            table("clientes", vec![pk("id", "int")]),
            table("pedidos", vec![pk("id", "int"), col("cliente_id", "int")]),
        ];
        let r = link("pedidos", &["cliente_id"], "clientes", &["id"], Origin::Inferred(Confidence::High));
        (tables, r)
    }

    #[test]
    fn alter_da_ligacao_deduzida() {
        let (tables, r) = pedidos();
        assert_eq!(
            add_foreign_key_sql(&tables, &r).unwrap(),
            "ALTER TABLE `pedidos` ADD CONSTRAINT `fk_pedidos_cliente_id_clientes` FOREIGN KEY (`cliente_id`) REFERENCES `clientes` (`id`);"
        );
    }

    #[test]
    fn fk_declarada_nao_gera_alter() {
        let (tables, mut r) = pedidos();
        r.origin = Origin::Declared;
        assert_eq!(
            add_foreign_key_sql(&tables, &r),
            Err(ErError::Declared("pedidos(cliente_id) → clientes(id)".into()))
        );
    }

    #[test]
    fn ligacao_que_nao_bate_com_o_mapa_erra() {
        let (tables, r) = pedidos();
        let mut sem_coluna = r.clone();
        sem_coluna.from_columns = vec!["nada".into()];
        assert_eq!(
            add_foreign_key_sql(&tables, &sem_coluna),
            Err(ErError::UnknownColumn { table: "pedidos".into(), column: "nada".into() })
        );
        let mut tamanhos = r.clone();
        tamanhos.to_columns.push("id".into());
        assert_eq!(add_foreign_key_sql(&tables, &tamanhos), Err(ErError::BadLink("pedidos".into())));
        let mut sem_tabela = r;
        sem_tabela.to = "fantasma".into();
        assert_eq!(add_foreign_key_sql(&tables, &sem_tabela), Err(ErError::UnknownTable("fantasma".into())));
    }

    #[test]
    fn nome_da_constraint_tem_no_maximo_64_caracteres() {
        let longo = "t".repeat(80);
        let tables =
            vec![table(&longo, vec![col("c", "int")]), table(&format!("{longo}_destino"), vec![pk("id", "int")])];
        let r = link(&longo, &["c"], &format!("{longo}_destino"), &["id"], Origin::Inferred(Confidence::Medium));
        let sql = add_foreign_key_sql(&tables, &r).unwrap();
        let name = sql.split('`').nth(3).unwrap();
        assert_eq!(name.chars().count(), MAX_NAME, "{name}");
        // parecidos, mas com nomes diferentes, não colidem
        let outro = link(&longo, &["c"], &format!("{longo}_outro"), &["id"], Origin::Inferred(Confidence::Medium));
        let mut tables2 = tables.clone();
        tables2.push(table(&format!("{longo}_outro"), vec![pk("id", "int")]));
        let sql2 = add_foreign_key_sql(&tables2, &outro).unwrap();
        assert_ne!(sql2.split('`').nth(3).unwrap(), name);
        // `x y` e `x_y` viram o mesmo nome limpo; no nome longo, só o hash do cru os separa
        let spaced = format!("{longo} y");
        let underscored = format!("{longo}_y");
        let tables3 = vec![
            table(&spaced, vec![col("c", "int")]),
            table(&underscored, vec![col("c", "int")]),
            table("d", vec![pk("id", "int")]),
        ];
        let by_space = link(&spaced, &["c"], "d", &["id"], Origin::Inferred(Confidence::Low));
        let by_underscore = link(&underscored, &["c"], "d", &["id"], Origin::Inferred(Confidence::Low));
        let s = add_foreign_key_sql(&tables3, &by_space).unwrap();
        let u = add_foreign_key_sql(&tables3, &by_underscore).unwrap();
        assert_ne!(s.split('`').nth(3).unwrap(), u.split('`').nth(3).unwrap());
    }

    #[test]
    fn nomes_dificeis_viram_identificadores_seguros() {
        let tables =
            vec![table("pedido`s <&> ação", vec![col("cli ente", "int")]), table("clientes", vec![pk("id", "int")])];
        let r = link("pedido`s <&> ação", &["cli ente"], "clientes", &["id"], Origin::Inferred(Confidence::Low));
        let sql = add_foreign_key_sql(&tables, &r).unwrap();
        assert_eq!(
            sql,
            "ALTER TABLE `pedido``s <&> ação` ADD CONSTRAINT `fk_pedido_s_____ação_cli_ente_clientes` \
             FOREIGN KEY (`cli ente`) REFERENCES `clientes` (`id`);"
        );
        assert_eq!(statements(&sql).map(|v| v.len()), Ok(1));
    }
}
