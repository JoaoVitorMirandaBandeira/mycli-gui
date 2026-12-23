//! O que vai junto com a pergunta: só o schema (nomes e tipos) das tabelas citadas no SQL,
//! cortado para caber em poucos KB.
use std::collections::HashSet;

use mygui_core::sql::{TokenKind, lex};

/// Teto do schema no prompt.
pub const MAX_SCHEMA_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSchema {
    pub name: String,
    /// (nome, tipo), na ordem da tabela.
    pub columns: Vec<(String, String)>,
}

/// Das tabelas conhecidas (`known`), as que o SQL cita, na ordem em que aparecem nele.
/// Compara sem caixa (o servidor pode diferenciar, mas aqui citar a mais é inofensivo).
pub fn cited_tables<'a>(sql: &str, known: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut words: Vec<String> = vec![];
    for t in lex(sql) {
        let word = match t.kind {
            TokenKind::Word => t.text.to_string(),
            TokenKind::Id => t.text.trim_matches('`').replace("``", "`"),
            _ => continue,
        };
        words.push(word.to_lowercase());
    }
    let mut known: Vec<&str> = known.into_iter().collect();
    known.sort_by_key(|name| words.iter().position(|w| *w == name.to_lowercase()).unwrap_or(usize::MAX));
    let mut seen = HashSet::new();
    known
        .into_iter()
        .filter(|name| words.contains(&name.to_lowercase()))
        .filter(|name| seen.insert(name.to_string()))
        .map(str::to_string)
        .collect()
}

/// `tabela(coluna tipo, …)`, uma por linha, até `max_bytes`; inclui nota de omissão se couber.
pub fn schema_text(tables: &[TableSchema], max_bytes: usize) -> String {
    let mut out = String::new();
    for (i, t) in tables.iter().enumerate() {
        let cols: Vec<String> = t.columns.iter().map(|(n, ty)| format!("{n} {ty}")).collect();
        let line = format!("{}({})\n", t.name, cols.join(", "));
        if out.len() + line.len() > max_bytes {
            let note = format!("… mais {} tabela(s) omitida(s) por tamanho\n", tables.len() - i);
            if out.len() + note.len() <= max_bytes {
                out.push_str(&note);
            }
            break;
        }
        out.push_str(&line);
    }
    out
}

/// Texto exato do schema para os novos prompts e para a futura prévia de contexto.
/// Prioriza citações no pedido, depois no SQL e por fim as vizinhas por FK que o chamador
/// já resolveu. Não consulta catálogo nem recebe linhas ou dados de conexão.
pub fn selected_context(pedido: &str, sql: &str, known: &[TableSchema], neighbors: &[TableSchema]) -> String {
    let lower = pedido.to_lowercase();
    let mut mentioned: Vec<_> = known
        .iter()
        .filter_map(|table| {
            if table.name.is_empty() {
                return None;
            }
            let name = table.name.to_lowercase();
            lower
                .match_indices(&name)
                .find(|(at, _)| {
                    let identifier = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
                    !lower[..*at].chars().next_back().is_some_and(identifier)
                        && !lower[*at + name.len()..].chars().next().is_some_and(identifier)
                })
                .map(|(at, _)| (at, table))
        })
        .collect();
    mentioned.sort_by_key(|(at, _)| *at);
    let cited = cited_tables(sql, known.iter().map(|t| t.name.as_str()));
    let mut seen = HashSet::new();
    let tables: Vec<_> = mentioned
        .into_iter()
        .map(|(_, t)| t)
        .chain(cited.iter().filter_map(|name| known.iter().find(|t| &t.name == name)))
        .chain(neighbors)
        .filter(|t| seen.insert(t.name.clone()))
        .cloned()
        .collect();
    schema_text(&tables, MAX_SCHEMA_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str) -> TableSchema {
        TableSchema { name: name.into(), columns: vec![("id".into(), "int".into())] }
    }

    #[test]
    fn contexto_combina_pedido_sql_e_vizinhas_sem_duplicar() {
        let known = [table("clientes"), table("pedidos"), table("itens"), table("oculta"), table("nome composto")];
        let context = selected_context(
            "Quero 'PEDIDOS', clientes e `nome composto`",
            "SELECT * FROM itens",
            &known,
            &[table("clientes"), table("produtos")],
        );
        assert_eq!(
            context,
            "pedidos(id int)\nclientes(id int)\nnome composto(id int)\nitens(id int)\nprodutos(id int)\n"
        );
        assert!(selected_context("subclientes clientes_extra", "SELECT 'oculta' -- pedidos", &known, &[]).is_empty());
        assert!(selected_context("", "", &[], &[]).is_empty());
        let prompt = crate::text_to_sql("liste", "", &context, "", "");
        assert!(prompt.user.contains(&format!("Schema:\n<DADOS>\n{context}\n</DADOS>")));
    }

    #[test]
    fn teto_inclui_nota_e_respeita_utf8() {
        let tables = [table("á"), table(&"é".repeat(MAX_SCHEMA_BYTES))];
        for max in [0, 1, 10, 20, 60, MAX_SCHEMA_BYTES] {
            let text = schema_text(&tables, max);
            assert!(text.len() <= max);
        }
        let context = selected_context("á", "", &tables, &tables[1..]);
        assert!(context.len() <= MAX_SCHEMA_BYTES);
        assert!(context.starts_with("á(id int)\n"));
        assert!(context.contains("omitida(s)"));
        let huge = table(&"é".repeat(MAX_SCHEMA_BYTES));
        assert!(selected_context(&huge.name, "", std::slice::from_ref(&huge), &[]).len() <= MAX_SCHEMA_BYTES);
        assert_eq!(schema_text(&[table("a")], 10), "a(id int)\n");
    }

    #[test]
    fn acha_as_tabelas_citadas_na_ordem_do_sql() {
        let known = ["clientes", "pedidos", "itens", "Produtos"];
        let sql = "SELECT * FROM pedidos p JOIN `clientes` c ON c.id = p.cliente_id -- itens\nWHERE 'produtos' = x";
        assert_eq!(cited_tables(sql, known), vec!["pedidos", "clientes"]);
        assert_eq!(cited_tables("select 1 from db.PRODUTOS", known), vec!["Produtos"]);
        assert!(cited_tables("select 1", known).is_empty());
    }

    #[test]
    fn schema_cabe_no_teto() {
        let t = |name: &str| TableSchema {
            name: name.into(),
            columns: vec![("id".into(), "int".into()), ("nome".into(), "varchar(80)".into())],
        };
        let tables = [t("a"), t("b"), t("c")];
        assert_eq!(schema_text(&tables[..1], 1000), "a(id int, nome varchar(80))\n");
        let cut = schema_text(&tables, 60);
        assert_eq!(cut, "a(id int, nome varchar(80))\nb(id int, nome varchar(80))\n");
    }
}
