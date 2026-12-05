//! Diagnósticos do plano (varredura completa, JOIN sem índice, estimativa chutada, …) e as
//! sugestões de índice. Especificado por `tests/spec/plan-core.json`; segue o `PlanCore.analyze`.
use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use super::cost::out_rows;
use super::format::{fmt_n, pct_s};
use super::json::{js_string, truthy};
use super::model::{Kind, Node, Plan};
use crate::num::{pt_br_text, to_fixed};

/// Gravidade, da mais alta para a mais baixa (a ordem em que o app mostra).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    High,
    Medium,
    Low,
    Info,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Self::High => "hi",
            Self::Medium => "md",
            Self::Low => "lo",
            Self::Info => "inf",
        }
    }
}

/// Correção sugerida: o SQL e o porquê.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub sql: String,
    pub why: String,
}

#[derive(Debug, Clone)]
pub struct Insight {
    pub sev: Severity,
    /// Posição do nó na visita em pré-ordem (raiz = 0).
    pub node: usize,
    pub title: String,
    pub text: String,
    pub fix: Option<Fix>,
    /// Parte do nó no custo total: desempata a ordem.
    pub pct: f64,
}

/// Tabela real por trás de um alias do plano (chaves em minúsculas, como o app monta pelo SQL).
pub type Aliases = HashMap<String, String>;

/// Nome da tabela de um nó: o plano traz o alias, o app sabe a tabela.
pub fn real_name(aliases: &Aliases, n: &Node) -> String {
    let title = n.title.clone().unwrap_or_default();
    aliases.get(&title.to_lowercase()).cloned().unwrap_or(title)
}

/// `Intl.NumberFormat('pt-BR', {maximumFractionDigits: 2})`.
pub fn nf(x: f64) -> String {
    pt_br_text(&to_fixed(x, 2))
}

/// `` `app`.`i`.`status` `` vira `i.status`.
pub fn clean_cond(s: &str) -> String {
    static QUALIFIED: OnceLock<Regex> = OnceLock::new();
    static QUOTED: OnceLock<Regex> = OnceLock::new();
    let qualified = QUALIFIED.get_or_init(|| Regex::new(r"`[^`]+`\.(`[^`]+`\.`[^`]+`)").unwrap());
    let quoted = QUOTED.get_or_init(|| Regex::new(r"`([^`]*)`").unwrap());
    quoted.replace_all(&qualified.replace_all(s, "$1"), "$1").into_owned()
}

fn ws() -> String {
    format!(r"[{}]", r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}")
}

const REF: &str = r"(?:`[^`]+`|[A-Za-z0-9_$]+)";

/// Colunas da condição de uma tabela: igualdades, faixas e colunas de junção.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CondCols {
    pub eq: Vec<String>,
    pub rg: Vec<String>,
    pub jn: Vec<String>,
}

fn push_new(list: &mut Vec<String>, v: &str) {
    if !list.iter().any(|x| x == v) {
        list.push(v.to_string());
    }
}

pub fn cond_cols(n: &Node) -> CondCols {
    static JOIN: OnceLock<Regex> = OnceLock::new();
    static PLAIN: OnceLock<Regex> = OnceLock::new();
    static LITERAL: OnceLock<Regex> = OnceLock::new();
    let title = n.title.clone().unwrap_or_default();
    let cond = n.cond.as_deref().unwrap_or("");
    let mut out = CondCols::default();
    let col = format!(r"(?:{REF}\.)?({REF})\.({REF})");
    let join = JOIN.get_or_init(|| Regex::new(&format!(r"{col}{w}={w}{col}", w = format_args!("{}*", ws()))).unwrap());
    for m in join.captures_iter(cond) {
        let u = |i: usize| m[i].replace('`', "");
        let (l, lc, r, rc) = (u(1), u(2), u(3), u(4));
        if l == title && r != title {
            push_new(&mut out.jn, &lc);
        }
        if r == title && l != title {
            push_new(&mut out.jn, &rc);
        }
    }
    let column = Regex::new(&format!(
        r"(?i)`?{}`?\.`?([A-Za-z0-9_$]+)`?{w}*(=|<=>|like|in|>=|<=|>|<|between){w}*([^)]*)",
        regex::escape(&title),
        w = ws()
    ))
    .unwrap();
    let plain = PLAIN.get_or_init(|| Regex::new(r"^`?[A-Za-z0-9_$]+`?\.`?[A-Za-z0-9_$]+`?").unwrap());
    let literal = LITERAL.get_or_init(|| Regex::new(r"^'[^%_]").unwrap());
    for m in column.captures_iter(cond) {
        let (c, op, rhs) = (&m[1], m[2].to_lowercase(), crate::sql::trim_js(&m[3]));
        if plain.is_match(rhs) && op == "=" {
            continue; // coluna = outra coluna (junção)
        }
        if matches!(op.as_str(), "=" | "<=>" | "in") {
            push_new(&mut out.eq, c);
        } else if (op != "like" || literal.is_match(rhs))
            && !out.rg.iter().any(|x| x == c)
            && !out.eq.iter().any(|x| x == c)
        {
            out.rg.push(c.to_string());
        }
    }
    out
}

