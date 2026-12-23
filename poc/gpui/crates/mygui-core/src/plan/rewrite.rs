//! Reescritas sugeridas e conselhos do plano. Especificado por `tests/spec/plan-rewrite.json`;
//! segue o `PlanRewrite` da v1.
//!
//! Cada regra parte de algo que o plano ou o servidor mostram e só reescreve quando o padrão é
//! inequívoco e a consulta nova devolve o mesmo resultado. Confirmar o ganho (rodar `EXPLAIN` na
//! versão nova) é com o app.
use std::sync::OnceLock;

use regex::Regex;

use super::format::fmt_n;
use super::insight::{Aliases, Fix, Insight, Severity, cond_cols, nf, real_name};
use super::model::{Kind, Node, Plan};
use crate::sql::{Token, TokenKind, lex};

/// Linha do `SHOW WARNINGS`: nível, código e mensagem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub level: String,
    pub code: i64,
    pub message: String,
}

/// Servidor que vai rodar a consulta: `flavor` (`MySQL`, `MariaDB`) e `version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub flavor: String,
    pub version: String,
}

/// Uma reescrita. As de ordem de JOIN (`hint`) trazem a ordem esperada das tabelas, que o app
/// confere no plano da consulta nova.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewrite {
    pub id: String,
    pub title: String,
    pub sql: String,
    pub why: String,
    pub caveat: Option<String>,
    pub hint: bool,
    pub expect: Vec<String>,
}

struct Tk<'a> {
    kind: TokenKind,
    v: &'a str,
    pos: usize,
    end: usize,
    /// Profundidade de parênteses.
    d: i32,
    /// Posição do parêntese par.
    mat: Option<usize>,
}

struct Toks<'a> {
    sql: &'a str,
    t: Vec<Tk<'a>>,
}

#[derive(Clone)]
struct Ref {
    q: Option<String>,
    c: String,
    i0: usize,
    i1: usize,
}

struct Edit {
    from: usize,
    to: usize,
    text: String,
}

impl<'a> Toks<'a> {
    fn new(sql: &'a str) -> Self {
        let mut t: Vec<Tk> = lex(sql)
            .into_iter()
            .filter(|t: &Token| t.kind != TokenKind::Comment)
            .map(|t| Tk { kind: t.kind, v: t.text, pos: t.pos, end: t.pos + t.text.len(), d: 0, mat: None })
            .collect();
        let (mut d, mut stack): (i32, Vec<usize>) = (0, Vec::new());
        for i in 0..t.len() {
            if t[i].v == ")" {
                d -= 1;
                if let Some(o) = stack.pop() {
                    t[o].mat = Some(i);
                    t[i].mat = Some(o);
                }
            }
            t[i].d = d;
            if t[i].v == "(" {
                d += 1;
                stack.push(i);
            }
        }
        Toks { sql, t }
    }

    fn at(&self, i: usize) -> Option<&Tk<'a>> {
        self.t.get(i)
    }

    /// Palavra em minúsculas ou vazio.
    fn lw(&self, i: usize) -> String {
        self.at(i).filter(|t| t.kind == TokenKind::Word).map_or(String::new(), |t| t.v.to_lowercase())
    }

    fn is_name(&self, i: usize) -> bool {
        self.at(i).is_some_and(|t| matches!(t.kind, TokenKind::Word | TokenKind::Id))
    }

    fn v(&self, i: usize) -> &str {
        self.at(i).map_or("", |t| t.v)
    }

    fn unq(&self, i: usize) -> String {
        let t = &self.t[i];
        if t.kind == TokenKind::Id { t.v[1..t.v.len() - 1].replace("``", "`") } else { t.v.to_string() }
    }

    /// Coluna ou tabela, com ou sem qualificador: `c`, `t.c`, `` `t`.`c` ``.
    fn reference(&self, i: usize) -> Option<Ref> {
        if !self.is_name(i) || (i > 0 && self.v(i - 1) == ".") {
            return None;
        }
        if self.v(i + 1) == "." && self.is_name(i + 2) {
            return Some(Ref { q: Some(self.unq(i)), c: self.unq(i + 2), i0: i, i1: i + 3 });
        }
        Some(Ref { q: None, c: self.unq(i), i0: i, i1: i + 1 })
    }

    /// Texto original dos tokens `a..=b`.
    fn txt(&self, a: usize, b: usize) -> &'a str {
        &self.sql[self.t[a].pos..self.t[b].end]
    }

    /// Primeiro token no nível de cima com essa palavra.
    fn top(&self, word: &str) -> Option<usize> {
        (0..self.t.len()).find(|&i| self.t[i].d == 0 && self.lw(i) == word)
    }

    fn qualified_outside(&self, a: usize, b: usize, inner: &str) -> bool {
        (a..=b).any(|j| self.is_name(j) && self.v(j + 1) == "." && self.unq(j).to_lowercase() != inner)
    }
}

