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

/// `tabela(coluna tipo, …)`, uma por linha, até `max_bytes`; as que não cabem viram uma nota.
pub fn schema_text(tables: &[TableSchema], max_bytes: usize) -> String {
    let mut out = String::new();
    for (i, t) in tables.iter().enumerate() {
        let cols: Vec<String> = t.columns.iter().map(|(n, ty)| format!("{n} {ty}")).collect();
        let line = format!("{}({})\n", t.name, cols.join(", "));
        if out.len() + line.len() > max_bytes {
            out.push_str(&format!("… mais {} tabela(s) omitida(s) por tamanho\n", tables.len() - i));
            break;
        }
        out.push_str(&line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(
            cut,
            "a(id int, nome varchar(80))\nb(id int, nome varchar(80))\n… mais 1 tabela(s) omitida(s) por tamanho\n"
        );
    }
}