fn string_list(v: Option<&Value>) -> Vec<&str> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

/// Igualdades primeiro, depois uma coluna de faixa; com poucas colunas, completa com as usadas (cobertura).
pub fn suggest_index(n: &Node, tn: &str, inner: bool) -> Option<Fix> {
    let CondCols { eq, rg, jn } = cond_cols(n);
    let joined: Vec<&String> = if inner { jn.iter().collect() } else { vec![] };
    if joined.is_empty() && eq.is_empty() && rg.is_empty() {
        return None;
    }
    let is_joined = |c: &str| joined.iter().any(|j| j.as_str() == c);
    // "id" fica de fora: no InnoDB todo índice secundário já carrega a chave primária
    let mut cols: Vec<String> = joined.iter().map(|s| s.to_string()).collect();
    cols.extend(eq.iter().filter(|c| !is_joined(c)).cloned());
    cols.extend(rg.iter().filter(|c| !is_joined(c)).take(1).cloned());
    let used: Vec<String> = string_list(n.raw.get("used_columns"))
        .into_iter()
        .filter(|x| !cols.iter().any(|c| c == x) && *x != "id")
        .map(String::from)
        .collect();
    let cover: Vec<String> =
        if cols.len() + used.len() <= 5 { cols.iter().chain(&used).cloned().collect() } else { cols.clone() };
    let lead = if joined.is_empty() {
        String::new()
    } else {
        format!(
            "{} liga esta tabela à anterior: com índice, cada linha de fora vira uma busca direta em vez de uma varredura. ",
            joined.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
        )
    };
    let tail = if cover.len() > cols.len() {
        "Colunas do WHERE primeiro; as demais colunas usadas no fim tornam o índice de cobertura (não precisa ler a tabela). Confira os índices que já existem antes de criar."
    } else {
        "Colunas do WHERE, igualdades primeiro. Confira os índices que já existem antes de criar."
    };
    Some(Fix {
        sql: format!("CREATE INDEX ix_{tn}_{}\n  ON {tn} ({});", cols.join("_"), cover.join(", ")),
        why: format!("{lead}{tail}"),
    })
}

/// Seletividades fixas que o MySQL usa sem estatística: igualdade 10%, desigualdade 33,33%,
/// BETWEEN/LIKE 'x%' 11,11% — e os produtos delas quando há várias condições.
fn guess(filtered: Option<f64>) -> Option<&'static String> {
    static GUESS: OnceLock<HashMap<String, String>> = OnceLock::new();
    let map = GUESS.get_or_init(|| {
        let base = [(10.0, "igualdade"), (33.33, "desigualdade"), (11.11, "BETWEEN/LIKE")];
        let mut m = HashMap::new();
        for (x, a) in base {
            m.insert(to_fixed(x, 2), a.to_string());
            for (y, c) in base {
                m.insert(to_fixed(x * y / 100.0, 2), format!("{a} + {c}"));
            }
        }
        m
    });
    filtered.filter(|f| *f < 100.0).and_then(|f| map.get(&to_fixed(f, 2)))
}

