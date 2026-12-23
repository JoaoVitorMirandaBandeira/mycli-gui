//! `SELECT` com `JOIN ... ON` a partir de ligações do mapa. É só texto: nada aqui executa SQL.
//!
//! [`join_sql`] liga duas tabelas por uma ligação: a que tem a FK vai no `FROM`. [`path_sql`]
//! liga tabelas escolhidas pelo caminho mais curto no grafo: a árvore cresce a partir da primeira
//! escolhida, e a cada passo entra a tabela escolhida mais perto dela. O custo de um caminho
//! compara, nesta ordem: saltos, ligações deduzidas, ligações de confiança baixa e de confiança
//! média. Assim, a FK declarada vence a deduzida de mesmo tamanho, e a confiança alta vence a
//! média e a baixa.
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fmt::Write as _;

use super::{Confidence, ErError, ErTable, Origin, Relation, index, link_ends};
use crate::column_filter::ident;

/// Custo de um caminho: `(saltos, deduzidas, confiança baixa, confiança média)`, comparado em ordem.
type Cost = [u32; 4];

/// Vizinhos de cada tabela: `(vizinho, posição da ligação, custo da ligação)`.
type Adj = Vec<Vec<(usize, usize, Cost)>>;

fn edge_cost(origin: Origin) -> Cost {
    match origin {
        Origin::Declared => [1, 0, 0, 0],
        Origin::Inferred(Confidence::High) => [1, 1, 0, 0],
        Origin::Inferred(Confidence::Medium) => [1, 1, 0, 1],
        Origin::Inferred(Confidence::Low) => [1, 1, 1, 0],
    }
}

fn add(a: Cost, b: Cost) -> Cost {
    [a[0].saturating_add(b[0]), a[1].saturating_add(b[1]), a[2].saturating_add(b[2]), a[3].saturating_add(b[3])]
}

/// Uma tabela dentro do `SELECT`, com o alias que a identifica.
struct Piece<'a> {
    table: &'a ErTable,
    alias: String,
}

/// Alias curto e único por ocorrência: a primeira letra ASCII do nome (ou `t`), e depois `c2`,
/// `c3`… quando já existe. Sem caixa, porque o alias é só um rótulo.
fn aliases(names: &[&str]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let initial = name.chars().find(|c| c.is_ascii_alphabetic()).unwrap_or('t').to_ascii_lowercase();
        let mut alias = initial.to_string();
        let mut n = 2;
        while used.contains(&alias) {
            alias = format!("{initial}{n}");
            n += 1;
        }
        used.insert(alias.clone());
        out.push(alias);
    }
    out
}

