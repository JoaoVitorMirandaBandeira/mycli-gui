//! Mapa do banco (#38): tabelas, colunas e ligações (FKs declaradas e deduzidas pelo nome),
//! e a exportação em Mermaid (`erDiagram`).
//!
//! A dedução cobre os bancos legados (MyISAM, sem FK declarada): `cliente_id` ou `id_cliente`
//! apontam para a PK de uma coluna de `cliente`/`clientes`. A confiança sobe com o tipo
//! compatível e com o índice na coluna de origem.
//!
//! Em volta disso ficam as regras da aba "Mapa": foco em vizinhos ([`focus`]), layout automático
//! ([`layout`]), `JOIN` e `SELECT` pelo caminho mais curto ([`join_sql`], [`path_sql`]), o
//! `ALTER TABLE` de uma ligação deduzida ([`add_foreign_key_sql`]), o SVG ([`svg`]) e a conferência
//! de uma ligação deduzida nos dados ([`conferencia_sql`]), que a camada de banco roda só no clique.
//! Tudo é texto ou cálculo: nada aqui executa SQL.
use std::collections::HashMap;
use std::fmt::Write as _;

mod conferir;
mod ddl;
mod focus;
mod join;
mod layout;
mod svg;

pub use conferir::{AMOSTRA, Catalogo, Conferencia, TEMPO_SEGUNDOS, Tipo, conferencia_sql, limite_sql, recusa, resumo};
pub use ddl::add_foreign_key_sql;
pub use focus::{Focus, focus};
pub use join::{join_sql, path_sql};
pub use layout::{CARD_HEADER_HEIGHT, CARD_ROW_HEIGHT, Card, Layout, layout};
pub use svg::svg;

/// Coluna de uma tabela do mapa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErColumn {
    pub name: String,
    /// `column_type` do servidor (`int(10) unsigned`, `varchar(80)`…).
    pub ty: String,
    pub primary: bool,
    /// A coluna é a primeira de algum índice (`column_key` `PRI`, `UNI` ou `MUL`).
    pub indexed: bool,
}

/// Tabela (ou view) do mapa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErTable {
    pub name: String,
    pub columns: Vec<ErColumn>,
}

impl ErTable {
    /// A PK, quando é de uma coluna só.
    fn single_pk(&self) -> Option<&ErColumn> {
        let mut pk = self.columns.iter().filter(|c| c.primary);
        match (pk.next(), pk.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    }
}

/// Quanto confiar numa ligação deduzida.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    /// Só o nome bate: os tipos não são compatíveis.
    Low,
    /// Nome e tipo batem, sem índice na coluna de origem.
    Medium,
    /// Nome, tipo e índice na coluna de origem.
    High,
}

impl Confidence {
    pub fn label(self) -> &'static str {
        match self {
            Confidence::Low => "baixa",
            Confidence::Medium => "média",
            Confidence::High => "alta",
        }
    }
}

/// De onde vem a ligação.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// FK declarada no banco.
    Declared,
    /// Deduzida pelo nome da coluna, sem FK no banco.
    Inferred(Confidence),
}

/// Ligação `from(from_columns)` → `to(to_columns)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub from: String,
    pub from_columns: Vec<String>,
    pub to: String,
    pub to_columns: Vec<String>,
    pub origin: Origin,
}

/// Tabelas que a coluna pode apontar: `cliente_id` e `id_cliente` → `cliente`, `clientes`,
/// `clientees` e, com `y` no fim, `clienties` (`category_id` → `categories`).
fn candidate_tables(column: &str) -> Vec<String> {
    let lower = column.to_ascii_lowercase();
    let stem = if let Some(s) = lower.strip_suffix("_id") {
        &column[..s.len()]
    } else if lower.starts_with("id_") {
        &column[3..]
    } else {
        return vec![];
    };
    if stem.is_empty() {
        return vec![];
    }
    let mut out = vec![stem.to_string(), format!("{stem}s"), format!("{stem}es")];
    if let Some(base) = stem.strip_suffix(['y', 'Y']) {
        out.push(format!("{base}ies"));
    }
    out
}

