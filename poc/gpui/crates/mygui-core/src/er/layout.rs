//! Layout automático do mapa: onde fica cada cartão (título e colunas), sem sobreposição e com as
//! tabelas ligadas perto umas das outras. Não há aleatoriedade nem ordem de `HashMap`: a mesma
//! entrada dá sempre o mesmo layout.
//!
//! Cada componente ligado vira camadas por distância (BFS) a partir da tabela mais ligada. Cada
//! camada é ordenada pela média das posições dos vizinhos na camada anterior, e quebrada em colunas
//! de no máximo `max(MIN_PER_COLUMN, √(2n))` cartões, com `n` tabelas no componente: um hub com 200
//! vizinhos não vira uma torre, e um componente grande não vira uma faixa de dezenas de colunas.
//! Os componentes são empacotados em faixas; as tabelas sem ligação vão numa grade à parte, abaixo.
//! Sobreposição não acontece por construção: cada bloco ocupa a sua faixa ou a sua coluna.
use std::cmp::Reverse;
use std::collections::BTreeSet;

use super::{ErTable, Relation, column_label, ends, index};

/// Altura do título de um cartão.
pub const CARD_HEADER_HEIGHT: u32 = 28;
/// Altura de cada linha de coluna.
pub const CARD_ROW_HEIGHT: u32 = 20;
/// Largura estimada de um caractere, com folga para a fonte do título (negrito).
const CHAR_WIDTH: u32 = 9;
const CARD_PADDING: u32 = 12;
const MIN_CARD_WIDTH: u32 = 140;
/// Caracteres reservados à direita do texto da coluna, para os marcadores `PK` e `FK` (no SVG; na
/// tela o marcador `PK`/`IX` fica à esquerda, dentro dessa mesma folga).
const KEY_MARKERS: u32 = 8;
/// Espaço entre colunas de cartões.
const GAP_X: u32 = 64;
/// Espaço entre cartões empilhados numa coluna.
const GAP_Y: u32 = 24;
/// Espaço entre componentes e entre a grade de soltas e o resto.
const GAP_GROUP: u32 = 56;
/// Mínimo de cartões numa coluna de camada. Componentes maiores ganham colunas maiores, para o
/// bloco ficar perto de quadrado (ver `layout`).
const MIN_PER_COLUMN: usize = 10;

/// Retângulo de um cartão, em pixels do layout (origem no canto superior esquerdo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Card {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Cartões de um mapa. `cards[i]` é o cartão de `tables[i]`; `width` e `height` cobrem todos.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Layout {
    pub cards: Vec<Card>,
    pub width: u32,
    pub height: u32,
}

/// Um componente já arranjado: `(tabela, x, y)` relativos à origem do bloco.
struct Block {
    /// Menor índice do componente, usado para desempatar a ordem dos blocos.
    first: usize,
    items: Vec<(usize, u32, u32)>,
    width: u32,
    height: u32,
}