fn apply(sql: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| std::cmp::Reverse(e.from));
    let mut s = sql.to_string();
    for e in edits {
        s.replace_range(e.from..e.to, &e.text);
    }
    s
}

fn next_day(lit: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^'([0-9]{4})-([0-9]{2})-([0-9]{2})'$").unwrap());
    let c = re.captures(lit)?;
    let (y, m, d): (i64, i64, i64) = (c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?);
    // Anos abaixo de 100 o `Date.UTC` da v1 troca por 19xx: aqui não se reescreve.
    if y < 100 || !(1..=12).contains(&m) {
        return None;
    }
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][m as usize - 1];
    if d < 1 || d > days {
        return None; // data inválida
    }
    let (y, m, d) = if d < days {
        (y, m, d + 1)
    } else if m < 12 {
        (y, m + 1, 1)
    } else {
        (y + 1, 1, 1)
    };
    (y <= 9999).then(|| format!("'{y:04}-{m:02}-{d:02}'"))
}

fn dedup(list: &[String]) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for c in list {
        if !out.contains(&c.as_str()) {
            out.push(c);
        }
    }
    out
}

/// 1. `DATE(col) = 'AAAA-MM-DD'`, `DATE(col) BETWEEN …`, `YEAR(col) = AAAA` viram faixa sobre a coluna.
fn sargable(t: &Toks) -> Option<Rewrite> {
    static YEAR: OnceLock<Regex> = OnceLock::new();
    let year = YEAR.get_or_init(|| Regex::new(r"^[0-9]{4}$").unwrap());
    let (mut edits, mut cols) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < t.t.len() {
        let f = t.lw(i);
        let skip = (f != "date" && f != "year") || t.v(i + 1) != "(" || (i > 0 && t.v(i - 1) == ".");
        let Some(c) = (!skip).then(|| t.reference(i + 2)).flatten().filter(|c| t.v(c.i1) == ")") else {
            i += 1;
            continue;
        };
        let col = t.txt(c.i0, c.i1 - 1);
        let j = c.i1 + 1;
        let op = t.at(j);
        let literal = |k: usize| t.at(k).filter(|x| x.kind == TokenKind::Str).map(|x| x.v);
        let range = if f == "date"
            && op.is_some_and(|o| o.v == "=")
            && let Some(lit) = literal(j + 1)
            && let Some(hi) = next_day(lit)
        {
            Some((lit.to_string(), hi, j + 1))
        } else if f == "date"
            && t.lw(j) == "between"
            && t.lw(j + 2) == "and"
            && let (Some(a), Some(b)) = (literal(j + 1), literal(j + 3))
            && next_day(a).is_some()
            && let Some(hi) = next_day(b)
        {
            Some((a.to_string(), hi, j + 3))
        } else if f == "year"
            && op.is_some_and(|o| o.v == "=")
            && let Some(num) = t.at(j + 1).filter(|x| x.kind == TokenKind::Num && year.is_match(x.v))
            && let Ok(y) = num.v.parse::<u32>()
        {
            Some((format!("'{}-01-01'", num.v), format!("'{}-01-01'", y + 1), j + 1))
        } else {
            None
        };
        let Some((lo, hi, to)) = range else {
            i += 1;
            continue;
        };
        edits.push(Edit { from: t.t[i].pos, to: t.t[to].end, text: format!("({col} >= {lo} AND {col} < {hi})") });
        cols.push(col.to_string());
        i = to + 1;
    }
    if edits.is_empty() {
        return None;
    }
    Some(Rewrite {
        id: "sarg".into(),
        title: "Filtrar a coluna, não a função".into(),
        sql: apply(t.sql, edits),
        why: format!(
            "{} estava dentro de DATE()/YEAR(). Assim o MySQL calcula a função em cada linha e não usa índice. A faixa equivalente deixa o índice da coluna ser usado.",
            dedup(&cols).join(", ")
        ),
        caveat: Some(
            "Equivalente para colunas DATE, DATETIME e TIMESTAMP. O ganho só aparece se a coluna tiver índice.".into(),
        ),
        hint: false,
        expect: vec![],
    })
}

