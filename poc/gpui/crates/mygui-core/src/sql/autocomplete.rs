//! Sugestões do editor: dado o SQL, o cursor e o que já se sabe do schema, o que oferecer.
//! Especificado por `tests/spec/autocomplete.json`; segue o `acCandidates` da v1.
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;

use super::MAX_AUTO_SQL;
use super::document::{Document, js_len};
use super::format::{Token, TokenKind, lex};
use super::lexer::{is_js_space, trim_js};
use super::snippets::{SNIPPETS, Snippet, expanded_for};

/// Tabela de um banco: nome e tipo (`BASE TABLE`, `VIEW`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableEntry {
    pub name: String,
    pub kind: String,
}

/// Coluna: nome, tipo e chave (`PRI`, `UNI`, `MUL` ou vazio).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnEntry {
    pub name: String,
    pub ty: String,
    pub key: String,
}

/// O que o app já carregou da conexão: banco atual, bancos, tabelas por banco e colunas por
/// banco e tabela. O que ainda não chegou conta como vazio (a v1 carrega sob demanda).
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub db: String,
    pub dbs: Vec<String>,
    pub tables: HashMap<String, Vec<TableEntry>>,
    pub columns: HashMap<String, HashMap<String, Vec<ColumnEntry>>>,
}

impl Catalog {
    fn current_tables(&self) -> &[TableEntry] {
        self.tables_of(&self.db)
    }

    fn tables_of(&self, db: &str) -> &[TableEntry] {
        self.tables.get(db).map_or(&[], Vec::as_slice)
    }

    /// Colunas da tabela, achada sem ligar para a caixa; vazio se a tabela não existe.
    fn columns_of(&self, db: &str, table: &str) -> &[ColumnEntry] {
        let lower = table.to_lowercase();
        let Some(real) = self.tables_of(db).iter().find(|t| t.name.to_lowercase() == lower) else { return &[] };
        self.columns.get(db).and_then(|m| m.get(&real.name)).map_or(&[], Vec::as_slice)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Col,
    Table,
    Db,
    Kw,
    Fn,
    Snippet,
}

impl ItemKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Col => "col",
            Self::Table => "table",
            Self::Db => "db",
            Self::Kw => "kw",
            Self::Fn => "fn",
            Self::Snippet => "snippet",
        }
    }
    fn order(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub kind: ItemKind,
    pub label: String,
    pub detail: String,
}

impl Item {
    /// O que entra no editor no lugar do prefixo digitado: palavras-chave em maiúsculas se o
    /// prefixo estava em maiúsculas, funções com `(`, e nomes com crase quando o prefixo abriu
    /// uma ou quando o nome não é um identificador simples.
    pub fn insert_text(&self, prefix: &str) -> String {
        let upper = prefix.chars().any(|c| c.is_ascii_uppercase()) && prefix == prefix.to_uppercase();
        let cased = |s: &str| if upper { s.to_uppercase() } else { s.to_string() };
        match self.kind {
            ItemKind::Kw => cased(&self.label),
            ItemKind::Fn => cased(&self.label) + "(",
            ItemKind::Snippet => expanded_for(&self.label).map_or_else(|| self.label.clone(), |s| s.text),
            _ => {
                let mut chars = self.label.chars();
                let simple = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
                if prefix.starts_with('`') || !simple { format!("`{}`", self.label) } else { self.label.clone() }
            }
        }
    }
}

/// Lista a mostrar: `start` é o byte onde começa o trecho que a escolha substitui (o prefixo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub start: usize,
    pub prefix: String,
    pub items: Vec<Item>,
}