/// Layout de `tables` com as `relations` entre elas. Ligações com ponta fora de `tables` e
/// autorreferências não influem na posição.
pub fn layout(tables: &[ErTable], relations: &[Relation]) -> Layout {
    let names = index(tables);
    let n = tables.len();
    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    for (_, a, b) in ends(&names, relations) {
        if a != b {
            adj[a].insert(b);
            adj[b].insert(a);
        }
    }
    let sizes: Vec<(u32, u32)> = tables.iter().map(card_size).collect();
    let mut seen = vec![false; n];
    let mut depth = vec![usize::MAX; n];
    let mut pos = vec![0usize; n];
    let mut linked: Vec<Block> = vec![];
    let mut solo: Vec<usize> = vec![];
    for start in 0..n {
        if seen[start] {
            continue;
        }
        let members = component(start, &adj, &mut seen);
        if members.len() == 1 {
            solo.push(start);
            continue;
        }
        let Some(root) = members.iter().copied().max_by_key(|&v| (adj[v].len(), Reverse(v))) else { continue };
        let mut layers = bfs_layers(root, &adj, &mut depth);
        order_layers(&mut layers, &adj, &depth, &mut pos);
        let per_column = MIN_PER_COLUMN.max((2 * members.len()).isqrt());
        linked.push(arrange(&layers, &sizes, start, per_column));
    }

    let mut cards = vec![Card::default(); n];
    // componentes maiores primeiro, depois o índice: a ordem não depende de sorteio nem de HashMap
    linked.sort_by_key(|b| (Reverse(b.items.len()), b.first));
    let area: u64 = linked.iter().map(|b| u64::from(b.width) * u64::from(b.height)).sum();
    let widest = linked.iter().map(|b| b.width).max().unwrap_or(0);
    let target = widest.max(as_u32_saturating(area.isqrt()));
    let (mut x, mut y, mut shelf) = (0u32, 0u32, 0u32);
    for b in &linked {
        if x > 0 && x.saturating_add(b.width) > target {
            y = y.saturating_add(shelf).saturating_add(GAP_GROUP);
            x = 0;
            shelf = 0;
        }
        for &(v, dx, dy) in &b.items {
            cards[v] = Card { x: x.saturating_add(dx), y: y.saturating_add(dy), width: sizes[v].0, height: sizes[v].1 };
        }
        x = x.saturating_add(b.width).saturating_add(GAP_GROUP);
        shelf = shelf.max(b.height);
    }
    if !solo.is_empty() {
        let base_y = if linked.is_empty() { 0 } else { y.saturating_add(shelf).saturating_add(GAP_GROUP * 2) };
        place_grid(&solo, &sizes, base_y, &mut cards);
    }

    let width = cards.iter().map(|c| c.x.saturating_add(c.width)).max().unwrap_or(0);
    let height = cards.iter().map(|c| c.y.saturating_add(c.height)).max().unwrap_or(0);
    Layout { cards, width, height }
}

/// Tamanho do cartão: a maior linha (nome da tabela, ou coluna com a reserva dos marcadores) e a
/// altura pelo número de colunas.
fn card_size(t: &ErTable) -> (u32, u32) {
    let longest = t
        .columns
        .iter()
        .map(|c| as_u32_saturating(column_label(c).chars().count()).saturating_add(KEY_MARKERS))
        .chain([as_u32_saturating(t.name.chars().count())])
        .max()
        .unwrap_or(0);
    let width = longest.saturating_mul(CHAR_WIDTH).saturating_add(2 * CARD_PADDING).max(MIN_CARD_WIDTH);
    let rows = CARD_ROW_HEIGHT.saturating_mul(as_u32_saturating(t.columns.len()));
    let height = CARD_HEADER_HEIGHT.saturating_add(rows).saturating_add(CARD_PADDING);
    (width, height)
}

fn as_u32_saturating<T: TryInto<u32>>(n: T) -> u32 {
    n.try_into().unwrap_or(u32::MAX)
}

/// Tabelas soltas numa grade de `ceil(sqrt(n))` colunas. Cada coluna tem a largura da maior, e cada
/// linha a altura da maior, para que nenhum cartão encoste no outro.
fn place_grid(solo: &[usize], sizes: &[(u32, u32)], base_y: u32, cards: &mut [Card]) {
    let count = solo.len();
    let mut cols = count.isqrt();
    if cols * cols < count {
        cols += 1;
    }
    let rows = count.div_ceil(cols);
    let mut col_w = vec![0u32; cols];
    let mut row_h = vec![0u32; rows];
    for (k, &v) in solo.iter().enumerate() {
        col_w[k % cols] = col_w[k % cols].max(sizes[v].0);
        row_h[k / cols] = row_h[k / cols].max(sizes[v].1);
    }
    let col_x = starts(&col_w, GAP_X);
    let row_y = starts(&row_h, GAP_Y);
    for (k, &v) in solo.iter().enumerate() {
        cards[v] = Card {
            x: col_x[k % cols],
            y: base_y.saturating_add(row_y[k / cols]),
            width: sizes[v].0,
            height: sizes[v].1,
        };
    }
}