struct AggSub<'a> {
    agg: String,
    agg_text: &'a str,
    from: &'a str,
    rest: String,
    key: &'a str,
    outer: &'a str,
}

/// 2. Subquery correlacionada com agregação: `x > (SELECT AVG(c.v) FROM t c WHERE c.k = o.k [AND …])`.
///
/// `s` é o `SELECT` de dentro dos parênteses e `e` o `)` que os fecha.
fn agg_sub<'a>(t: &Toks<'a>, s: usize, e: usize) -> Option<AggSub<'a>> {
    let depth = t.t[s].d;
    let mut i = s + 1;
    let agg = t.lw(i);
    if !matches!(agg.as_str(), "avg" | "sum" | "min" | "max" | "count") || t.v(i + 1) != "(" {
        return None;
    }
    let ac = t.at(i + 1)?.mat.filter(|&ac| ac < e)?;
    let agg_text = t.txt(i, ac);
    i = ac + 1;
    if t.lw(i) == "as" {
        i += 2;
    } else if t.is_name(i) && t.lw(i) != "from" {
        i += 1;
    }
    if t.lw(i) != "from" {
        return None;
    }
    let tb = t.reference(i + 1)?;
    i = tb.i1;
    let mut alias = None;
    if t.lw(i) == "as" {
        t.at(i + 1)?;
        alias = Some(t.unq(i + 1));
        i += 2;
    } else if t.is_name(i) && t.lw(i) != "where" {
        alias = Some(t.unq(i));
        i += 1;
    }
    let from = t.txt(tb.i0, i - 1);
    if t.lw(i) != "where" {
        return None;
    }
    let inner = alias.unwrap_or_else(|| tb.c.clone()).to_lowercase();
    i += 1;
    let (mut parts, mut st) = (Vec::new(), i);
    for j in i..=e {
        if j == e || (t.t[j].d == depth && t.lw(j) == "and") {
            if j == st {
                return None;
            }
            parts.push((st, j - 1));
            st = j + 1;
            continue;
        }
        if t.t[j].d == depth
            && (t.t[j].v == ","
                || matches!(
                    t.lw(j).as_str(),
                    "or" | "between" | "group" | "order" | "limit" | "having" | "union" | "join" | "xor"
                ))
        {
            return None;
        }
    }
    let (mut corr, mut rest): (Option<(Ref, Ref)>, Vec<&str>) = (None, Vec::new());
    for (a, b) in parts {
        let left = t.reference(a);
        let right = left.as_ref().filter(|l| t.v(l.i1) == "=").and_then(|l| t.reference(l.i1 + 1));
        if let (Some(l), Some(r)) = (&left, &right)
            && r.i1 == b + 1
            && let (Some(lq), Some(rq)) = (&l.q, &r.q)
            && (lq.to_lowercase() == inner) != (rq.to_lowercase() == inner)
        {
            if corr.is_some() {
                return None;
            }
            corr = Some(if lq.to_lowercase() == inner { (l.clone(), r.clone()) } else { (r.clone(), l.clone()) });
            continue;
        }
        // as outras condições não podem citar tabelas de fora
        if t.qualified_outside(a, b, &inner) {
            return None;
        }
        rest.push(t.txt(a, b));
    }
    if ac > s + 1 && t.qualified_outside(s + 1, ac - 1, &inner) {
        return None;
    }
    let (key, outer) = corr?;
    Some(AggSub {
        agg,
        agg_text,
        from,
        rest: rest.join(" AND "),
        key: t.txt(key.i0, key.i1 - 1),
        outer: t.txt(outer.i0, outer.i1 - 1),
    })
}