const KW: &str = "select from where and or not in is null like between exists case when then else end as on join inner left right outer cross natural using group by order having limit offset union all distinct insert into values update set delete create alter drop truncate table index view database schema if default primary key foreign references unique constraint add column modify change rename to show describe desc asc explain use begin commit rollback start transaction call with recursive over partition interval true false div mod xor regexp rlike binary collate charset engine auto_increment unsigned signed temporary replace ignore duplicate for lock share straight_join full tables databases columns status variables processlist grants";
const FUNCS: &str = "count sum avg min max concat concat_ws coalesce ifnull nullif if now curdate curtime current_timestamp date date_format str_to_date datediff date_add date_sub timestampdiff year month day hour minute second lower upper trim ltrim rtrim length char_length substring substr replace left right round floor ceil abs group_concat cast convert json_extract json_unquote json_object json_array row_number rank dense_rank lag lead find_in_set instr locate lpad rpad reverse uuid rand database version user last_insert_id found_rows greatest least extract format";
const STOP: &[&str] = &[
    "on",
    "using",
    "where",
    "group",
    "order",
    "limit",
    "inner",
    "left",
    "right",
    "outer",
    "cross",
    "join",
    "natural",
    "set",
    "having",
    "union",
    "straight_join",
    "full",
    "values",
    "select",
    "window",
    "for",
    "lock",
    "partition",
    "into",
];
/// Palavras que encerram a lista de tabelas de um `FROM`.
const FROM_END: &[&str] = &[
    "where", "group", "order", "having", "limit", "union", "join", "inner", "left", "right", "cross", "natural", "on",
    "set", "window", "for",
];
const MAX_ITEMS: usize = 14;

/// Espaço do `\s` do JavaScript, em classe de expressão regular.
const WS: &str = r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

fn re(cell: &'static OnceLock<Regex>, pattern: impl FnOnce() -> String) -> &'static Regex {
    cell.get_or_init(|| Regex::new(&pattern()).expect("expressão do autocomplete"))
}

/// Comentários e textos entre aspas, que não contam para achar tabelas e contexto.
fn noise() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, || {
        r#"--[^\n]*|#[^\n]*|/\*(?s:.*?)\*/|'(?:[^'\\]|\\[^\n\r\x{2028}\x{2029}])*'|"(?:[^"\\]|\\[^\n\r\x{2028}\x{2029}])*""#.into()
    })
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Fronteira de palavra em ASCII (o `\b` do JavaScript) em `i`.
fn boundary(s: &str, i: usize) -> bool {
    let b = s.as_bytes();
    let before = i > 0 && is_word(b[i - 1]);
    let after = b.get(i).is_some_and(|&c| is_word(c));
    before != after
}

fn word_at(s: &str, i: usize, word: &str) -> bool {
    s.as_bytes().get(i..i + word.len()).is_some_and(|b| b.eq_ignore_ascii_case(word.as_bytes()))
        && boundary(s, i)
        && boundary(s, i + word.len())
}

#[derive(Debug, Clone)]
struct TableRef {
    db: String,
    table: String,
}

/// Tabelas citadas na instrução, por nome e por alias (minúsculas), na ordem em que aparecem.
#[derive(Default)]
struct Refs(Vec<(String, TableRef)>);

impl Refs {
    fn set(&mut self, key: String, value: TableRef) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key, value)),
        }
    }
    fn get(&self, key: &str) -> Option<&TableRef> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

fn identifier() -> String {
    r"(?:`[^`]+`|[A-Za-z0-9_$]+)".into()
}