/// Início de cada faixa de `sizes`, com `gap` entre elas.
fn starts(sizes: &[u32], gap: u32) -> Vec<u32> {
    let mut out = Vec::with_capacity(sizes.len());
    let mut at = 0u32;
    for s in sizes {
        out.push(at);
        at = at.saturating_add(*s).saturating_add(gap);
    }
    out
}

/// Vértices do componente que começa em `start` (BFS), marcando-os como vistos.
fn component(start: usize, adj: &[BTreeSet<usize>], seen: &mut [bool]) -> Vec<usize> {
    seen[start] = true;
    let mut members = vec![start];
    let mut i = 0;
    while i < members.len() {
        let v = members[i];
        i += 1;
        for &u in &adj[v] {
            if !seen[u] {
                seen[u] = true;
                members.push(u);
            }
        }
    }
    members
}

/// Camadas por distância a partir de `root`. Grava a distância em `depth`; a ordem dentro de cada
/// camada ainda é a de descoberta.
fn bfs_layers(root: usize, adj: &[BTreeSet<usize>], depth: &mut [usize]) -> Vec<Vec<usize>> {
    depth[root] = 0;
    let mut layers = vec![vec![root]];
    loop {
        let d = layers.len() - 1;
        let mut next = vec![];
        for &v in &layers[d] {
            for &u in &adj[v] {
                if depth[u] == usize::MAX {
                    depth[u] = d + 1;
                    next.push(u);
                }
            }
        }
        if next.is_empty() {
            return layers;
        }
        layers.push(next);
    }
}

/// Ordena cada camada pela média das posições dos vizinhos da camada anterior (empate pelo índice)
/// e grava em `pos` a posição de cada vértice dentro da sua camada.
fn order_layers(layers: &mut [Vec<usize>], adj: &[BTreeSet<usize>], depth: &[usize], pos: &mut [usize]) {
    for (d, layer) in layers.iter_mut().enumerate() {
        if d == 0 {
            pos[layer[0]] = 0;
            continue;
        }
        let mut keyed: Vec<(f64, usize)> = layer
            .iter()
            .map(|&v| {
                let (sum, count) = adj[v]
                    .iter()
                    .filter(|&&u| depth[u] == d - 1)
                    .fold((0usize, 0usize), |(s, c), &u| (s + pos[u], c + 1));
                let key = if count == 0 { 0.0 } else { sum as f64 / count as f64 };
                (key, v)
            })
            .collect();
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        for (slot, (_, v)) in layer.iter_mut().zip(keyed) {
            *slot = v;
        }
        for (i, &v) in layer.iter().enumerate() {
            pos[v] = i;
        }
    }
}