/// `` `destino`.`x` = `origem`.`y` `` com as colunas em par, na ordem da FK. O destino fica à
/// esquerda, como na leitura comum de uma FK (`clientes.id = pedidos.cliente_id`). Com FK
/// composta, as comparações saem unidas por `AND`.
fn on_clause(r: &Relation, from: &Piece, to: &Piece) -> String {
    r.from_columns
        .iter()
        .zip(&r.to_columns)
        .map(|(f, t)| format!("{}.{} = {}.{}", ident(&to.alias), ident(t), ident(&from.alias), ident(f)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Monta o `SELECT` com todas as colunas das peças `selected` e os `JOIN`s em ordem. A primeira
/// peça é a `FROM`; cada `(posição, condição)` acrescenta uma peça com a sua condição.
fn render(pieces: &[Piece], selected: &[usize], joins: &[(usize, String)]) -> String {
    let columns: Vec<String> = selected
        .iter()
        .flat_map(|&i| {
            let p = &pieces[i];
            p.table.columns.iter().map(move |c| format!("{}.{}", ident(&p.alias), ident(&c.name)))
        })
        .collect();
    let root = &pieces[0];
    let mut sql = format!("SELECT {}\nFROM {} AS {}", columns.join(", "), ident(&root.table.name), ident(&root.alias));
    for (i, on) in joins {
        let p = &pieces[*i];
        let _ = write!(sql, "\nJOIN {} AS {} ON {on}", ident(&p.table.name), ident(&p.alias));
    }
    sql
}

/// `SELECT` com `JOIN` pela ligação `relation`: as colunas das duas tabelas e a condição da FK.
/// Autorreferência usa dois aliases da mesma tabela. Erra se a ligação não bate com o mapa.
pub fn join_sql(tables: &[ErTable], relation: &Relation) -> Result<String, ErError> {
    let names = index(tables);
    let (from, to) = link_ends(tables, &names, relation)?;
    let aliases = aliases(&[tables[from].name.as_str(), tables[to].name.as_str()]);
    let pieces = [
        Piece { table: &tables[from], alias: aliases[0].clone() },
        Piece { table: &tables[to], alias: aliases[1].clone() },
    ];
    let on = on_clause(relation, &pieces[0], &pieces[1]);
    Ok(render(&pieces, &[0, 1], &[(1, on)]))
}

/// Vizinhança do grafo das ligações válidas, sem autorreferência, com o custo de cada uma.
fn graph(tables: &[ErTable], names: &HashMap<&str, usize>, relations: &[Relation]) -> Adj {
    let mut adj: Adj = vec![vec![]; tables.len()];
    for (pos, r) in relations.iter().enumerate() {
        let Ok((a, b)) = link_ends(tables, names, r) else { continue };
        if a != b {
            let cost = edge_cost(r.origin);
            adj[a].push((b, pos, cost));
            adj[b].push((a, pos, cost));
        }
    }
    adj
}

/// Caminhos mínimos a partir da árvore: o custo de cada tabela (`None` se inalcançável) e, para
/// cada uma, `(anterior, posição da ligação)`.
struct Paths {
    dist: Vec<Option<Cost>>,
    prev: Vec<Option<(usize, usize)>>,
}

/// Caminho mínimo de qualquer tabela da árvore (`tree`) até cada tabela. A fila ordena por
/// `(custo, tabela)`, então em empate o resultado é sempre o mesmo.
fn shortest(adj: &Adj, tree: &[bool]) -> Paths {
    let mut dist: Vec<Option<Cost>> = vec![None; adj.len()];
    let mut prev: Vec<Option<(usize, usize)>> = vec![None; adj.len()];
    let mut heap = BinaryHeap::new();
    for (v, &in_tree) in tree.iter().enumerate() {
        if in_tree {
            dist[v] = Some([0; 4]);
            heap.push(Reverse(([0; 4], v)));
        }
    }
    while let Some(Reverse((d, v))) = heap.pop() {
        if dist[v] != Some(d) {
            continue;
        }
        for &(u, pos, cost) in &adj[v] {
            let nd = add(d, cost);
            if dist[u].is_none_or(|old| nd < old) {
                dist[u] = Some(nd);
                prev[u] = Some((v, pos));
                heap.push(Reverse((nd, u)));
            }
        }
    }
    Paths { dist, prev }
}

/// `SELECT` com `JOIN`s entre as tabelas `chosen`, pelo caminho mais curto no grafo de ligações.
/// As colunas são só as das tabelas escolhidas; as de passagem entram só nos `JOIN`. Repetidas
/// contam uma vez. Erra se houver menos de duas, se alguma não existir ou se alguma não tiver
/// caminho até a primeira (o erro nomeia todas as inalcançáveis).
pub fn path_sql(tables: &[ErTable], relations: &[Relation], chosen: &[&str]) -> Result<String, ErError> {
    let names = index(tables);
    let mut picked: Vec<usize> = vec![];
    for &name in chosen {
        let &i = names.get(name).ok_or_else(|| ErError::UnknownTable(name.to_string()))?;
        if !picked.contains(&i) {
            picked.push(i);
        }
    }
    if picked.len() < 2 {
        return Err(ErError::TooFew);
    }
    let adj = graph(tables, &names, relations);
    let mut tree = vec![false; tables.len()];
    tree[picked[0]] = true;

    // (tabela nova, posição da ligação, tabela já na árvore), na ordem em que entram
    let mut steps: Vec<(usize, usize, usize)> = vec![];
    loop {
        let Paths { dist, prev } = shortest(&adj, &tree);
        let missing: Vec<usize> = picked.iter().copied().filter(|&t| !tree[t]).collect();
        let Some(target) = missing.iter().copied().min_by_key(|&t| dist[t]) else { break };
        let unreachable: Vec<String> =
            missing.iter().filter(|&&t| dist[t].is_none()).map(|&t| format!("`{}`", tables[t].name)).collect();
        if !unreachable.is_empty() {
            return Err(ErError::NoPath(unreachable.join(", ")));
        }
        // do alvo de volta até a árvore; na ordem inversa, cada passo já tem o pai dentro
        let mut path = vec![];
        let mut v = target;
        while !tree[v] {
            let Some((p, pos)) = prev[v] else { return Err(ErError::NoPath(format!("`{}`", tables[v].name))) };
            path.push((v, pos, p));
            v = p;
        }
        for (node, pos, parent) in path.into_iter().rev() {
            tree[node] = true;
            steps.push((node, pos, parent));
        }
    }

    // a peça 0 é a primeira escolhida; a peça k+1 é o k-ésimo passo
    let mut order = vec![picked[0]];
    order.extend(steps.iter().map(|s| s.0));
    let order_names: Vec<&str> = order.iter().map(|&t| tables[t].name.as_str()).collect();
    let aliases = aliases(&order_names);
    let piece_of: HashMap<usize, usize> = order.iter().enumerate().map(|(k, &t)| (t, k)).collect();
    let pieces: Vec<Piece> = order.iter().zip(aliases).map(|(&t, alias)| Piece { table: &tables[t], alias }).collect();
    let joins: Vec<(usize, String)> = steps
        .iter()
        .enumerate()
        .map(|(k, &(_, pos, _))| {
            let r = &relations[pos];
            let from = piece_of[&names[r.from.as_str()]];
            let to = piece_of[&names[r.to.as_str()]];
            (k + 1, on_clause(r, &pieces[from], &pieces[to]))
        })
        .collect();
    let selected: Vec<usize> = picked.iter().map(|t| piece_of[t]).collect();
    Ok(render(&pieces, &selected, &joins))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::er::fixtures::{col, link, pk, table};
    use crate::sql::{JoinLink, join_links, statements};

    fn clientes_pedidos() -> (Vec<ErTable>, Relation) {
        let tables = vec![
            table("clientes", vec![pk("id", "int"), col("nome", "varchar(80)")]),
            table("pedidos", vec![pk("id", "int"), col("cliente_id", "int")]),
        ];
        (tables, link("pedidos", &["cliente_id"], "clientes", &["id"], Origin::Declared))
    }

    #[test]
    fn join_com_as_colunas_das_duas_tabelas() {
        let (tables, r) = clientes_pedidos();
        assert_eq!(
            join_sql(&tables, &r).unwrap(),
            "SELECT `p`.`id`, `p`.`cliente_id`, `c`.`id`, `c`.`nome`\n\
             FROM `pedidos` AS `p`\n\
             JOIN `clientes` AS `c` ON `c`.`id` = `p`.`cliente_id`"
        );
    }

    #[test]
    fn join_com_fk_composta_em_uma_condicao() {
        let tables = vec![
            table("reservas", vec![pk("a", "int"), pk("b", "int")]),
            table("itens", vec![pk("id", "int"), col("x", "int"), col("y", "int")]),
        ];
        let r = link("itens", &["x", "y"], "reservas", &["a", "b"], Origin::Inferred(Confidence::High));
        let sql = join_sql(&tables, &r).unwrap();
        assert!(sql.ends_with("JOIN `reservas` AS `r` ON `r`.`a` = `i`.`x` AND `r`.`b` = `i`.`y`"), "{sql}");
    }

    #[test]
    fn autorreferencia_usa_dois_aliases() {
        let tables = vec![table("funcionarios", vec![pk("id", "int"), col("gerente_id", "int")])];
        let r = link("funcionarios", &["gerente_id"], "funcionarios", &["id"], Origin::Declared);
        assert_eq!(
            join_sql(&tables, &r).unwrap(),
            "SELECT `f`.`id`, `f`.`gerente_id`, `f2`.`id`, `f2`.`gerente_id`\n\
             FROM `funcionarios` AS `f`\n\
             JOIN `funcionarios` AS `f2` ON `f2`.`id` = `f`.`gerente_id`"
        );
    }

    #[test]
    fn nomes_dificeis_ficam_entre_crases_e_em_uma_instrucao() {
        // crase, espaço, `<`, `&`, `;`, `--` e Unicode nos nomes
        let tables = vec![
            table("cli`ente <&>", vec![pk("id ;", "int")]),
            table("pedido -- ação;", vec![col("cli ente", "int"), col("ação ;", "int")]),
        ];
        let r = link("pedido -- ação;", &["cli ente"], "cli`ente <&>", &["id ;"], Origin::Declared);
        let sql = join_sql(&tables, &r).unwrap();
        assert!(
            sql.starts_with("SELECT `p`.`cli ente`, `p`.`ação ;`, `c`.`id ;`\nFROM `pedido -- ação;` AS `p`"),
            "{sql}"
        );
        assert!(sql.ends_with("JOIN `cli``ente <&>` AS `c` ON `c`.`id ;` = `p`.`cli ente`"), "{sql}");
        assert_eq!(statements(&sql).map(|v| v.len()), Ok(1));
        // o SQL gerado é lido de volta pela mesma regra de ligações da grade
        let links = join_links(&sql);
        let want = JoinLink { column: 0, db: None, table: "cli`ente <&>".into(), ref_column: "id ;".into() };
        assert!(links.contains(&want), "{links:?}");
    }

    #[test]
    fn join_com_ligacao_invalida_erra_sem_gerar_sql() {
        let (tables, _) = clientes_pedidos();
        let sem_tabela = link("pedidos", &["cliente_id"], "fantasma", &["id"], Origin::Declared);
        assert_eq!(join_sql(&tables, &sem_tabela), Err(ErError::UnknownTable("fantasma".into())));
        let sem_coluna = link("pedidos", &["nada"], "clientes", &["id"], Origin::Declared);
        assert_eq!(
            join_sql(&tables, &sem_coluna),
            Err(ErError::UnknownColumn { table: "pedidos".into(), column: "nada".into() })
        );
        let tamanhos = link("pedidos", &["cliente_id"], "clientes", &["id", "nome"], Origin::Declared);
        assert_eq!(join_sql(&tables, &tamanhos), Err(ErError::BadLink("pedidos".into())));
        let vazia = link("pedidos", &[], "clientes", &[], Origin::Declared);
        assert_eq!(join_sql(&tables, &vazia), Err(ErError::BadLink("pedidos".into())));
    }

    /// Mapa de cadeia: clientes ← pedidos ← itens, com FK declarada.
    fn cadeia() -> (Vec<ErTable>, Vec<Relation>) {
        let tables = vec![
            table("clientes", vec![pk("id", "int")]),
            table("pedidos", vec![pk("id", "int"), col("cliente_id", "int")]),
            table("itens", vec![pk("id", "int"), col("pedido_id", "int")]),
        ];
        let relations = vec![
            link("pedidos", &["cliente_id"], "clientes", &["id"], Origin::Declared),
            link("itens", &["pedido_id"], "pedidos", &["id"], Origin::Declared),
        ];
        (tables, relations)
    }

    #[test]
    fn caminho_passa_pelas_tabelas_de_ligacao() {
        let (tables, relations) = cadeia();
        assert_eq!(
            path_sql(&tables, &relations, &["clientes", "itens"]).unwrap(),
            "SELECT `c`.`id`, `i`.`id`, `i`.`pedido_id`\n\
             FROM `clientes` AS `c`\n\
             JOIN `pedidos` AS `p` ON `c`.`id` = `p`.`cliente_id`\n\
             JOIN `itens` AS `i` ON `p`.`id` = `i`.`pedido_id`"
        );
        // a ordem da escolha troca a raiz, mas o caminho e cada condição são os mesmos
        assert_eq!(
            path_sql(&tables, &relations, &["itens", "clientes"]).unwrap(),
            "SELECT `i`.`id`, `i`.`pedido_id`, `c`.`id`\n\
             FROM `itens` AS `i`\n\
             JOIN `pedidos` AS `p` ON `p`.`id` = `i`.`pedido_id`\n\
             JOIN `clientes` AS `c` ON `c`.`id` = `p`.`cliente_id`"
        );
    }

    #[test]
    fn caminho_mais_curto_vence_o_mais_longo_mesmo_deduzido() {
        let (tables, mut relations) = cadeia();
        relations.push(link("itens", &["pedido_id"], "clientes", &["id"], Origin::Inferred(Confidence::Low)));
        let sql = path_sql(&tables, &relations, &["clientes", "itens"]).unwrap();
        assert_eq!(sql.matches("JOIN").count(), 1, "{sql}");
        assert!(sql.ends_with("JOIN `itens` AS `i` ON `c`.`id` = `i`.`pedido_id`"), "{sql}");
    }

    #[test]
    fn com_mesmo_tamanho_a_declarada_vence_a_deduzida() {
        let tables = vec![
            table("a", vec![pk("id", "int")]),
            table("b", vec![pk("id", "int"), col("a_id", "int")]),
            table("x", vec![pk("id", "int"), col("a_id", "int"), col("c_id", "int")]),
            table("c", vec![pk("id", "int")]),
        ];
        // caminho 1: a–b–c, só declarado; caminho 2: a–x–c, com a–x deduzida
        let relations = vec![
            link("x", &["a_id"], "a", &["id"], Origin::Inferred(Confidence::High)),
            link("x", &["c_id"], "c", &["id"], Origin::Declared),
            link("b", &["a_id"], "a", &["id"], Origin::Declared),
            link("b", &["id"], "c", &["id"], Origin::Declared),
        ];
        let sql = path_sql(&tables, &relations, &["a", "c"]).unwrap();
        assert!(sql.contains("JOIN `b` AS `b`"), "{sql}");
        assert!(!sql.contains("`x`"), "{sql}");
    }

    #[test]
    fn com_declarada_no_mesmo_par_usa_a_declarada() {
        let tables = vec![
            table("clientes", vec![pk("id", "int"), col("codigo", "int")]),
            table("pedidos", vec![pk("id", "int"), col("cliente_id", "int"), col("cliente_codigo", "int")]),
        ];
        // a deduzida vem primeiro na lista: a declarada ainda vence
        let relations = vec![
            link("pedidos", &["cliente_codigo"], "clientes", &["codigo"], Origin::Inferred(Confidence::High)),
            link("pedidos", &["cliente_id"], "clientes", &["id"], Origin::Declared),
        ];
        let sql = path_sql(&tables, &relations, &["clientes", "pedidos"]).unwrap();
        assert!(sql.ends_with("ON `c`.`id` = `p`.`cliente_id`"), "{sql}");
    }

    #[test]
    fn confianca_mais_alta_vence_quando_nao_ha_declarada() {
        let tables = vec![
            table("a", vec![pk("id", "int")]),
            table("b", vec![pk("id", "int")]),
            table("x", vec![pk("id", "int")]),
            table("c", vec![pk("id", "int")]),
        ];
        // a–b–c com confiança baixa nas duas pontas; a–x–c com alta nas duas
        let relations = vec![
            link("b", &["id"], "a", &["id"], Origin::Inferred(Confidence::Low)),
            link("b", &["id"], "c", &["id"], Origin::Inferred(Confidence::Low)),
            link("x", &["id"], "a", &["id"], Origin::Inferred(Confidence::High)),
            link("x", &["id"], "c", &["id"], Origin::Inferred(Confidence::High)),
        ];
        let sql = path_sql(&tables, &relations, &["a", "c"]).unwrap();
        assert!(sql.contains("JOIN `x` AS `x`"), "{sql}");
    }

    #[test]
    fn ciclo_e_autorreferencia_nao_atrapalham() {
        let tables = vec![
            table("a", vec![pk("id", "int"), col("b_id", "int")]),
            table("b", vec![pk("id", "int"), col("c_id", "int")]),
            table("c", vec![pk("id", "int"), col("a_id", "int"), col("pai_id", "int")]),
        ];
        let relations = vec![
            link("a", &["b_id"], "b", &["id"], Origin::Declared),
            link("b", &["c_id"], "c", &["id"], Origin::Declared),
            link("c", &["a_id"], "a", &["id"], Origin::Declared),
            link("c", &["pai_id"], "c", &["id"], Origin::Declared),
        ];
        assert_eq!(
            path_sql(&tables, &relations, &["a", "c"]).unwrap(),
            "SELECT `a`.`id`, `a`.`b_id`, `c`.`id`, `c`.`a_id`, `c`.`pai_id`\n\
             FROM `a` AS `a`\n\
             JOIN `c` AS `c` ON `a`.`id` = `c`.`a_id`"
        );
    }

    #[test]
    fn tabela_repetida_conta_uma_vez_e_pouco_erra() {
        let (tables, relations) = cadeia();
        assert_eq!(path_sql(&tables, &relations, &["clientes", "clientes"]), Err(ErError::TooFew));
        assert_eq!(path_sql(&tables, &relations, &[]), Err(ErError::TooFew));
        assert_eq!(path_sql(&tables, &relations, &["itens"]), Err(ErError::TooFew));
        assert_eq!(
            path_sql(&tables, &relations, &["clientes", "fantasma"]),
            Err(ErError::UnknownTable("fantasma".into()))
        );
    }

    #[test]
    fn sem_caminho_nomeia_todas_as_tabelas_inalcancaveis() {
        let (mut tables, relations) = cadeia();
        tables.push(table("isolada 1", vec![pk("id", "int")]));
        tables.push(table("isolada <2>", vec![pk("id", "int")]));
        let err = path_sql(&tables, &relations, &["clientes", "isolada 1", "itens", "isolada <2>"]).unwrap_err();
        assert_eq!(err, ErError::NoPath("`isolada 1`, `isolada <2>`".into()));
    }

    #[test]
    fn nomes_dificeis_no_caminho() {
        let tables = vec![
            table("ação ç", vec![pk("id", "int")]),
            table("ponte`x", vec![pk("id", "int"), col("ação_id", "int")]),
            table("<&>", vec![pk("id", "int"), col("ponte x", "int")]),
        ];
        let relations = vec![
            link("ponte`x", &["ação_id"], "ação ç", &["id"], Origin::Declared),
            link("<&>", &["ponte x"], "ponte`x", &["id"], Origin::Declared),
        ];
        let sql = path_sql(&tables, &relations, &["ação ç", "<&>"]).unwrap();
        assert!(sql.contains("FROM `ação ç` AS `a`"), "{sql}");
        assert!(sql.contains("JOIN `ponte``x` AS `p` ON `a`.`id` = `p`.`ação_id`"), "{sql}");
        // `<&>` não tem letra ASCII: o alias cai no `t`
        assert!(sql.contains("JOIN `<&>` AS `t` ON `p`.`id` = `t`.`ponte x`"), "{sql}");
        assert_eq!(statements(&sql).map(|v| v.len()), Ok(1));
    }
}