fn refs_in(stmt: &str, current_db: &str) -> Refs {
    static JOINS: OnceLock<Regex> = OnceLock::new();
    static SEGMENT: OnceLock<Regex> = OnceLock::new();
    let (id, ws) = (identifier(), format!("[{WS}]"));
    let idq = format!(r"{id}(?:{ws}*\.{ws}*{id})?");
    let clean = noise().replace_all(stmt, " ");
    let mut refs = Refs::default();
    let split = |s: &str| -> Vec<String> {
        static DOT: OnceLock<Regex> = OnceLock::new();
        re(&DOT, || format!(r"[{WS}]*\.[{WS}]*")).split(s).map(|x| x.replace('`', "")).collect()
    };
    let mut add = |reference: &str, alias: Option<&str>| {
        let parts = split(reference);
        let table = parts.last().cloned().unwrap_or_default();
        let db = if parts.len() > 1 { parts[0].clone() } else { current_db.to_string() };
        if table.is_empty() || table.to_lowercase() == "select" {
            return;
        }
        refs.set(table.to_lowercase(), TableRef { db: db.clone(), table: table.clone() });
        if let Some(a) =
            alias.map(|a| a.replace('`', "")).filter(|a| !a.is_empty() && !STOP.contains(&a.to_lowercase().as_str()))
        {
            refs.set(a.to_lowercase(), TableRef { db, table });
        }
    };
    let joins = re(&JOINS, || {
        format!(
            r"(?i)(?-u:\b)(?:join|update|into|describe|truncate(?:[{WS}]+table)?|table)[{WS}]+({idq})(?:[{WS}]+(?:as[{WS}]+)?({id}))?"
        )
    });
    for m in joins.captures_iter(&clean) {
        add(&m[1], m.get(2).map(|a| a.as_str()));
    }
    let segment = re(&SEGMENT, || format!(r"(?i)^({idq})(?:[{WS}]+(?:as[{WS}]+)?({id}))?[{WS}]*$"));
    let mut i = 0;
    while let Some(k) = clean[i..].find(['f', 'F']).map(|k| k + i) {
        if !word_at(&clean, k, "from") {
            i = k + 1;
            continue;
        }
        let body_start = k + 4;
        // O trecho vai até a próxima cláusula, `;`, `)` ou o fim.
        let end = (body_start..=clean.len())
            .filter(|&p| clean.is_char_boundary(p))
            .find(|&p| {
                p == clean.len()
                    || matches!(clean.as_bytes()[p], b';' | b')')
                    || (boundary(&clean, p) && FROM_END.iter().any(|w| word_at(&clean, p, w)))
            })
            .unwrap_or(clean.len());
        for seg in clean[body_start..end].split(',') {
            if let Some(c) = segment.captures(trim_js(seg)) {
                add(&c[1], c.get(2).map(|a| a.as_str()));
            }
        }
        i = end.max(k + 1);
    }
    refs
}

/// Contexto de uma referência de tabela em que o editor pode incluir um alias.
pub struct TableAliasContext {
    pub replace_end: usize,
    used: HashSet<String>,
}

impl TableAliasContext {
    /// Gera um alias curto e acrescenta um número se o nome já estiver em uso.
    pub fn alias_for(&self, table: &str) -> String {
        let initial = table.chars().find(char::is_ascii_alphabetic).unwrap_or('t').to_ascii_lowercase();
        let alias = initial.to_string();
        if !self.used.contains(&alias) {
            return alias;
        }
        (2..).map(|n| format!("{initial}{n}")).find(|a| !self.used.contains(a)).expect("alias disponível")
    }
}