/// Tipo base, sem largura, `unsigned` nem `zerofill`: `int(10) unsigned` → `int`.
fn base_type(ty: &str) -> String {
    let lower = ty.trim().to_ascii_lowercase();
    let end = lower.find(['(', ' ']).unwrap_or(lower.len());
    lower[..end].to_string()
}

/// Tipos que podem guardar o mesmo valor de chave: inteiros entre si, textos curtos entre si,
/// os demais só com o mesmo tipo base.
fn compatible(a: &str, b: &str) -> bool {
    const INTS: [&str; 6] = ["tinyint", "smallint", "mediumint", "int", "integer", "bigint"];
    const TEXTS: [&str; 2] = ["char", "varchar"];
    let (a, b) = (base_type(a), base_type(b));
    a == b
        || (INTS.contains(&a.as_str()) && INTS.contains(&b.as_str()))
        || (TEXTS.contains(&a.as_str()) && TEXTS.contains(&b.as_str()))
}

/// Ligações deduzidas pelo nome: cada coluna `<nome>_id`/`id_<nome>` fora de uma FK declarada
/// aponta para a PK de uma coluna da primeira tabela candidata que existe (nome exato antes de
/// diferença de caixa), nunca para a própria tabela.
pub fn infer(tables: &[ErTable], declared: &[Relation]) -> Vec<Relation> {
    let find = |name: &str| {
        tables.iter().find(|t| t.name == name).or_else(|| tables.iter().find(|t| t.name.eq_ignore_ascii_case(name)))
    };
    let mut out = vec![];
    for table in tables {
        for column in table.columns.iter().filter(|c| !c.primary || table.single_pk().is_none()) {
            let covered = declared.iter().any(|r| r.from == table.name && r.from_columns.contains(&column.name));
            if covered {
                continue;
            }
            let target = candidate_tables(&column.name)
                .iter()
                .filter_map(|n| find(n))
                .find(|t| t.name != table.name && t.single_pk().is_some());
            let Some(target) = target else { continue };
            let pk = target.single_pk().expect("filtrada acima");
            let confidence = match (compatible(&column.ty, &pk.ty), column.indexed) {
                (false, _) => Confidence::Low,
                (true, false) => Confidence::Medium,
                (true, true) => Confidence::High,
            };
            out.push(Relation {
                from: table.name.clone(),
                from_columns: vec![column.name.clone()],
                to: target.name.clone(),
                to_columns: vec![pk.name.clone()],
                origin: Origin::Inferred(confidence),
            });
        }
    }
    out
}

/// Nome de entidade, sempre entre aspas (sem aspas dentro): sem aspas, nomes como `class`,
/// `style`, `to`, `one`, `u` ou `u-x` são palavras reservadas do `erDiagram` e quebram o
/// diagrama inteiro.
fn entity(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "'"))
}

/// Palavra para tipo e nome de atributo: o que não for letra, dígito ou `_` vira `_`; começa
/// com `_` se não começar por letra ou `_`, ou se for `pk`, `fk` ou `uk` (as chaves do
/// `erDiagram`, em qualquer caixa).
fn word(text: &str) -> String {
    let mut out: String = text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    let reserved = ["pk", "fk", "uk"].iter().any(|k| out.eq_ignore_ascii_case(k));
    if reserved || !out.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        out.insert(0, '_');
    }
    out
}

/// O mapa em Mermaid `erDiagram`: cada tabela com as colunas (tipo base, `PK`, `FK`) e cada
/// ligação do lado referenciado (`||`) para o lado que referencia (`o{`). A linha é contínua
/// para FK declarada e tracejada para a deduzida, com a confiança no rótulo.
pub fn mermaid(tables: &[ErTable], relations: &[Relation]) -> String {
    let mut out = String::from("erDiagram\n");
    for t in tables {
        let _ = writeln!(out, "    {} {{", entity(&t.name));
        for c in &t.columns {
            let fk = relations.iter().any(|r| r.from == t.name && r.from_columns.contains(&c.name));
            let keys: Vec<&str> = [(c.primary, "PK"), (fk, "FK")].iter().filter(|k| k.0).map(|k| k.1).collect();
            let mut ty = base_type(&c.ty);
            if ty.is_empty() {
                ty = "unknown".into();
            }
            let _ = write!(out, "        {} {}", word(&ty), word(&c.name));
            if !keys.is_empty() {
                let _ = write!(out, " {}", keys.join(","));
            }
            out.push('\n');
        }
        out.push_str("    }\n");
    }
    for r in relations {
        let (line, note) = match r.origin {
            Origin::Declared => ("--", String::new()),
            Origin::Inferred(c) => ("..", format!(" (deduzida, {})", c.label())),
        };
        let label = format!("{}{note}", r.from_columns.join(", ")).replace('"', "'");
        let _ = writeln!(out, "    {} ||{line}o{{ {} : \"{label}\"", entity(&r.to), entity(&r.from));
    }
    out
}