const ENDS: [&str; 8] = ["where", "group", "having", "order", "limit", "window", "for", "lock"];

fn correlated(t: &Toks, plan: &Plan) -> Option<Rewrite> {
    let mut dependent = false;
    for (n, _) in plan.nodes() {
        dependent |= n.kind == Kind::Block && n.dependent && n.sub;
    }
    let any_top = |words: &[&str]| (0..t.t.len()).any(|i| t.t[i].d == 0 && words.contains(&t.lw(i).as_str()));
    if !dependent || t.lw(0) != "select" || any_top(&["union", "into"]) {
        return None;
    }
    let i_from = t.top("from")?;
    let i_where = t.top("where");
    let end_after =
        |k: usize| (k + 1..t.t.len()).find(|&i| t.t[i].d == 0 && (ENDS.contains(&t.lw(i).as_str()) || t.v(i) == ";"));
    let i_end = end_after(i_from);
    let at = i_end.map_or(t.sql.len(), |k| t.t[k].pos);
    let w_end = i_where.map(|w| end_after(w).unwrap_or(t.t.len()));
    let used: Vec<String> = (0..t.t.len()).filter(|&i| t.is_name(i)).map(|i| t.unq(i).to_lowercase()).collect();
    let (mut edits, mut joins, mut n) = (Vec::new(), Vec::new(), 0);
    let mut i = 0;
    while i < t.t.len() {
        let tk = &t.t[i];
        let in_scope = i < i_from || i_where.is_some_and(|w| i > w && i < w_end.unwrap_or(0));
        let Some(close) = (tk.v == "(" && tk.d == 0 && t.lw(i + 1) == "select" && in_scope).then_some(tk.mat).flatten()
        else {
            i += 1;
            continue;
        };
        let Some(r) = agg_sub(t, i + 1, close) else {
            i += 1;
            continue;
        };
        let alias = loop {
            n += 1;
            let a = format!("sq{n}");
            if !used.contains(&a) {
                break a;
            }
        };
        edits.push(Edit {
            from: tk.pos,
            to: t.t[close].end,
            text: if r.agg == "count" { format!("COALESCE({alias}.v, 0)") } else { format!("{alias}.v") },
        });
        let filter = if r.rest.is_empty() { String::new() } else { format!(" WHERE {}", r.rest) };
        joins.push(format!(
            "LEFT JOIN (SELECT {key} AS k, {agg} AS v FROM {from}{filter} GROUP BY {key}) {alias} ON {alias}.k = {outer}",
            key = r.key,
            agg = r.agg_text,
            from = r.from,
            outer = r.outer
        ));
        i = close + 1;
    }
    if edits.is_empty() {
        return None;
    }
    let text = if i_end.is_none() { format!(" {}", joins.join(" ")) } else { format!("{} ", joins.join(" ")) };
    edits.push(Edit { from: at, to: at, text });
    Some(Rewrite {
        id: "corr".into(),
        title: "Subquery correlacionada vira JOIN".into(),
        sql: apply(t.sql, edits),
        why: "A subquery rodava uma vez para cada linha da consulta de fora. Na versão nova, a agregação é calculada uma vez por chave (GROUP BY) e ligada com LEFT JOIN, que devolve o mesmo resultado.".into(),
        caveat: None,
        hint: false,
        expect: vec![],
    })
}