fn select_table_position(mut before: &[Token<'_>]) -> bool {
    if matches!(before, [.., name, dot] if dot.text == "." && matches!(name.kind, TokenKind::Id | TokenKind::Word)) {
        before = &before[..before.len() - 2];
    }
    let Some(last) = before.last() else { return false };
    let clause = last.text.to_ascii_lowercase();
    let mut table_position = matches!(clause.as_str(), "from" | "join" | "straight_join");
    let mut check_comma = clause == ",";
    if !table_position && !check_comma {
        return false;
    }
    let mut depth = 0;
    for token in before.iter().rev().skip(1) {
        match token.text {
            ")" => depth += 1,
            "(" if depth > 0 => depth -= 1,
            "(" => return false,
            word if depth == 0 && token.kind == TokenKind::Word => {
                let word = word.to_ascii_lowercase();
                if word == "select" {
                    return table_position;
                }
                if check_comma && (word == "from" || FROM_END.contains(&word.as_str()) || word == "using") {
                    table_position = matches!(word.as_str(), "from" | "join");
                    check_comma = false;
                }
            }
            _ => {}
        }
    }
    false
}

/// Reconhece `FROM` e `JOIN` de um SELECT, inclusive quando o nome está qualificado pelo schema.
pub fn table_alias_context(sql: &str, start: usize, cursor: usize) -> Option<TableAliasContext> {
    if start > cursor || !sql.is_char_boundary(start) || !sql.is_char_boundary(cursor) {
        return None;
    }
    let stmt = Document::new(sql).statement_at(cursor).ok()??;
    if start < stmt.from || (start > stmt.to && !trim_js(&sql[stmt.to..start]).is_empty()) {
        return None;
    }

    let start = start - stmt.from;
    let cursor = cursor - stmt.from;
    let text = &sql[stmt.from..stmt.body_end.max(stmt.from + cursor)];
    let tokens = lex(text);
    if tokens.iter().any(|t| {
        let end = t.pos + t.text.len();
        matches!(t.kind, TokenKind::Str | TokenKind::Comment)
            && t.pos <= cursor
            && (cursor < end || (cursor == end && t.kind == TokenKind::Comment && !t.text.ends_with("*/")))
    }) {
        return None;
    }
    let tokens: Vec<_> = tokens.into_iter().filter(|t| t.kind != TokenKind::Comment).collect();
    let head = tokens.partition_point(|t| t.pos < start);
    if !select_table_position(&tokens[..head]) {
        return None;
    }

    // Quando o cursor está no meio de um identificador, substitui o nome inteiro (inclusive as crases).
    let replace_end = tokens
        .get(head)
        .filter(|t| t.pos == start && cursor > start && matches!(t.kind, TokenKind::Word | TokenKind::Id))
        .map_or(cursor, |t| t.pos + t.text.len());
    let tail = tokens.partition_point(|t| t.pos < replace_end);
    if tokens.get(tail).is_some_and(|next| {
        !matches!(next.text, "," | ")" | ";") && !STOP.iter().any(|clause| next.text.eq_ignore_ascii_case(clause))
    }) {
        return None;
    }

    let without_table = format!("{} {}", &text[..start], &text[replace_end..]);
    let mut used: HashSet<_> = refs_in(&without_table, "").0.into_iter().map(|(key, _)| key).collect();
    // Inclui também aliases de subconsultas, que não aparecem entre as referências do catálogo.
    for pair in tokens.windows(2) {
        if (pair[0].text == ")" || pair[0].text.eq_ignore_ascii_case("as"))
            && matches!(pair[1].kind, TokenKind::Word | TokenKind::Id)
            && !pair[1].text.eq_ignore_ascii_case("as")
        {
            used.insert(pair[1].text.trim_matches('`').to_lowercase());
        }
    }
    Some(TableAliasContext { replace_end: stmt.from + replace_end, used })
}

/// Ordem de `String.prototype.localeCompare` com as regras-padrão do CLDR para o que aparece em
/// nomes de SQL: espaço, pontuação, dígitos e letras (sem ligar para caixa e acento no primeiro nível).
fn collate(a: &str, b: &str) -> Ordering {
    const PUNCT: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    fn base(c: char) -> (char, bool) {
        let l = c.to_lowercase().next().unwrap_or(c);
        let plain = match l {
            'à'..='å' | 'ā' => 'a',
            'ç' | 'ć' => 'c',
            'è'..='ë' | 'ē' => 'e',
            'ì'..='ï' | 'ī' => 'i',
            'ñ' => 'n',
            'ò'..='ö' | 'ø' | 'ō' => 'o',
            'ù'..='ü' | 'ū' => 'u',
            'ý' | 'ÿ' => 'y',
            other => other,
        };
        (plain, plain != l)
    }
    fn primary(c: char) -> (u8, u32) {
        let (c, _) = base(c);
        if c.is_whitespace() {
            (0, c as u32)
        } else if let Some(i) = PUNCT.find(c) {
            (1, i as u32)
        } else if c.is_ascii_digit() {
            (2, c as u32)
        } else {
            (3, c as u32)
        }
    }
    let key = |s: &str| -> (Vec<(u8, u32)>, Vec<bool>, Vec<bool>) {
        (
            s.chars().map(primary).collect(),
            s.chars().map(|c| base(c).1).collect(),
            s.chars().map(char::is_uppercase).collect(),
        )
    };
    key(a).cmp(&key(b))
}

fn rank(items: Vec<Item>, q: &str) -> Vec<Item> {
    let mut seen = HashSet::new();
    let mut out: Vec<(u8, u8, Item)> = Vec::new();
    for it in items {
        let l = it.label.to_lowercase();
        let score = if q.is_empty() {
            1
        } else if l.starts_with(q) {
            0
        } else if l.contains(&format!("_{q}")) {
            1
        } else if l.contains(q) {
            2
        } else {
            continue;
        };
        if l == q && matches!(it.kind, ItemKind::Kw | ItemKind::Fn) {
            continue;
        }
        if !seen.insert((it.kind, l, it.detail.clone())) {
            continue;
        }
        out.push((score, it.kind.order(), it));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then_with(|| collate(&a.2.label, &b.2.label)));
    out.into_iter().take(MAX_ITEMS).map(|x| x.2).collect()
}

fn item(kind: ItemKind, label: &str, detail: impl Into<String>) -> Item {
    Item { kind, label: label.to_string(), detail: detail.into() }
}

fn db_items(catalog: &Catalog) -> impl Iterator<Item = Item> + '_ {
    catalog.dbs.iter().map(|d| item(ItemKind::Db, d, ""))
}