/// Erros das consultas do mapa. A mensagem vai para a tela, então nomeia o que falhou.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ErError {
    #[error("a tabela `{0}` não está no mapa")]
    UnknownTable(String),
    #[error("a coluna `{column}` não existe na tabela `{table}`")]
    UnknownColumn { table: String, column: String },
    #[error("a ligação de `{0}` tem colunas de origem e destino de tamanhos diferentes, ou nenhuma")]
    BadLink(String),
    #[error("sem caminho de ligações a partir da primeira tabela escolhida até: {0}")]
    NoPath(String),
    #[error("escolha pelo menos duas tabelas diferentes")]
    TooFew,
    #[error("a ligação {0} já é uma FK declarada no banco")]
    Declared(String),
    #[error("o foco aceita 1 ou 2 saltos, não {0}")]
    Hops(u8),
    #[error("a conferência só lê ligação de uma coluna: {0}")]
    Composta(String),
    #[error(
        "`{origem}` e `{destino}` têm tipos diferentes: o servidor não usaria o índice do destino e leria a tabela inteira"
    )]
    TiposDiferentes { origem: String, destino: String },
}

/// Posição de cada tabela pelo nome exato (`Users` e `users` são tabelas diferentes). Com nome
/// repetido, vale a primeira. Nunca se itera sobre este mapa para produzir saída.
fn index(tables: &[ErTable]) -> HashMap<&str, usize> {
    let mut out = HashMap::new();
    for (i, t) in tables.iter().enumerate() {
        out.entry(t.name.as_str()).or_insert(i);
    }
    out
}

/// Ligações com as duas pontas no mapa, como `(posição, origem, destino)`. Autorreferências entram;
/// quem as usa decide se as ignora. As ligações com ponta fora do mapa ficam de fora.
fn ends(names: &HashMap<&str, usize>, relations: &[Relation]) -> Vec<(usize, usize, usize)> {
    relations
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, *names.get(r.from.as_str())?, *names.get(r.to.as_str())?)))
        .collect()
}

/// Índices de origem e destino de uma ligação, depois de conferir que as colunas existem nas
/// tabelas e que as duas listas têm o mesmo tamanho (sem `zip` que corte em silêncio).
fn link_ends(tables: &[ErTable], names: &HashMap<&str, usize>, r: &Relation) -> Result<(usize, usize), ErError> {
    let from = *names.get(r.from.as_str()).ok_or_else(|| ErError::UnknownTable(r.from.clone()))?;
    let to = *names.get(r.to.as_str()).ok_or_else(|| ErError::UnknownTable(r.to.clone()))?;
    if r.from_columns.is_empty() || r.from_columns.len() != r.to_columns.len() {
        return Err(ErError::BadLink(r.from.clone()));
    }
    for (idx, cols) in [(from, &r.from_columns), (to, &r.to_columns)] {
        let table = &tables[idx];
        for column in cols {
            if !table.columns.iter().any(|c| &c.name == column) {
                return Err(ErError::UnknownColumn { table: table.name.clone(), column: column.clone() });
            }
        }
    }
    Ok((from, to))
}

/// Ligação por extenso para mensagens: `pedidos(cliente_id) → clientes(id)`.
fn link_label(r: &Relation) -> String {
    format!("{}({}) → {}({})", r.from, r.from_columns.join(", "), r.to, r.to_columns.join(", "))
}

/// Texto de uma coluna no SVG: nome e tipo base (`enum(...)` vira `enum`).
fn column_label(c: &ErColumn) -> String {
    let ty = base_type(&c.ty);
    if ty.is_empty() { c.name.clone() } else { format!("{}  {ty}", c.name) }
}

