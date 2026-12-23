//! Foco no vizinho: as tabelas e as ligações a 1 ou 2 saltos de uma tabela, nos dois sentidos
//! (a que ela aponta e as que apontam para ela).
use std::collections::VecDeque;

use super::{ErError, ErTable, Relation, ends, index};

/// Recorte do mapa em volta de uma tabela, na ordem original das listas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Focus {
    pub tables: Vec<ErTable>,
    pub relations: Vec<Relation>,
}

/// Tabelas a até `hops` saltos de `center` (a própria inclusa) e toda ligação entre duas delas,
/// mesmo quando as duas pontas estão no último salto: dois vizinhos ligados entre si aparecem com
/// a ligação e a marca `FK` da coluna. Autorreferência da tabela focal entra. Ligação com ponta
/// fora de `tables` é ignorada.
pub fn focus(tables: &[ErTable], relations: &[Relation], center: &str, hops: u8) -> Result<Focus, ErError> {
    if !(1..=2).contains(&hops) {
        return Err(ErError::Hops(hops));
    }
    let names = index(tables);
    let &start = names.get(center).ok_or_else(|| ErError::UnknownTable(center.to_string()))?;
    let edges = ends(&names, relations);
    let mut adj = vec![vec![]; tables.len()];
    for &(_, a, b) in &edges {
        if a != b {
            adj[a].push(b);
            adj[b].push(a);
        }
    }
    let mut dist: Vec<Option<u8>> = vec![None; tables.len()];
    dist[start] = Some(0);
    let mut queue = VecDeque::from([start]);
    while let Some(v) = queue.pop_front() {
        let Some(d) = dist[v] else { continue };
        if d == hops {
            continue;
        }
        for &u in &adj[v] {
            if dist[u].is_none() {
                dist[u] = Some(d + 1);
                queue.push_back(u);
            }
        }
    }
    let kept_tables = tables.iter().enumerate().filter(|(i, _)| dist[*i].is_some()).map(|(_, t)| t.clone()).collect();
    let kept_relations = edges
        .iter()
        .filter(|&&(_, a, b)| dist[a].is_some() && dist[b].is_some())
        .map(|&(i, _, _)| relations[i].clone())
        .collect();
    Ok(Focus { tables: kept_tables, relations: kept_relations })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::er::Confidence;
    use crate::er::Origin;
    use crate::er::fixtures::{col, link, pk, table};

    fn sample() -> (Vec<ErTable>, Vec<Relation>) {
        let tables = vec![
            table("a", vec![pk("id", "int")]),
            table("b", vec![pk("id", "int"), col("a_id", "int")]),
            table("c", vec![pk("id", "int"), col("a_id", "int")]),
            table("d", vec![pk("id", "int")]),
        ];
        let relations = vec![
            link("b", &["a_id"], "a", &["id"], Origin::Declared),
            link("c", &["a_id"], "a", &["id"], Origin::Inferred(Confidence::High)),
            link("d", &["id"], "b", &["id"], Origin::Declared),
        ];
        (tables, relations)
    }

    fn names(f: &Focus) -> Vec<&str> {
        f.tables.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn um_salto_nos_dois_sentidos() {
        let (tables, relations) = sample();
        let f = focus(&tables, &relations, "a", 1).unwrap();
        assert_eq!(names(&f), ["a", "b", "c"]);
        assert_eq!(f.relations, [relations[0].clone(), relations[1].clone()]);
    }

    #[test]
    fn dois_saltos_inclui_a_ligacao_do_vizinho() {
        let (tables, relations) = sample();
        let f = focus(&tables, &relations, "a", 2).unwrap();
        assert_eq!(names(&f), ["a", "b", "c", "d"]);
        assert_eq!(f.relations, relations);
        // de `d`, só `b` está a 1 salto; `a` fica a 2 e suas ligações saem
        let f = focus(&tables, &relations, "d", 1).unwrap();
        assert_eq!(names(&f), ["b", "d"]);
    }

    #[test]
    fn ligacao_entre_dois_vizinhos_entra_com_um_salto() {
        // triângulo a–b–c: com 1 salto, b e c já estão no recorte, e a ligação entre eles também
        let tables = vec![
            table("a", vec![pk("id", "int")]),
            table("b", vec![pk("id", "int")]),
            table("c", vec![pk("id", "int")]),
        ];
        let relations = vec![
            link("b", &["x"], "a", &["id"], Origin::Declared),
            link("c", &["x"], "a", &["id"], Origin::Declared),
            link("c", &["y"], "b", &["id"], Origin::Inferred(Confidence::Low)),
        ];
        let f1 = focus(&tables, &relations, "a", 1).unwrap();
        assert_eq!(names(&f1), ["a", "b", "c"]);
        assert_eq!(f1.relations, relations);
        let f2 = focus(&tables, &relations, "a", 2).unwrap();
        assert_eq!(f2.relations, relations);
    }

    #[test]
    fn autorreferencia_da_focal_entra() {
        let tables = vec![table("pessoa", vec![pk("id", "int"), col("gerente_id", "int")])];
        let relations = vec![link("pessoa", &["gerente_id"], "pessoa", &["id"], Origin::Inferred(Confidence::Medium))];
        let f = focus(&tables, &relations, "pessoa", 1).unwrap();
        assert_eq!(names(&f), ["pessoa"]);
        assert_eq!(f.relations, relations);
    }

    #[test]
    fn ligacao_com_ponta_fora_do_mapa_e_ignorada() {
        let (tables, mut relations) = sample();
        relations.push(link("b", &["x"], "fantasma", &["id"], Origin::Declared));
        let f = focus(&tables, &relations, "b", 2).unwrap();
        assert!(f.relations.iter().all(|r| r.to != "fantasma"));
        assert!(!names(&f).contains(&"fantasma"));
    }

    #[test]
    fn nomes_dificeis_sao_encontrados_pelo_nome_exato() {
        let weird = "pedido `x` <&> ação";
        let tables = vec![table(weird, vec![]), table("Pedido `x` <&> ação", vec![])];
        let relations = vec![link(weird, &["k"], "Pedido `x` <&> ação", &["k"], Origin::Declared)];
        let f = focus(&tables, &relations, weird, 1).unwrap();
        assert_eq!(names(&f), [weird, "Pedido `x` <&> ação"]);
        assert_eq!(
            focus(&tables, &relations, "pedido `x` <&> AÇÃO", 1),
            Err(ErError::UnknownTable("pedido `x` <&> AÇÃO".into()))
        );
    }

    #[test]
    fn erros_de_nome_e_de_profundidade() {
        let (tables, relations) = sample();
        assert_eq!(focus(&tables, &relations, "nada", 1), Err(ErError::UnknownTable("nada".into())));
        assert_eq!(focus(&tables, &relations, "a", 0), Err(ErError::Hops(0)));
        assert_eq!(focus(&tables, &relations, "a", 3), Err(ErError::Hops(3)));
    }
}