/// Instruções inteiras só no começo da instrução; as que começam com SELECT também logo depois
/// de `(`. Os trechos de JOIN só entram no meio de uma instrução.
fn snippet_allowed(snippet: &Snippet, prefix: &str) -> bool {
    let trimmed = trim_js(prefix);
    if matches!(snippet.trigger, "join" | "ljoin") {
        return !trimmed.is_empty();
    }
    trimmed.is_empty() || (snippet.template.starts_with("SELECT") && trimmed.ends_with('('))
}

/// Gatilho de snippet terminando no cursor, fora de texto, comentário e depois de `.`.
fn snippet_at(before_cursor: &str) -> Option<(&'static Snippet, usize)> {
    let tokens = lex(before_cursor);
    if let Some(last) = tokens.last().filter(|t| t.pos + t.text.len() == before_cursor.len()) {
        let quoted_id = last.kind == TokenKind::Id && last.text.starts_with('`');
        if matches!(last.kind, TokenKind::Comment | TokenKind::Str) || quoted_id {
            return None;
        }
    }
    for snippet in SNIPPETS {
        let len = snippet.trigger.len();
        if before_cursor.len() < len {
            continue;
        }
        let start = before_cursor.len() - len;
        if !before_cursor.is_char_boundary(start) || !before_cursor[start..].eq_ignore_ascii_case(snippet.trigger) {
            continue;
        }
        let prefix = &before_cursor[..start];
        if prefix.trim_end_matches(is_js_space).ends_with('.') {
            continue;
        }
        if let Some(prev) = prefix.chars().next_back()
            && (prev.is_ascii_alphanumeric() || matches!(prev, '_' | '$' | '`'))
        {
            continue;
        }
        if !snippet_allowed(snippet, prefix) {
            continue;
        }
        return Some((snippet, start));
    }
    None
}