/// Linha de uma coluna no cartão da tela, como é desenhada: marcador (`PK`, `IX` ou `·`) e o texto
/// de `column_label`. O tipo completo não entra aqui; quem quiser vê-lo abre a dica da linha.
pub fn card_row(c: &ErColumn) -> String {
    let marker = if c.primary {
        "PK"
    } else if c.indexed {
        "IX"
    } else {
        "·"
    };
    format!("{marker} {}", column_label(c))
}

#[cfg(test)]
mod fixtures {
    use super::*;

    /// Coluna comum, de tipo `ty`.
    pub fn col(name: &str, ty: &str) -> ErColumn {
        ErColumn { name: name.into(), ty: ty.into(), primary: false, indexed: false }
    }

    /// Coluna de chave primária (com índice), de tipo `ty`.
    pub fn pk(name: &str, ty: &str) -> ErColumn {
        ErColumn { name: name.into(), ty: ty.into(), primary: true, indexed: true }
    }

    pub fn table(name: &str, columns: Vec<ErColumn>) -> ErTable {
        ErTable { name: name.into(), columns }
    }

    /// Ligação `from(from_columns)` → `to(to_columns)`.
    pub fn link(from: &str, from_columns: &[&str], to: &str, to_columns: &[&str], origin: Origin) -> Relation {
        Relation {
            from: from.into(),
            from_columns: from_columns.iter().map(|c| c.to_string()).collect(),
            to: to.into(),
            to_columns: to_columns.iter().map(|c| c.to_string()).collect(),
            origin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, ty: &str, primary: bool, indexed: bool) -> ErColumn {
        ErColumn { name: name.into(), ty: ty.into(), primary, indexed }
    }

    #[test]
    fn linha_do_cartao_mostra_marcador_e_tipo_base() {
        assert_eq!(card_row(&col("id", "int(10) unsigned", true, true)), "PK id  int");
        assert_eq!(card_row(&col("cliente_id", "int(11)", false, true)), "IX cliente_id  int");
        assert_eq!(card_row(&col("status", "enum('pendente','concluido')", false, false)), "· status  enum");
    }

    fn sample() -> Vec<ErTable> {
        vec![
            ErTable {
                name: "clientes".into(),
                columns: vec![col("id", "int(10) unsigned", true, true), col("nome", "varchar(80)", false, false)],
            },
            ErTable { name: "category".into(), columns: vec![col("id", "bigint", true, true)] },
            ErTable { name: "pares".into(), columns: vec![col("a", "int", true, true), col("b", "int", true, true)] },
            ErTable {
                name: "pedidos".into(),
                columns: vec![
                    col("id", "int", true, true),
                    col("cliente_id", "int(11)", false, true),
                    col("id_categoria", "int", false, false),
                    col("category_id", "int", false, false),
                    col("par_id", "int", false, true),
                    col("vendedor_id", "int", false, true),
                    col("pedido_id", "varchar(10)", false, false),
                ],
            },
            ErTable {
                name: "itens".into(),
                columns: vec![col("id", "int", true, true), col("pedido_id", "char(8)", false, false)],
            },
        ]
    }

    #[test]
    fn candidatas_pelo_sufixo_e_pelo_prefixo() {
        assert_eq!(candidate_tables("cliente_id"), ["cliente", "clientes", "clientees"]);
        assert_eq!(candidate_tables("id_cliente"), ["cliente", "clientes", "clientees"]);
        assert_eq!(candidate_tables("category_ID"), ["category", "categorys", "categoryes", "categories"]);
        for none in ["id", "_id", "id_", "nome", "valid"] {
            assert!(candidate_tables(none).is_empty(), "{none}");
        }
    }

    #[test]
    fn tipos_compativeis() {
        assert!(compatible("int(11)", "int(10) unsigned"));
        assert!(compatible("bigint", "INT"));
        assert!(compatible("char(8)", "varchar(10)"));
        assert!(!compatible("varchar(10)", "int"));
        assert!(compatible("date", "date"));
        assert!(!compatible("date", "datetime"));
    }

    #[test]
    fn deduz_com_confianca_e_respeita_fk_declarada() {
        let tables = sample();
        let declared = vec![Relation {
            from: "pedidos".into(),
            from_columns: vec!["vendedor_id".into()],
            to: "clientes".into(),
            to_columns: vec!["id".into()],
            origin: Origin::Declared,
        }];
        let inferred = infer(&tables, &declared);
        let got: Vec<(&str, &str, &str, Origin)> =
            inferred.iter().map(|r| (r.from.as_str(), r.from_columns[0].as_str(), r.to.as_str(), r.origin)).collect();
        // id_categoria: não há `categoria`; par_id: PK composta; vendedor_id: FK declarada;
        // pedido_id em pedidos: não aponta para a própria tabela
        assert_eq!(
            got,
            [
                ("pedidos", "cliente_id", "clientes", Origin::Inferred(Confidence::High)),
                ("pedidos", "category_id", "category", Origin::Inferred(Confidence::Medium)),
                ("itens", "pedido_id", "pedidos", Origin::Inferred(Confidence::Low)),
            ]
        );
    }

    #[test]
    fn nome_exato_antes_da_caixa() {
        let tables = vec![
            ErTable { name: "Users".into(), columns: vec![col("id", "int", true, true)] },
            ErTable { name: "users".into(), columns: vec![col("uid", "int", true, true)] },
            ErTable { name: "log".into(), columns: vec![col("user_id", "int", false, true)] },
        ];
        let r = infer(&tables, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].to.as_str(), r[0].to_columns[0].as_str()), ("users", "uid"));
    }

    #[test]
    fn mermaid_com_declarada_e_deduzida() {
        let tables = vec![
            ErTable {
                name: "clientes".into(),
                columns: vec![col("id", "int(10) unsigned", true, true), col("nome", "varchar(80)", false, false)],
            },
            ErTable {
                name: "pedidos".into(),
                columns: vec![
                    col("id", "int", true, true),
                    col("cliente_id", "int", false, true),
                    col("valor total", "decimal(10,2)", false, false),
                ],
            },
            ErTable { name: "log de \"uso\"".into(), columns: vec![] },
        ];
        let relations = vec![
            Relation {
                from: "pedidos".into(),
                from_columns: vec!["cliente_id".into()],
                to: "clientes".into(),
                to_columns: vec!["id".into()],
                origin: Origin::Declared,
            },
            Relation {
                from: "pedidos".into(),
                from_columns: vec!["cliente_id".into()],
                to: "clientes".into(),
                to_columns: vec!["id".into()],
                origin: Origin::Inferred(Confidence::High),
            },
        ];
        assert_eq!(
            mermaid(&tables, &relations),
            "erDiagram\n\
             \x20   \"clientes\" {\n\
             \x20       int id PK\n\
             \x20       varchar nome\n\
             \x20   }\n\
             \x20   \"pedidos\" {\n\
             \x20       int id PK\n\
             \x20       int cliente_id FK\n\
             \x20       decimal valor_total\n\
             \x20   }\n\
             \x20   \"log de 'uso'\" {\n\
             \x20   }\n\
             \x20   \"clientes\" ||--o{ \"pedidos\" : \"cliente_id\"\n\
             \x20   \"clientes\" ||..o{ \"pedidos\" : \"cliente_id (deduzida, alta)\"\n"
        );
    }

    #[test]
    fn palavras_validas_para_o_mermaid() {
        assert_eq!(word("2fa"), "_2fa");
        assert_eq!(word("ação"), "a__o");
        for key in ["pk", "FK", "Uk"] {
            assert_eq!(word(key), format!("_{key}"));
        }
        assert_eq!(word("pk_id"), "pk_id");
    }

    #[test]
    fn entidades_reservadas_vao_entre_aspas() {
        for name in ["class", "STYLE", "classDef", "to", "one", "Many", "u", "accTitle", "accDescr", "u-x", "one-x"] {
            assert_eq!(entity(name), format!("\"{name}\""));
        }
        let tables = vec![ErTable { name: "class".into(), columns: vec![col("PK", "int", true, true)] }];
        assert_eq!(mermaid(&tables, &[]), "erDiagram\n    \"class\" {\n        int _PK PK\n    }\n");
    }
}