/// Coloca as camadas (já ordenadas) em colunas de até `per_column` cartões: cada camada vira uma
/// ou mais colunas, da esquerda para a direita, com os cartões empilhados.
fn arrange(layers: &[Vec<usize>], sizes: &[(u32, u32)], first: usize, per_column: usize) -> Block {
    let mut items = vec![];
    let mut x = 0u32;
    let mut height = 0u32;
    for column in layers.iter().flat_map(|layer| layer.chunks(per_column)) {
        let mut y = 0u32;
        let mut col_w = 0u32;
        for &v in column {
            items.push((v, x, y));
            y = y.saturating_add(sizes[v].1).saturating_add(GAP_Y);
            col_w = col_w.max(sizes[v].0);
        }
        height = height.max(y.saturating_sub(GAP_Y));
        x = x.saturating_add(col_w).saturating_add(GAP_X);
    }
    Block { first, items, width: x.saturating_sub(GAP_X), height }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::er::Origin;
    use crate::er::fixtures::{col, link, pk, table};

    fn overlaps(a: Card, b: Card) -> bool {
        a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
    }

    /// Mapa sintético de `n` tabelas, com `links` ligações deterministas (sem repetir par no meio).
    fn synthetic(n: usize, links: usize) -> (Vec<ErTable>, Vec<Relation>) {
        let tables: Vec<ErTable> = (0..n)
            .map(|i| {
                table(&format!("t{i}"), vec![pk("id", "int"), col(&format!("ref_{i}"), "int"), col("x", "varchar(9)")])
            })
            .collect();
        let relations = (0..links)
            .map(|k| {
                let from = k % n;
                let to = (from * 7 + k / n + 1) % n;
                link(&format!("t{from}"), &["id"], &format!("t{to}"), &["id"], Origin::Declared)
            })
            .collect();
        (tables, relations)
    }

    #[test]
    fn mapa_vazio_tem_tamanho_zero_e_nenhum_cartao() {
        assert_eq!(layout(&[], &[]), Layout::default());
    }

    #[test]
    fn cartao_cabe_no_nome_e_nas_colunas() {
        let long = "usuário_com_nome_grande_<&>_ação";
        let tables = vec![table(long, vec![col("coluna com espaço e `crase`", "enum('a','b','c')")])];
        let l = layout(&tables, &[]);
        let card = l.cards[0];
        let title = long.chars().count() as u32 * CHAR_WIDTH;
        assert!(card.width >= title + 2 * CARD_PADDING);
        assert_eq!(card.height, CARD_HEADER_HEIGHT + CARD_ROW_HEIGHT + CARD_PADDING);
        assert_eq!((l.width, l.height), (card.width, card.height));
    }

    #[test]
    fn tipo_longo_nao_alarga_o_cartao() {
        // a tela desenha o tipo base: `enum(...)` longo ocupa a mesma largura que `enum`
        let curto = vec![table("pedidos", vec![col("status", "enum")])];
        let longo =
            vec![table("pedidos", vec![col("status", "enum('pendente','em_andamento','concluido','cancelado')")])];
        assert_eq!(layout(&curto, &[]).cards[0].width, layout(&longo, &[]).cards[0].width);
    }

    #[test]
    fn cartoes_do_mapa_grande_nao_se_sobrepoem() {
        let (tables, relations) = synthetic(500, 1000);
        let l = layout(&tables, &relations);
        assert_eq!(l.cards.len(), 500);
        for (i, a) in l.cards.iter().enumerate() {
            assert!(a.x + a.width <= l.width && a.y + a.height <= l.height, "cartão {i} fora do quadro");
            for b in &l.cards[i + 1..] {
                assert!(!overlaps(*a, *b), "{a:?} sobrepõe {b:?}");
            }
        }
    }

    #[test]
    fn soltas_ficam_abaixo_das_ligadas() {
        let (mut tables, relations) = synthetic(6, 6);
        tables.extend((0..5).map(|i| table(&format!("solta{i}"), vec![pk("id", "int")])));
        let l = layout(&tables, &relations);
        let linked_bottom = l.cards[..6].iter().map(|c| c.y + c.height).max().unwrap_or(0);
        for card in &l.cards[6..] {
            assert!(card.y >= linked_bottom + GAP_GROUP, "solta colada às ligadas: {card:?}");
        }
        // a grade de soltas também não se sobrepõe
        for (i, a) in l.cards[6..].iter().enumerate() {
            for b in &l.cards[6 + i + 1..] {
                assert!(!overlaps(*a, *b));
            }
        }
    }

    #[test]
    fn ligadas_ficam_mais_perto_que_a_media_dos_pares() {
        // duas cadeias de 12 tabelas, sem ligação entre elas
        let mut tables = vec![];
        let mut relations = vec![];
        let mut rel_pairs = vec![];
        for chain in 0..2 {
            for i in 0..12 {
                tables.push(table(&format!("c{chain}_{i}"), vec![pk("id", "int"), col("p_id", "int")]));
            }
            for i in 1..12 {
                relations.push(link(
                    &format!("c{chain}_{i}"),
                    &["p_id"],
                    &format!("c{chain}_{}", i - 1),
                    &["id"],
                    Origin::Declared,
                ));
                rel_pairs.push((chain * 12 + i, chain * 12 + i - 1));
            }
        }
        let l = layout(&tables, &relations);
        let centre = |c: Card| ((c.x + c.width / 2) as i64, (c.y + c.height / 2) as i64);
        let dist = |a: usize, b: usize| {
            let (p, q) = (centre(l.cards[a]), centre(l.cards[b]));
            (p.0 - q.0).abs() + (p.1 - q.1).abs()
        };
        // média sobre os pares de uma mesma cadeia (ligados ou não) contra a média só das ligações
        let same_chain: Vec<(usize, usize)> =
            (0..24).flat_map(|a| (a + 1..24).map(move |b| (a, b))).filter(|&(a, b)| (a < 12) == (b < 12)).collect();
        let all: i64 = same_chain.iter().map(|&(a, b)| dist(a, b)).sum();
        let avg_all = all / same_chain.len() as i64;
        let rel: Vec<i64> = rel_pairs.iter().map(|&(a, b)| dist(a, b)).collect();
        let avg_rel = rel.iter().sum::<i64>() / rel.len() as i64;
        assert!(avg_rel < avg_all, "ligadas {avg_rel} não ficam mais perto que os pares {avg_all}");
    }

    #[test]
    fn hub_com_200_vizinhos_nao_vira_torre() {
        // 200 tabelas apontam para `hub`: a camada de 200 cartões é quebrada em poucas colunas
        let mut tables = vec![table("hub", vec![pk("id", "int")])];
        let mut relations = vec![];
        for i in 0..200 {
            tables.push(table(&format!("folha{i}"), vec![pk("id", "int"), col("hub_id", "int")]));
            relations.push(link(&format!("folha{i}"), &["hub_id"], "hub", &["id"], Origin::Declared));
        }
        let l = layout(&tables, &relations);
        let leaves = &l.cards[1..];
        let mut xs: Vec<u32> = leaves.iter().map(|c| c.x).collect();
        xs.sort_unstable();
        xs.dedup();
        assert!(xs.len() <= 10, "{} colunas de folhas", xs.len());
        assert!(l.height <= 3 * l.width, "bloco alto demais: {}x{}", l.width, l.height);
        for (i, a) in l.cards.iter().enumerate() {
            for b in &l.cards[i + 1..] {
                assert!(!overlaps(*a, *b));
            }
        }
    }

    #[test]
    fn mapa_de_500_tabelas_fica_perto_de_quadrado() {
        let (tables, relations) = synthetic(500, 1000);
        let l = layout(&tables, &relations);
        assert!(l.width <= 3 * l.height && l.height <= 3 * l.width, "{}x{}", l.width, l.height);
    }

    #[test]
    fn mesma_entrada_mesmo_layout() {
        let (tables, relations) = synthetic(120, 200);
        assert_eq!(layout(&tables, &relations), layout(&tables, &relations));
    }

    #[test]
    fn mapa_grande_nao_e_quadratico() {
        // 50 mil tabelas e 100 mil ligações. O limite é folgado de propósito: o teste pega custo
        // quadrático (2,5 bilhões de pares), não variação de relógio da máquina.
        let (tables, relations) = synthetic(50_000, 100_000);
        let started = Instant::now();
        let l = layout(&tables, &relations);
        assert!(started.elapsed().as_secs() < 10, "layout levou {:?}", started.elapsed());
        assert_eq!(l.cards.len(), 50_000);
    }
}
