//! Busca difusa da paleta "Ir para" (Ctrl+P): as letras da busca aparecem no nome, nessa ordem,
//! sem diferenciar caixa. Nome igual vem antes de prefixo, prefixo antes de trecho contínuo e
//! trecho antes de letras soltas; letras soltas valem mais no começo de palavra (`_`, `.`, `-`
//! ou espaço) e em sequência. No empate, o nome mais curto e depois a ordem original.

/// Pontuação de `name` para `query` (já em minúsculas); `None` se não combina.
fn score(query: &[char], lower: &[char]) -> Option<i32> {
    let len = lower.len() as i32;
    if query.is_empty() {
        return Some(0);
    }
    if lower == query {
        return Some(10_000);
    }
    if lower.starts_with(query) {
        return Some(8_000 - len);
    }
    if let Some(pos) = lower.windows(query.len()).position(|w| w == query) {
        let word = pos == 0 || is_sep(lower[pos - 1]);
        return Some(6_000 + if word { 500 } else { 0 } - pos as i32 - len);
    }
    // letras soltas, gulosas: cada uma na primeira posição possível
    let mut total = 3_000 - len;
    let mut at = 0;
    let mut prev: Option<usize> = None;
    for &q in query {
        let i = at + lower[at..].iter().position(|&c| c == q)?;
        if i == 0 || is_sep(lower[i - 1]) {
            total += 30;
        }
        match prev {
            Some(p) if p + 1 == i => total += 20,
            Some(p) => total -= (i - p - 1).min(20) as i32,
            None => total -= i.min(20) as i32,
        }
        prev = Some(i);
        at = i + 1;
    }
    Some(total)
}

fn lower(c: char) -> char {
    if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) }
}

fn is_sep(c: char) -> bool {
    matches!(c, '_' | '.' | '-' | ' ')
}

/// Índices de `names` que combinam com `query`, do melhor para o pior, até `limit`. Busca vazia
/// (ou só espaços) devolve os primeiros na ordem original.
pub fn rank<S: AsRef<str>>(names: &[S], query: &str, limit: usize) -> Vec<usize> {
    let q: Vec<char> = query.trim().chars().map(lower).collect();
    if q.is_empty() {
        return (0..names.len().min(limit)).collect();
    }
    let mut hits = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| {
            let name: Vec<_> = name.as_ref().chars().map(lower).collect();
            score(&q, &name).map(|s| (s, name.len(), i))
        })
        .collect();
    best(&mut hits, limit)
}

/// Nomes normalizados uma vez ao abrir a paleta, para não alocar por objeto em cada tecla.
#[derive(Default)]
pub struct Index {
    names: Vec<Vec<char>>,
}

impl Index {
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        Self { names: names.into_iter().map(|name| name.chars().map(lower).collect()).collect() }
    }

    pub fn rank(&self, query: &str, limit: usize) -> Vec<usize> {
        let query: Vec<_> = query.trim().chars().map(lower).collect();
        if query.is_empty() {
            return (0..self.names.len().min(limit)).collect();
        }
        let mut hits = self
            .names
            .iter()
            .enumerate()
            .filter_map(|(i, name)| score(&query, name).map(|s| (s, name.len(), i)))
            .collect();
        best(&mut hits, limit)
    }
}

fn best(hits: &mut Vec<(i32, usize, usize)>, limit: usize) -> Vec<usize> {
    let by = |a: &(i32, usize, usize), b: &(i32, usize, usize)| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2));
    if hits.len() > limit {
        hits.select_nth_unstable_by(limit, by);
        hits.truncate(limit);
    }
    hits.sort_unstable_by(by);
    hits.iter().map(|&(_, _, i)| i).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names<'a>(all: &'a [&'a str], query: &str) -> Vec<&'a str> {
        rank(all, query, 50).into_iter().map(|i| all[i]).collect()
    }

    #[test]
    fn vazio_mostra_na_ordem_original() {
        assert_eq!(names(&["b", "a", "c"], "  "), ["b", "a", "c"]);
        assert_eq!(rank(&["a", "b", "c"], "", 2), [0, 1]);
    }

    #[test]
    fn igual_prefixo_trecho_e_letras_soltas_nessa_ordem() {
        let all = ["customer_orders", "orders_archive", "orders", "user_order_x", "o_r_d_e_r_s"];
        assert_eq!(names(&all, "orders"), ["orders", "orders_archive", "customer_orders", "o_r_d_e_r_s"]);
    }

    #[test]
    fn sem_diferenciar_caixa_nem_acento_maiusculo() {
        assert_eq!(names(&["Pedidos", "ÁREA"], "pedidos"), ["Pedidos"]);
        assert_eq!(names(&["Pedidos", "ÁREA"], "área"), ["ÁREA"]);
    }

    #[test]
    fn iniciais_de_palavra_combinam() {
        let all = ["sales_order_item", "something_else", "soi"];
        let found = names(&all, "soi");
        assert_eq!(found[0], "soi");
        assert_eq!(found[1], "sales_order_item");
    }

    #[test]
    fn letras_fora_de_ordem_nao_combinam() {
        assert!(names(&["abc"], "cba").is_empty());
        assert!(names(&["abc"], "abcd").is_empty());
    }

    #[test]
    fn limite_fica_com_os_melhores() {
        let all = ["xa", "a", "ya", "za"];
        assert_eq!(names(&all, "a")[0], "a");
        assert_eq!(rank(&all, "a", 1), [1]);
    }

    #[test]
    fn empate_prefere_o_mais_curto() {
        assert_eq!(names(&["users_log", "users"], "use"), ["users", "users_log"]);
    }

    #[test]
    fn desempata_por_caracteres_e_ordem_original() {
        let all = ["aé", "ax"];
        assert_eq!(rank(&all, "a", 2), [0, 1]);
        assert_eq!(Index::new(all).rank("a", 2), [0, 1]);
    }

    #[test]
    fn cinquenta_mil_nomes_respondem() {
        let all: Vec<String> = (0..50_000).map(|i| format!("tabela_{i}_pedido_item")).collect();
        let found = rank(&all, "tpi", 100);
        assert_eq!(found.len(), 100);
    }
}