/// As sugestões para o cursor em `pos` (byte). `force` é o Ctrl+Espaço. `None` quando a lista não
/// abre: documento grande demais ou com erro de leitura, ou nada digitado sem `force`.
pub fn complete(catalog: &Catalog, text: &str, pos: usize, force: bool) -> Option<Completion> {
    static QUALIFIER: OnceLock<Regex> = OnceLock::new();
    static TOKENS: OnceLock<Regex> = OnceLock::new();
    if js_len(text) > MAX_AUTO_SQL || !text.is_char_boundary(pos) {
        return None;
    }
    let doc = Document::new(text);
    if doc.error().is_some() {
        return None;
    }
    let range = doc.statement_at(pos).ok().flatten();
    let in_statement = range.is_some_and(|r| {
        pos >= r.from && (pos <= r.body_end || r.body_end == r.to) && doc.line_at(pos).0 <= doc.line_at(r.to).0
    });
    let (a, b) = match range {
        Some(r) if in_statement => (r.from.min(pos), r.to),
        _ => (pos, pos),
    };
    let before_cursor = &text[a..pos];
    let word = before_cursor.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    let prefix_start = if word.ends_with('`') { word.len() - 1 } else { word.len() };
    let raw_prefix = &before_cursor[prefix_start..];
    let raw_start = pos - raw_prefix.len();
    let raw_q = raw_prefix.strip_prefix('`').unwrap_or(raw_prefix).to_lowercase();
    let snippet = snippet_at(before_cursor);
    let (start, prefix) = (raw_start, raw_prefix);
    let (stmt, st_before) = (&text[a..b], &text[a..raw_start]);
    let snippet_item = snippet
        .filter(|(s, _)| {
            expanded_for(s.trigger)
                .is_some_and(|expanded| js_len(text) + js_len(&expanded.text) - s.trigger.len() <= MAX_AUTO_SQL)
        })
        .map(|(s, _)| item(ItemKind::Snippet, s.trigger, s.description));
    let done = |items: Vec<Item>| {
        let mut ranked = rank(items, &raw_q);
        if let Some(snippet) = snippet_item.clone() {
            let after_first = usize::from(!ranked.is_empty());
            ranked.insert(after_first, snippet);
        }
        Some(Completion { start, prefix: prefix.to_string(), items: ranked })
    };

    let qualifier = re(&QUALIFIER, || format!(r"(`[^`]+`|[A-Za-z0-9_$]+)[{WS}]*\.[{WS}]*$"));
    if let Some(m) = qualifier.captures(st_before) {
        let ql = m[1].replace('`', "").to_lowercase();
        let mut items = Vec::new();
        let hit = refs_in(stmt, &catalog.db).get(&ql).cloned();
        let target = hit.or_else(|| {
            catalog
                .current_tables()
                .iter()
                .any(|t| t.name.to_lowercase() == ql)
                .then(|| TableRef { db: catalog.db.clone(), table: ql.clone() })
        });
        if let Some(t) = target {
            for c in catalog.columns_of(&t.db, &t.table) {
                items.push(item(
                    ItemKind::Col,
                    &c.name,
                    format!("{}{}", c.ty, if c.key == "PRI" { " · PK" } else { "" }),
                ));
            }
        } else if let Some(db) = catalog.dbs.iter().find(|d| d.to_lowercase() == ql) {
            for t in catalog.tables_of(db) {
                items.push(item(ItemKind::Table, &t.name, db.as_str()));
            }
        }
        return done(items);
    }
    if !force && raw_q.is_empty() {
        return if snippet_item.is_some() { done(Vec::new()) } else { None };
    }
    let tokens = re(&TOKENS, || format!(r"`[^`]*`|[A-Za-z0-9_$]+|[^{WS}A-Za-z0-9_]"));
    let cleaned = noise().replace_all(st_before, " ");
    let toks: Vec<String> = tokens.find_iter(&cleaned).map(|m| m.as_str().to_lowercase()).collect();
    let tk = toks.last().map_or("", String::as_str);
    let mut ctx = "expr";
    if matches!(tk, "from" | "join" | "update" | "into" | "table" | "describe" | "truncate")
        || (tk == "desc" && toks.len() == 1)
    {
        ctx = "table";
    } else if tk == "use" && toks.len() == 1 {
        ctx = "db";
    } else if tk == "," {
        for t in toks.iter().rev() {
            if t == "from" {
                ctx = "table";
                break;
            }
            if matches!(
                t.as_str(),
                "select"
                    | "where"
                    | "on"
                    | "group"
                    | "order"
                    | "having"
                    | "set"
                    | "join"
                    | "into"
                    | "values"
                    | "limit"
                    | "("
                    | ")"
            ) {
                break;
            }
        }
    }
    let mut items = Vec::new();
    match ctx {
        "db" => items.extend(db_items(catalog)),
        "table" => {
            for t in catalog.current_tables() {
                items.push(item(ItemKind::Table, &t.name, if t.kind == "VIEW" { "view" } else { "" }));
            }
            items.extend(db_items(catalog));
        }
        _ => {
            let refs = refs_in(stmt, &catalog.db);
            let mut seen = HashSet::new();
            for (_, r) in &refs.0 {
                if !seen.insert(format!("{}.{}", r.db, r.table)) {
                    continue;
                }
                for c in catalog.columns_of(&r.db, &r.table) {
                    items.push(item(ItemKind::Col, &c.name, format!("{} · {}", r.table, c.ty)));
                }
            }
            if seen.is_empty() {
                for t in catalog.current_tables() {
                    items.push(item(ItemKind::Table, &t.name, ""));
                }
            }
            for (alias, r) in &refs.0 {
                if r.table.to_lowercase() != *alias {
                    items.push(item(ItemKind::Table, alias, format!("alias de {}", r.table)));
                }
            }
            items.extend(unique_words(KW).map(|k| item(ItemKind::Kw, k, "")));
            items.extend(unique_words(FUNCS).map(|f| item(ItemKind::Fn, f, "")));
        }
    }
    done(items)
}

