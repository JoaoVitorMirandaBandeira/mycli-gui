//! Formatador de SQL (Ctrl+Shift+F) e o analisador léxico que ele usa.
//! Especificado por `tests/spec/format.json`; segue o `SqlFormat` da v1, esquisitices inclusive.
use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use super::lexer::is_js_space;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Comment,
    Str,
    Id,
    Num,
    Word,
    Op,
}

/// Token do SQL. `sp`: havia espaço antes; `nl`: havia quebra de linha antes (ou é o primeiro).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token<'a> {
    pub kind: TokenKind,
    pub text: &'a str,
    pub sp: bool,
    pub nl: bool,
    pub pos: usize,
}

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let ws = r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";
        let pattern = r#"(?is)^(?:([WS]+)|(#[^\n]*|/\*.*?(?:\*/|\z))|('(?:[^'\\]|\\.|'')*'?|"(?:[^"\\]|\\.|"")*"?)|(`(?:[^`]|``)*`?)|(0x[0-9a-f]+(?-u:\b)|[0-9]+(?:\.[0-9]+)?(?:e[+-]?[0-9]+)?|\.[0-9]+)|(@@?[A-Za-z0-9_$.]*|[A-Za-z0-9_$\x{80}-\x{10FFFF}]+)|(<=>|<>|!=|<=|>=|:=|\|\||&&|->>|->|.))"#;
        Regex::new(&pattern.replace("WS", ws))
        .expect("expressão do analisador")
    })
}

/// Divide o SQL em tokens (sem os espaços), como o `SqlFormat.lex` da v1.
pub fn lex(src: &str) -> Vec<Token<'_>> {
    let re = token_re();
    let mut out: Vec<Token> = Vec::new();
    let (mut sp, mut nl, mut i) = (false, false, 0);
    while i < src.len() {
        let rest = &src[i..];
        // `--` só abre comentário se vier espaço (ou o fim) depois.
        let dash = rest.starts_with("--") && rest[2..].chars().next().is_none_or(is_js_space);
        let (kind, len) = if dash {
            (Some(TokenKind::Comment), rest.find('\n').unwrap_or(rest.len()))
        } else {
            let c = re.captures(rest).expect("o último ramo aceita qualquer caractere");
            let g = (1..=7).find(|&g| c.get(g).is_some()).unwrap();
            let kind = [
                None,
                Some(TokenKind::Comment),
                Some(TokenKind::Str),
                Some(TokenKind::Id),
                Some(TokenKind::Num),
                Some(TokenKind::Word),
                Some(TokenKind::Op),
            ][g - 1];
            (kind, c[g].len())
        };
        let text = &rest[..len];
        match kind {
            None => {
                sp = true;
                nl = nl || text.contains('\n');
            }
            Some(kind) => {
                out.push(Token { kind, text, sp, nl: nl || out.is_empty(), pos: i });
                sp = false;
                nl = false;
            }
        }
        i += len;
    }
    out
}

const KW: &str = "select from where and or not in is null like between exists case when then else end as on join inner left right outer \
cross natural using group by order having limit offset union all distinct insert into values update set delete with recursive over \
partition asc desc interval true false regexp rlike straight_join window replace ignore duplicate key lateral rows range unbounded \
preceding following current row escape div mod xor collate binary for share lock nowait skip locked intersect except returning rollup \
high_priority low_priority sql_calc_found_rows sql_no_cache delayed quick";
const CLAUSE: &[&str] = &[
    "on duplicate key update",
    "lock in share mode",
    "insert ignore into",
    "insert into",
    "replace into",
    "delete from",
    "with recursive",
    "select",
    "from",
    "where",
    "group by",
    "order by",
    "having",
    "limit",
    "window",
    "union all",
    "union distinct",
    "union",
    "intersect",
    "except",
    "values",
    "set",
    "update",
    "with",
    "returning",
    "for update",
    "for share",
];
const JOINS: &[&str] = &[
    "left outer join",
    "right outer join",
    "inner join",
    "left join",
    "right join",
    "cross join",
    "natural join",
    "straight_join",
    "join",
];
const MODS: &[&str] =
    &["distinct", "all", "sql_calc_found_rows", "sql_no_cache", "high_priority", "straight_join", "distinctrow"];
const CMP: &[&str] = &["=", "<>", "!=", "<=", ">=", "<", ">", ":=", "<=>"];