/// 3. Coluna de texto comparada com número (aviso 1739 do servidor): o número vira texto.
fn conversion(t: &Toks, notes: &[Note]) -> Option<Rewrite> {
    static FIELD: OnceLock<Regex> = OnceLock::new();
    let field = FIELD.get_or_init(|| Regex::new(r"on field '([^']+)'").unwrap());
    let fields: Vec<String> = notes
        .iter()
        .filter(|n| n.code == 1739)
        .filter_map(|n| field.captures(&n.message).map(|m| m[1].to_lowercase()))
        .collect();
    if fields.is_empty() {
        return None;
    }
    let (mut edits, mut cols): (Vec<Edit>, Vec<String>) = (Vec::new(), Vec::new());
    let quote = |t: &Tk| Edit { from: t.pos, to: t.end, text: format!("'{}'", t.v) };
    let mut i = 0;
    while i < t.t.len() {
        let Some(c) = t.reference(i).filter(|c| fields.contains(&c.c.to_lowercase())) else {
            i += 1;
            continue;
        };
        let j = c.i1;
        if t.v(j) == "=" && t.at(j + 1).is_some_and(|n| n.kind == TokenKind::Num) {
            edits.push(quote(&t.t[j + 1]));
            cols.push(c.c.clone());
        } else if t.lw(j) == "in"
            && t.v(j + 1) == "("
            && let Some(e) = t.t[j + 1].mat
        {
            let (mut numbers, mut ok) = (Vec::new(), true);
            for tk in &t.t[j + 2..e] {
                if tk.kind == TokenKind::Num {
                    numbers.push(quote(tk));
                } else if tk.v != "," {
                    ok = false;
                }
            }
            if ok && !numbers.is_empty() {
                edits.extend(numbers);
                cols.push(c.c.clone());
            }
        }
        i = c.i1;
    }
    if edits.is_empty() {
        return None;
    }
    Some(Rewrite {
        id: "conv".into(),
        title: "Comparar texto com texto".into(),
        sql: apply(t.sql, edits),
        why: format!("{} é texto e estava sendo comparado com número: o MySQL converte o valor de cada linha e não usa o índice (aviso 1739 do servidor).", dedup(&cols).join(", ")),
        caveat: Some("Como número, \"0123\" e \"123\" são iguais; como texto, não. Confira se os valores não têm zeros à esquerda nem espaços.".into()),
        hint: false,
        expect: vec![],
    })
}

/// A junção de cima do plano, se for só de tabelas.
pub fn top_join(plan: &Plan) -> Option<&Node> {
    let mut n = plan.root.children.iter().find(|c| !c.sub);
    while let Some(x) = n.filter(|x| x.kind == Kind::Op) {
        n = x.children.iter().find(|c| !c.sub);
    }
    n.filter(|x| x.kind == Kind::Nl && x.children.iter().all(|c| c.kind == Kind::Table))
}

fn hint_name(t: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    if RE.get_or_init(|| Regex::new(r"^[A-Za-z_$][A-Za-z0-9_$]*$").unwrap()).is_match(t) {
        t.to_string()
    } else {
        format!("`{}`", t.replace('`', "``"))
    }
}

fn guessy(f: f64) -> bool {
    [10.0, 33.33, 11.11, 1.0, 3.33, 3.7, 1.23, 11.11].iter().any(|g| (f - g).abs() < 0.01)
}

/// `parseInt`: o inteiro do começo do texto.
fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim_start_matches(crate::sql::is_js_space);
    let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// 4. Ordem do JOIN: alternativas forçadas com o hint `JOIN_ORDER` (MySQL 8.0+).