/// Ordena por gravidade e, no empate, pela maior parte do custo (estável).
pub fn sort_insights(list: &mut [Insight]) {
    list.sort_by(|a, b| a.sev.cmp(&b.sev).then(b.pct.partial_cmp(&a.pct).unwrap_or(std::cmp::Ordering::Equal)));
}

/// Diagnósticos do plano, já ordenados.
pub fn insights(plan: &Plan, aliases: &Aliases) -> Vec<Insight> {
    let mut out = Vec::new();
    let mut counter = 0;
    visit(&plan.root, None, 0, aliases, &mut counter, &mut out);
    sort_insights(&mut out);
    out
}

fn visit(
    n: &Node,
    parent: Option<&Node>,
    index: usize,
    aliases: &Aliases,
    counter: &mut usize,
    out: &mut Vec<Insight>,
) {
    let id = *counter;
    *counter += 1;
    let mut add = |sev, title: String, text: String, fix: Option<Fix>| {
        out.push(Insight { sev, node: id, title, text, fix, pct: n.pct });
    };
    let tn = real_name(aliases, n);
    let title = n.title.clone().unwrap_or_default();
    if n.kind == Kind::Table {
        let (rows, fl) = (n.est.scan, n.est.filtered);
        let big = |min: f64| rows.is_some_and(|r| r >= min);
        let inner = (parent.is_some_and(|p| p.kind == Kind::Nl) && index > 0) || n.mult > 1.0;
        let access = n.access.as_deref();
        if access == Some("ALL") && big(1000.0) {
            let mut p = format!("Lê {} linhas ({} do custo)", fmt_n(rows), pct_s(Some(n.pct)));
            if let Some(f) = fl.filter(|f| *f < 100.0) {
                p += &format!(" para aproveitar {}%", nf(f));
            }
            p.push('.');
            if let Some(keys) = n.raw.get("possible_keys").and_then(Value::as_array) {
                p += &format!(
                    " Índices possíveis não usados: {}.",
                    keys.iter().map(js_string).collect::<Vec<_>>().join(", ")
                );
            }
            if inner && n.mult > 1.0 {
                p += &format!(" Isso se repete a cada execução da subquery ({}×).", fmt_n(Some(n.mult)));
            }
            add(
                if n.pct > 0.25 { Severity::High } else { Severity::Medium },
                format!("Varredura completa em {tn}"),
                p,
                suggest_index(n, &tn, inner),
            );
        } else if access == Some("index") && big(10000.0) {
            let cov = n.flags.iter().any(|f| f == "índice de cobertura");
            let key = n.key.clone().unwrap_or_default();
            let p = format!(
                "{} entradas do índice {key}.{}",
                fmt_n(rows),
                if cov {
                    " É de cobertura (não lê a tabela): aceitável quando a consulta precisa da tabela toda."
                } else {
                    " Além do índice, lê a tabela para cada entrada."
                }
            );
            add(
                if cov { Severity::Low } else { Severity::Medium },
                format!("Índice inteiro percorrido em {tn}"),
                p,
                None,
            );
        } else if fl.is_some_and(|f| f <= 15.0) && big(10000.0) && access != Some("ALL") {
            let p = format!(
                "Só {}% das {} linhas lidas pelo índice {} passam no WHERE.",
                nf(fl.unwrap()),
                fmt_n(rows),
                n.key.clone().unwrap_or_default()
            );
            add(Severity::Low, format!("Lê muito e aproveita pouco em {tn}"), p, suggest_index(n, &tn, inner));
        }
        static LIKE: OnceLock<Regex> = OnceLock::new();
        let like = LIKE.get_or_init(|| {
            Regex::new(&format!(r"(?i)(?:`?[A-Za-z0-9_$]+`?\.)?`?([A-Za-z0-9_$]+)`?{w}+like{w}+'%", w = ws())).unwrap()
        });
        if let Some(lk) = like.captures(n.cond.as_deref().unwrap_or("")).filter(|_| big(1000.0)) {
            let col = &lk[1];
            add(
                Severity::Low,
                format!("LIKE começando com % em {tn}"),
                "Um padrão que começa com % não aproveita índice comum: o MySQL compara linha por linha. Para buscar palavras, um índice FULLTEXT com MATCH … AGAINST resolve.".into(),
                Some(Fix {
                    sql: format!("ALTER TABLE {tn} ADD FULLTEXT INDEX ft_{tn}_{col} ({col});\n-- e na consulta, no lugar do LIKE:\n-- WHERE MATCH({col}) AGAINST ('palavra' IN BOOLEAN MODE)"),
                    why: "O FULLTEXT busca palavras inteiras (ou prefixos com *), não qualquer trecho do texto: confira se atende ao caso.".into(),
                }),
            );
        }
        if n.flags.iter().any(|f| f.starts_with("join buffer")) {
            let buffer = n
                .raw
                .get("using_join_buffer")
                .filter(|v| truthy(Some(v)))
                .map(js_string)
                .or_else(|| n.buffer.clone())
                .unwrap_or_else(|| "undefined".into());
            add(
                Severity::Medium,
                format!("JOIN sem índice em {tn}"),
                format!(
                    "O MySQL guarda linhas num buffer ({buffer}) porque não há índice na coluna de junção de {tn}."
                ),
                suggest_index(n, &tn, true),
            );
        }
        // filtered com valor padrão do MySQL = coluna sem índice nem histograma: a estimativa é um chute
        let cc = cond_cols(n);
        let key_parts = string_list(n.raw.get("used_key_parts"));
        let hc: Vec<&String> = cc.eq.iter().chain(&cc.rg).filter(|c| !key_parts.contains(&c.as_str())).collect();
        if let Some(g) = guess(fl).filter(|_| !hc.is_empty() && big(1000.0)) {
            let cols = hc.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
            add(
                Severity::Medium,
                format!("Estimativa chutada em {tn}"),
                format!("filtered = {}% é um valor padrão do MySQL ({g}): sem índice nem histograma em {cols}, ele não sabe quantas linhas passam no filtro. Com estimativas erradas, a ordem do JOIN e o plano podem ser ruins.", nf(fl.unwrap())),
                Some(Fix {
                    sql: format!("ANALYZE TABLE {tn} UPDATE HISTOGRAM ON {cols};"),
                    why: "O histograma ensina ao otimizador a distribuição real dos valores (MySQL 8.0+). Não muda dados nem índices; rode de novo quando os dados mudarem muito.".into(),
                }),
            );
        }
    }
    if n.kind == Kind::Op && n.flags.iter().any(|f| f == "filesort") && out_rows(n).unwrap_or(0.0) >= 1000.0 {
        add(
            Severity::Low,
            format!("{title} com ordenação (filesort)"),
            format!("Ordena cerca de {} linhas sem usar índice.", fmt_n(out_rows(n))),
            None,
        );
    }
    if n.kind == Kind::Op && n.flags.iter().any(|f| f == "tabela temporária") {
        add(Severity::Low, format!("Tabela temporária para {title}"), "Agrupar ou ordenar por colunas de tabelas diferentes, ou por expressões, obriga o MySQL a materializar o resultado.".into(), None);
    }
    if n.kind == Kind::Block && n.dependent {
        let runs = parent.and_then(out_rows).filter(|r| *r != 0.0 && !r.is_nan());
        let from = parent.map_or("fora".to_string(), |p| real_name(aliases, p));
        let times = runs.map_or(String::new(), |r| format!(": cerca de {} execuções", fmt_n(Some(r))));
        add(
            Severity::High,
            if n.sub { "Subquery dependente (correlacionada)" } else { "Tabela derivada dependente" }.into(),
            format!("Roda de novo para cada linha de {from}{times}. Reescrever como JOIN costuma resolver."),
            None,
        );
    }
    if n.kind == Kind::Msg {
        let lower = title.to_lowercase();
        if lower.contains("impossible") || lower.contains("no matching") {
            add(
                Severity::Info,
                "Nenhuma linha possível".into(),
                format!("O otimizador concluiu sem ler tabelas: \"{title}\"."),
                None,
            );
        }
    }
    for (i, c) in n.children.iter().enumerate() {
        visit(c, Some(n), i, aliases, counter, out);
    }
}