/// Palavra reservada do SQL (para colorir o texto), sem diferença de caixa.
pub fn is_keyword(word: &str) -> bool {
    keywords().contains(word.to_lowercase().as_str())
}

fn keywords() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&str>> = OnceLock::new();
    SET.get_or_init(|| KW.split(' ').collect())
}

#[derive(Clone, Default)]
struct Ctx {
    block: bool,
    base: usize,
    clause: String,
    multi: bool,
    between: bool,
    sub: bool,
}

fn root() -> Ctx {
    Ctx { block: true, ..Ctx::default() }
}

struct Formatter<'a> {
    t: Vec<Token<'a>>,
    out: String,
    pend: Option<usize>,
    prev: Option<usize>,
}

impl<'a> Formatter<'a> {
    fn lw(&self, k: usize) -> String {
        self.t.get(k).filter(|t| t.kind == TokenKind::Word).map_or(String::new(), |t| t.text.to_lowercase())
    }

    fn line_indent(&self) -> usize {
        let line = self.out.rsplit('\n').next().unwrap_or("");
        (line.len() - line.trim_start_matches(' ').len()) >> 1
    }

    fn newline(&mut self, n: usize) {
        self.out.truncate(self.out.trim_end_matches([' ', '\t']).len());
        if !self.out.is_empty() {
            self.out.push('\n');
        }
        self.out.push_str(&"  ".repeat(n));
    }