///
/// Não ganham no `EXPLAIN` (o otimizador já preferiu a dele): só a medição real decide.
fn join_orders(t: &Toks, plan: &Plan, aliases: &Aliases, server: Option<&Server>) -> Vec<Rewrite> {
    if server.is_some_and(|s| s.flavor != "MySQL" || parse_int(&s.version).is_some_and(|v| v < 8)) {
        return vec![];
    }
    let Some(nl) = top_join(plan).filter(|nl| nl.children.len() <= 5) else { return vec![] };
    if t.lw(0) != "select" || t.sql.contains("/*+") || (0..t.t.len()).any(|i| t.t[i].d == 0 && t.lw(i) == "union") {
        return vec![];
    }
    let titles: Vec<&str> = nl.children.iter().map(|c| c.title.as_deref().unwrap_or("")).collect();
    let first = &nl.children[0];
    let why = |c: &Node| {
        let cc = cond_cols(c);
        let f: Vec<&String> = cc.eq.iter().chain(&cc.rg).collect();
        let scan = if first.access.as_deref() == Some("ALL") { ", varredura completa" } else { "" };
        let mut s = format!(
            "Hoje o MySQL começa por {} ({} linhas lidas{scan}) e busca as outras tabelas para cada linha. ",
            real_name(aliases, first),
            fmt_n(first.est.scan)
        );
        if f.is_empty() {
            s += &format!("Começar por {} muda o lado que dirige o JOIN.", real_name(aliases, c));
        } else {
            s += &format!(
                "{} tem filtro próprio ({}): começando por ela, o JOIN pode partir de menos linhas.",
                real_name(aliases, c),
                f.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            );
        }
        if let Some(fl) = c.est.filtered.filter(|f| guessy(*f)) {
            s += &format!(" O filtered dela ({}%) é um chute do MySQL, então a estimativa pode estar errada.", nf(fl));
        }
        s
    };
    // candidatas: cada tabela com filtro próprio vai para a frente; com 2 tabelas, a ordem inversa
    let mut cands: Vec<&Node> = nl.children[1..]
        .iter()
        .filter(|c| {
            let cc = cond_cols(c);
            !cc.eq.is_empty() || !cc.rg.is_empty()
        })
        .collect();
    if nl.children.len() == 2 && cands.is_empty() {
        cands.push(&nl.children[1]);
    }
    let head_end = t.t[0].end;
    cands
        .into_iter()
        .take(3)
        .map(|c| {
            let title = c.title.as_deref().unwrap_or("");
            let order: Vec<String> = std::iter::once(title).chain(titles.iter().copied().filter(|x| *x != title)).map(String::from).collect();
            Rewrite {
                id: format!("order:{}", order.join(",")),
                title: format!("Começar o JOIN por {}", real_name(aliases, c)),
                sql: format!(
                    "{} /*+ JOIN_ORDER({}) */{}",
                    &t.sql[..head_end],
                    order.iter().map(|o| hint_name(o)).collect::<Vec<_>>().join(", "),
                    &t.sql[head_end..]
                ),
                why: why(c),
                caveat: Some("Só muda a ordem de leitura, o resultado é o mesmo. O hint JOIN_ORDER é ignorado em versões antigas.".into()),
                hint: true,
                expect: order,
            }
        })
        .collect()
}

/// Reescritas para a consulta, na ordem em que o app mostra. `notes` é o `SHOW WARNINGS`.
pub fn rewrites(sql: &str, plan: &Plan, aliases: &Aliases, notes: &[Note], server: Option<&Server>) -> Vec<Rewrite> {
    let t = Toks::new(sql);
    if t.t.is_empty() {
        return vec![];
    }
    [correlated(&t, plan), sargable(&t), conversion(&t, notes)]
        .into_iter()
        .flatten()
        .chain(join_orders(&t, plan, aliases, server))
        .collect()
}

/// `Number(x)` de um número do SQL (`12`, `1e3`, `.5`, `0x1F`).
fn js_number(s: &str) -> Option<f64> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok().map(|n| n as f64),
        None => s.parse().ok(),
    }
}