fn unique_words(list: &'static str) -> impl Iterator<Item = &'static str> {
    let mut seen = HashSet::new();
    list.split(' ').filter(move |w| seen.insert(*w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: ItemKind, label: &str) -> Item {
        Item { kind, label: label.into(), detail: String::new() }
    }

    fn snippet_index(text: &str, trigger: &str) -> Option<usize> {
        let c = Catalog::default();
        complete(&c, text, text.len(), false)
            .and_then(|r| r.items.iter().position(|i| i.kind == ItemKind::Snippet && i.label == trigger))
    }

    #[test]
    fn gatilho_de_snippet_aparece_depois_da_primeira_sugestao() {
        let c = Catalog::default();
        let del = complete(&c, "del", 3, false).expect("sugestões");
        assert_eq!(del.items[0].kind, ItemKind::Kw);
        assert_eq!(del.items[0].label, "delete");
        let snippet = &del.items[1];
        assert_eq!((snippet.kind, snippet.label.as_str()), (ItemKind::Snippet, "del"));
        assert_eq!(snippet.detail, "Apagar linhas (com WHERE)");
        assert_eq!(snippet.insert_text("del"), "DELETE FROM tabela WHERE condicao;");

        let sel = complete(&c, "sel*", 4, false).expect("snippet sel*");
        assert_eq!(sel.start, 4);
        assert_eq!(sel.prefix, "");
        assert_eq!(sel.items.len(), 1);
        assert_eq!(sel.items[0].kind, ItemKind::Snippet);
        assert_eq!(sel.items[0].label, "sel*");
        assert_eq!(sel.items[0].insert_text("sel*"), "SELECT * FROM tabela LIMIT 100;");
        assert_eq!(snippet_index("SELECT (sel*", "sel*"), Some(0));
    }

    #[test]
    fn ordem_das_sugestoes_e_preservada_com_join_no_meio() {
        let c = Catalog::default();
        let before = complete(&c, "join", 4, false).expect("sugestões sem snippet");
        let after = complete(&c, "SELECT * FROM a join", 20, false).expect("sugestões com snippet");
        assert_eq!(before.items.first(), after.items.first());
        let snippet_at = after.items.iter().position(|i| i.kind == ItemKind::Snippet).expect("snippet");
        assert_eq!(snippet_at, 1);
        assert_eq!(after.items[1].label, "join");
        assert_eq!(after.items[1].insert_text("join"), "JOIN tabela ON condicao");
        let old_rest: Vec<_> = before.items.iter().skip(1).collect();
        let new_rest: Vec<_> = after.items.iter().skip(2).collect();
        assert_eq!(old_rest, new_rest);
        assert_eq!(after.items[0].kind, ItemKind::Kw);
        assert_eq!(after.items[0].label, "straight_join");
    }

    #[test]
    fn ljoin_vira_trecho_e_so_entra_no_meio_da_instrucao() {
        let c = Catalog::default();
        let found = complete(&c, "SELECT * FROM a ljoin", 21, false).expect("sugestões");
        let item =
            found.items.iter().find(|i| i.kind == ItemKind::Snippet && i.label == "ljoin").expect("snippet ljoin");
        assert_eq!(item.kind, ItemKind::Snippet);
        assert_eq!(item.insert_text("ljoin"), "LEFT JOIN tabela ON condicao");
        assert_eq!(snippet_index("ljoin", "ljoin"), None);
        assert_eq!(snippet_index("SELECT * FROM a join", "join"), Some(1));
    }

    #[test]
    fn instrucoes_inteiras_so_no_comeco_e_select_apos_parentese() {
        for trigger in ["sel*", "selc", "ins", "upd", "del", "cte", "grp", "ord"] {
            assert!(snippet_index(trigger, trigger).is_some(), "{trigger}");
            assert_eq!(snippet_index(&format!("SELECT {trigger}"), trigger), None, "{trigger}");
            assert_eq!(snippet_index(&format!("SELECT\n{trigger}"), trigger), None, "{trigger}");
        }
        for trigger in ["sel*", "selc", "grp", "ord"] {
            assert!(snippet_index(&format!("SELECT ({trigger}"), trigger).is_some(), "{trigger}");
        }
        for trigger in ["ins", "upd", "del", "cte"] {
            assert_eq!(snippet_index(&format!("SELECT ({trigger}"), trigger), None, "{trigger}");
        }
    }

    #[test]
    fn snippet_nao_aparece_em_texto_comentario_ou_depois_de_ponto() {
        assert!(snippet_index("SELECT * FROM a join", "join").is_some());
        assert_eq!(snippet_index("SELECT xjoin", "join"), None);
        assert_eq!(snippet_index("SELECT 'join", "join"), None);
        assert_eq!(snippet_index("SELECT \"join", "join"), None);
        assert_eq!(snippet_index("SELECT `join", "join"), None);
        assert_eq!(snippet_index("SELECT * FROM a -- join", "join"), None);
        assert_eq!(snippet_index("SELECT * FROM a # join", "join"), None);
        assert_eq!(snippet_index("SELECT * FROM a /* join", "join"), None);
        assert_eq!(snippet_index("SELECT * FROM a t.join", "join"), None);
        assert_eq!(snippet_index("SELECT * FROM a t. join", "join"), None);
    }

    #[test]
    fn snippet_desliga_com_o_limite_do_autocomplete() {
        let c = Catalog::default();
        let text = format!("SELECT '{}'", "x".repeat(MAX_AUTO_SQL));
        assert!(complete(&c, &format!("{text} del"), text.len() + 4, false).is_none());
        let expanded = expanded_for("ord").expect("snippet");
        let prefix = " ".repeat(MAX_AUTO_SQL - expanded.text.len());
        assert!(snippet_index(&format!("{prefix}ord"), "ord").is_some());
        assert_eq!(snippet_index(&format!("{prefix} ord"), "ord"), None);
    }

    #[test]
    fn cursor_fora_do_texto_nao_entra_em_panico() {
        let c = Catalog::default();
        assert!(complete(&c, "SELECT ação", 100, true).is_none());
        assert!(complete(&c, "SELECT ação", 9, true).is_none()); // no meio do "ç"
    }

    #[test]
    fn texto_inserido_segue_a_v1() {
        assert_eq!(item(ItemKind::Kw, "select").insert_text("SEL"), "SELECT");
        assert_eq!(item(ItemKind::Kw, "select").insert_text("sel"), "select");
        assert_eq!(item(ItemKind::Kw, "select").insert_text(""), "select");
        assert_eq!(item(ItemKind::Fn, "count").insert_text("CO"), "COUNT(");
        assert_eq!(item(ItemKind::Fn, "count").insert_text("co"), "count(");
        assert_eq!(item(ItemKind::Table, "users").insert_text("us"), "users");
        assert_eq!(item(ItemKind::Table, "my table").insert_text("my"), "`my table`");
        assert_eq!(item(ItemKind::Table, "users").insert_text("`us"), "`users`");
        assert_eq!(item(ItemKind::Col, "1abc").insert_text(""), "`1abc`");
        // "1" não tem maiúscula: não conta como prefixo em maiúsculas
        assert_eq!(item(ItemKind::Kw, "end").insert_text("1"), "end");
    }
}