    fn phrase(&self, k: usize, list: &[&'static str]) -> Option<&'static str> {
        list.iter().copied().find(|p| p.split(' ').enumerate().all(|(j, w)| self.lw(k + j) == w))
    }

    /// Vírgulas no nível de cima até a próxima cláusula.
    fn count_items(&self, k: usize) -> usize {
        let (mut depth, mut n) = (0, 0);
        for j in k..self.t.len() {
            let t = &self.t[j];
            if t.text == "(" {
                depth += 1;
            } else if t.text == ")" {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            } else if t.text == ";" {
                break;
            } else if depth == 0 && t.text == "," {
                n += 1;
            } else if depth == 0
                && t.kind == TokenKind::Word
                && (self.phrase(j, CLAUSE).is_some() || self.phrase(j, JOINS).is_some() || self.lw(j) == "into")
            {
                break;
            }
        }
        n
    }

    fn emit(&mut self, k: usize, text: Option<&str>) {
        let t = self.t[k].clone();
        if let Some(n) = self.pend.take() {
            self.newline(n);
        } else if !self.out.is_empty() && !self.out.trim_end_matches(' ').ends_with('\n') {
            let p = self.t[self.prev.expect("há token anterior")].clone();
            let glue = matches!(t.text, ")" | "," | ";" | ".")
                || matches!(p.text, "(" | "." | "@")
                || (t.text == "(" && !t.sp && matches!(p.kind, TokenKind::Word | TokenKind::Id));
            if !glue
                && (t.sp
                    || CMP.contains(&t.text)
                    || CMP.contains(&p.text)
                    || p.text == ","
                    || (t.kind != TokenKind::Op && p.kind != TokenKind::Op))
            {
                self.out.push(' ');
            }
        }
        self.out.push_str(text.unwrap_or(t.text));
        self.prev = Some(k);
    }
}

fn trim_line_ends(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[ \t]+([\n\r\x{2028}\x{2029}]|\z)").unwrap()).replace_all(s, "$1").into_owned()
}

/// Formata o SQL: uma cláusula por linha, itens do `SELECT` um por linha, palavras-chave em maiúsculas.
pub fn format_sql(src: &str) -> String {
    let mut f = Formatter { t: lex(src), out: String::new(), pend: None, prev: None };
    let mut ctx = vec![root()];
    let mut k = 0;
    while k < f.t.len() {
        let t = f.t[k].clone();
        let c = ctx.last().unwrap().clone();
        let w = f.lw(k);
        let qual = f.prev.is_some_and(|p| f.t[p].text == ".") || f.t.get(k + 1).is_some_and(|n| n.text == ".");
        macro_rules! top {
            () => {
                ctx.last_mut().unwrap()
            };
        }
        if t.kind == TokenKind::Comment {
            if t.text.starts_with("/*+") && f.prev.is_some_and(|p| f.lw(p) == "select") {
                f.out.push(' ');
                f.out.push_str(t.text);
                f.prev = Some(k);
                k += 1;
                continue;
            }
            if t.nl && !f.out.is_empty() && f.pend.is_none() {
                f.pend =
                    Some(if (!c.clause.is_empty() && c.clause != "select") || c.multi { c.base + 1 } else { c.base });
            }
            f.emit(k, None);
            if t.text.starts_with("--") || t.text.starts_with('#') {
                f.pend = Some(if c.clause.is_empty() { c.base } else { c.base + 1 });
            }
            k += 1;
            continue;
        }
        if t.text == ";" {
            f.pend = None;
            f.emit(k, None);
            ctx = vec![root()];
            if f.t.get(k + 1).is_some_and(|n| n.kind == TokenKind::Comment && !n.nl) {
                k += 1;
                f.out.push(' ');
                f.out.push_str(f.t[k].text);
                f.prev = Some(k);
            }
            if k < f.t.len() - 1 {
                f.out.push('\n');
                f.pend = Some(0);
            }
            k += 1;
            continue;
        }
        if t.text == "(" {
            let sub = matches!(f.lw(k + 1).as_str(), "select" | "with");
            f.emit(k, None);
            ctx.push(if sub {
                Ctx { block: true, base: f.line_indent() + 1, sub: true, ..Ctx::default() }
            } else {
                Ctx { base: c.base, ..Ctx::default() }
            });
            k += 1;
            continue;
        }
        if t.text == ")" {
            let p = if ctx.len() > 1 { ctx.pop().unwrap() } else { c.clone() };
            f.pend = None;
            if p.sub {
                f.newline(p.base - 1);
                f.out.push(')');
                f.prev = Some(k);
            } else {
                f.emit(k, None);
            }
            k += 1;
            continue;
        }
        if c.block && t.kind == TokenKind::Word && !qual {
            let mut p = f.phrase(k, CLAUSE);
            if p == Some("set") && c.clause != "update" {
                p = None;
            }
            if p == Some("values") && !c.clause.ends_with("into") {
                p = None;
            }
            if matches!(p, Some("with" | "with recursive")) && !c.clause.is_empty() {
                p = None;
            }
            if p == Some("update") && !c.clause.is_empty() && !c.clause.starts_with("with") {
                p = None;
            }
            let j = if p.is_some() { None } else { f.phrase(k, JOINS) };
            if let Some(ph) = p.or(j) {
                if !f.out.is_empty() || f.pend.is_some() {
                    f.pend = None;
                    f.newline(c.base);
                }
                f.emit(k, Some(&ph.to_uppercase()));
                k += ph.split(' ').count() - 1;
                let cur = top!();
                cur.clause = p.unwrap_or("join").to_string();
                cur.between = false;
                cur.multi = false;
                if matches!(p, Some("select" | "set" | "values")) {
                    let mut m = k + 1;
                    while MODS.contains(&f.lw(m).as_str()) {
                        let up = f.t[m].text.to_uppercase();
                        f.emit(m, Some(&up));
                        m += 1;
                    }
                    k = m - 1;
                    let multi = f.count_items(m) > 0;
                    top!().multi = multi;
                    if multi {
                        f.pend = Some(c.base + 1);
                    }
                }
                k += 1;
                continue;
            }
            if (w == "and" || w == "or") && matches!(c.clause.as_str(), "where" | "having" | "join") {
                if w == "and" && c.between {
                    top!().between = false;
                    f.emit(k, Some("AND"));
                } else {
                    f.pend = Some(c.base + 1);
                    f.emit(k, Some(&w.to_uppercase()));
                }
                k += 1;
                continue;
            }
        }
        if w == "between" {
            top!().between = true;
        }
        if t.text == "," && c.block && c.multi {
            f.emit(k, None);
            f.pend = Some(c.base + 1);
            k += 1;
            continue;
        }
        if t.text == "," && c.block && matches!(c.clause.as_str(), "with" | "with recursive") {
            f.emit(k, None);
            f.pend = Some(c.base);
            k += 1;
            continue;
        }
        let text = if t.kind == TokenKind::Word && !qual && keywords().contains(w.as_str()) {
            t.text.to_uppercase()
        } else {
            t.text.to_string()
        };
        f.emit(k, Some(&text));
        k += 1;
    }
    trim_line_ends(&f.out)
}