/// Conselhos que dependem do texto da consulta (entram nos diagnósticos, sem validação).
pub fn advice(sql: &str, plan: &Plan, aliases: &Aliases) -> Vec<Insight> {
    let t = Toks::new(sql);
    let nodes = plan.nodes();
    let mut out = Vec::new();
    let i_limit = t.top("limit");
    // OFFSET grande: LIMIT a, b  ou  LIMIT b OFFSET a
    if let Some(il) = i_limit {
        let is_num = |i: usize| t.at(i).is_some_and(|x| x.kind == TokenKind::Num);
        let num = |i: usize| js_number(t.v(i));
        let pair = if is_num(il + 1) && t.v(il + 2) == "," && is_num(il + 3) {
            Some((num(il + 1), num(il + 3)))
        } else if is_num(il + 1) && t.lw(il + 2) == "offset" && is_num(il + 3) {
            Some((num(il + 3), num(il + 1)))
        } else {
            None
        };
        if let Some((Some(off), Some(cnt))) = pair.filter(|(o, _)| o.is_some_and(|o| o >= 10000.0)) {
            let i_order = t.top("order");
            let o = i_order.filter(|&io| t.lw(io + 1) == "by").and_then(|io| t.reference(io + 2));
            let single = o.as_ref().filter(|o| {
                t.at(o.i1).is_none() || t.v(o.i1) == ";" || matches!(t.lw(o.i1).as_str(), "asc" | "desc" | "limit")
            });
            let col = single.map_or("<coluna única do ORDER BY>".to_string(), |o| t.txt(o.i0, o.i1 - 1).to_string());
            let desc = single.is_some_and(|o| t.lw(o.i1) == "desc");
            out.push(Insight {
                sev: Severity::Medium,
                node: 0,
                title: format!("OFFSET de {} linhas", fmt_n(Some(off))),
                text: format!("O MySQL lê e descarta {} linhas antes de devolver as {} pedidas, e cada página seguinte fica mais lenta.", fmt_n(Some(off)), fmt_n(Some(cnt))),
                fix: Some(Fix {
                    sql: format!(
                        "-- guarde o último valor de {col} da página anterior\nWHERE {col} {} :ultimo_valor\nORDER BY {col}{}\nLIMIT {}",
                        if desc { "<" } else { ">" },
                        if desc { " DESC" } else { "" },
                        cnt
                    ),
                    why: "Paginação por chave: cada página continua de onde a anterior parou e lê só as linhas que devolve. Precisa de um ORDER BY por coluna única e indexada.".into(),
                }),
                pct: plan.root.pct,
            });
        }
    }
    // ORDER BY … LIMIT com filesort numa tabela só: índice com o WHERE e o ORDER BY
    // o destino de um INSERT … SELECT não é lido: não conta como a tabela da consulta (#46)
    let tables: Vec<&Node> = nodes
        .iter()
        .filter(|(n, _)| n.kind == Kind::Table && !n.flags.iter().any(|f| f == "destino do INSERT"))
        .map(|(n, _)| *n)
        .collect();
    let sort = nodes.iter().position(|(n, _)| {
        n.kind == Kind::Op && n.title.as_deref() == Some("ORDER BY") && n.flags.iter().any(|f| f == "filesort")
    });
    let i_order = t.top("order");
    if let (1, Some(sort), Some(il), Some(io)) = (tables.len(), sort, i_limit, i_order)
        && t.lw(io + 1) == "by"
    {
        let table = tables[0];
        let title = table.title.clone().unwrap_or_default().to_lowercase();
        let (mut cols, mut dir, mut ok) = (Vec::<String>::new(), None::<String>, true);
        let mut i = io + 2;
        while i < il {
            let Some(r) = t.reference(i).filter(|r| r.q.as_ref().is_none_or(|q| q.to_lowercase() == title)) else {
                ok = false;
                break;
            };
            let (mut d, mut j) = ("asc".to_string(), r.i1);
            if matches!(t.lw(j).as_str(), "asc" | "desc") {
                d = t.lw(j);
                j += 1;
            }
            if dir.as_ref().is_some_and(|x| *x != d) {
                ok = false;
                break;
            }
            dir = Some(d);
            cols.push(r.c);
            if t.v(j) == "," {
                j += 1;
            } else if j != il {
                ok = false;
                break;
            }
            i = j;
        }
        if ok && !cols.is_empty() {
            let tn = real_name(aliases, table);
            let eq = cond_cols(table).eq;
            let all: Vec<&String> = eq.iter().chain(cols.iter().filter(|c| !eq.contains(c))).collect();
            let names = all.iter().map(|s| s.as_str()).collect::<Vec<_>>();
            out.push(Insight {
                sev: Severity::Medium,
                node: sort,
                title: format!("Índice para ORDER BY … LIMIT em {tn}"),
                text: format!("Com um índice na ordem pedida, o MySQL lê só as primeiras linhas e para no LIMIT, sem ordenar {} linhas.", fmt_n(table.est.rows)),
                fix: Some(Fix {
                    sql: format!("CREATE INDEX ix_{tn}_{}\n  ON {tn} ({});", names.join("_"), names.join(", ")),
                    why: "Colunas de igualdade do WHERE primeiro, depois as do ORDER BY na mesma ordem. Confira os índices que já existem antes de criar.".into(),
                }),
                pct: nodes[sort].0.pct,
            });
        }
    }
    out
}
