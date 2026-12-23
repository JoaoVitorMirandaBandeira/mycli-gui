//! Snippets embutidos do editor: gatilho, descrição e modelo com marcadores.
//!
//! No modelo, `${1}` abre um marcador vazio e `${1:padrão}` um marcador com texto inicial.
//! A expansão devolve o texto final e a posição de cada marcador, na ordem em que aparecem.
use std::ops::Range;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snippet {
    pub trigger: &'static str,
    pub description: &'static str,
    pub template: &'static str,
}

/// Lista curta dos atalhos de SQL mais usados. `upd` e `del` sempre pedem o `WHERE`.
pub const SNIPPETS: &[Snippet] = &[
    Snippet {
        trigger: "sel*",
        description: "SELECT * com LIMIT 100",
        template: "SELECT * FROM ${1:tabela} LIMIT 100;",
    },
    Snippet { trigger: "selc", description: "Contagem por tabela", template: "SELECT COUNT(*) FROM ${1:tabela};" },
    Snippet {
        trigger: "ins",
        description: "Inserir linha",
        template: "INSERT INTO ${1:tabela} (${2:colunas}) VALUES (${3:valores});",
    },
    Snippet {
        trigger: "upd",
        description: "Atualizar linhas (com WHERE)",
        template: "UPDATE ${1:tabela} SET ${2:coluna} = ${3:valor} WHERE ${4:condicao};",
    },
    Snippet {
        trigger: "del",
        description: "Apagar linhas (com WHERE)",
        template: "DELETE FROM ${1:tabela} WHERE ${2:condicao};",
    },
    Snippet { trigger: "join", description: "Juntar duas tabelas", template: "JOIN ${1:tabela} ON ${2:condicao}" },
    Snippet {
        trigger: "ljoin",
        description: "LEFT JOIN entre tabelas",
        template: "LEFT JOIN ${1:tabela} ON ${2:condicao}",
    },
    Snippet {
        trigger: "cte",
        description: "Expressão WITH (CTE)",
        template: "WITH ${1:nome} AS (${2:consulta}) SELECT * FROM ${3:tabela};",
    },
    Snippet {
        trigger: "grp",
        description: "Agrupar com COUNT",
        template: "SELECT ${1:coluna}, COUNT(*) FROM ${2:tabela} GROUP BY ${3:coluna};",
    },
    Snippet {
        trigger: "ord",
        description: "Ordenar o resultado",
        template: "SELECT ${1:colunas} FROM ${2:tabela} ORDER BY ${3:coluna};",
    },
];

/// Texto que entra no editor e intervalos (em bytes) dos marcadores nesse texto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedSnippet {
    pub text: String,
    pub stops: Vec<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SnippetError {
    #[error("marcador sem índice na posição {0}")]
    MissingIndex(usize),
    #[error("marcador sem '}}' na posição {0}")]
    Unclosed(usize),
    #[error("marcador inválido na posição {0}")]
    Invalid(usize),
}

/// Lê um modelo com marcadores `${n}` / `${n:padrão}` e devolve o texto final e suas posições.
pub fn parse_template(template: &str) -> Result<ExpandedSnippet, SnippetError> {
    let mut text = String::with_capacity(template.len());
    let mut stops = Vec::new();
    let mut i = 0;
    while i < template.len() {
        let rest = &template[i..];
        if let Some(after_open) = rest.strip_prefix("${") {
            let digits = after_open.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return Err(SnippetError::MissingIndex(i));
            }
            let after_digits = &after_open[digits..];
            let after_marker = if after_digits.starts_with('}') {
                ("", i + 2 + digits + 1)
            } else if let Some(body) = after_digits.strip_prefix(':') {
                let Some(close) = body.find('}') else {
                    return Err(SnippetError::Unclosed(i));
                };
                (&body[..close], i + 2 + digits + 1 + close + 1)
            } else {
                return Err(SnippetError::Invalid(i));
            };
            let start = text.len();
            text.push_str(after_marker.0);
            stops.push(start..text.len());
            i = after_marker.1;
        } else {
            let Some(ch) = rest.chars().next() else { return Err(SnippetError::Invalid(i)) };
            text.push(ch);
            i += ch.len_utf8();
        }
    }
    Ok(ExpandedSnippet { text, stops })
}

/// Snippet cujo gatilho bate sem diferença de caixa.
pub fn snippet_for(trigger: &str) -> Option<&'static Snippet> {
    SNIPPETS.iter().find(|s| s.trigger.eq_ignore_ascii_case(trigger))
}

/// Texto final e marcadores do snippet com este gatilho.
pub fn expanded_for(trigger: &str) -> Option<ExpandedSnippet> {
    snippet_for(trigger).and_then(|s| parse_template(s.template).ok())
}

/// Todos os modelos já expandidos, lidos uma vez só para reconhecer a inserção no editor.
fn expansions() -> &'static [ExpandedSnippet] {
    static ALL: OnceLock<Vec<ExpandedSnippet>> = OnceLock::new();
    ALL.get_or_init(|| SNIPPETS.iter().filter_map(|s| parse_template(s.template).ok()).collect())
}

/// Reconhece quando `current` é `previous` com um gatilho trocado pelo modelo inteiro numa
/// única mudança, com o cursor logo depois do modelo. Devolve onde a inserção começou e o modelo.
pub fn accepted_at(previous: &str, current: &str, cursor: usize) -> Option<(usize, &'static ExpandedSnippet)> {
    if cursor > current.len() || !current.is_char_boundary(cursor) {
        return None;
    }
    for (snippet, expanded) in SNIPPETS.iter().zip(expansions()) {
        for inserted in [expanded.text.as_str(), expanded.text.trim_end_matches(';')] {
            let Some(insert_start) = cursor.checked_sub(inserted.len()) else {
                continue;
            };
            if !current.is_char_boundary(insert_start) || current.get(insert_start..cursor) != Some(inserted) {
                continue;
            }
            if inserted.len() != expanded.text.len()
                && !current[..insert_start].trim_end_matches(super::is_js_space).ends_with('(')
            {
                continue;
            }
            let trigger = snippet.trigger;
            let trigger_end = insert_start + trigger.len();
            if previous.len() != current.len() - inserted.len() + trigger.len()
                || !previous.is_char_boundary(insert_start)
                || !previous.is_char_boundary(trigger_end)
                || previous[..insert_start] != current[..insert_start]
                || !previous.get(insert_start..trigger_end).is_some_and(|text| text.eq_ignore_ascii_case(trigger))
                || previous.get(trigger_end..) != current.get(cursor..)
            {
                continue;
            }
            return Some((insert_start, expanded));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lista_curta_e_modelos_validos() {
        assert!((8..=12).contains(&SNIPPETS.len()), "{}", SNIPPETS.len());
        let mut triggers = std::collections::HashSet::new();
        for s in SNIPPETS {
            assert!(!s.description.is_empty(), "{}", s.trigger);
            assert!(triggers.insert(s.trigger), "gatilho repetido: {}", s.trigger);
            let expanded = parse_template(s.template).expect("modelo válido");
            assert!(!expanded.stops.is_empty(), "{} sem marcadores", s.trigger);
            assert_eq!(expanded_for(s.trigger).as_ref(), Some(&expanded));
        }
        assert_eq!(expansions().len(), SNIPPETS.len());
    }

    #[test]
    fn upd_e_del_sempre_tem_where() {
        for trigger in ["upd", "del"] {
            let s = snippet_for(trigger).expect("snippet");
            let expanded = parse_template(s.template).expect("modelo");
            assert!(expanded.text.to_uppercase().contains(" WHERE "), "{trigger}: {}", expanded.text);
        }
    }

    #[test]
    fn le_modelo_com_texto_final_e_posicoes() {
        let e = parse_template("UPDATE ${1:tabela} SET ${2:coluna} = ${3} WHERE ${4:a = b};").expect("modelo");
        assert_eq!(e.text, "UPDATE tabela SET coluna =  WHERE a = b;");
        let parts: Vec<&str> = e.stops.iter().map(|r| &e.text[r.clone()]).collect();
        assert_eq!(parts, vec!["tabela", "coluna", "", "a = b"]);
        assert_eq!(e.stops, vec![7..13, 18..24, 27..27, 34..39]);
    }

    #[test]
    fn reconhece_so_a_troca_do_gatilho_pelo_modelo_inteiro() {
        let del = expanded_for("del").expect("snippet del");
        let previous = "SELECT 1; del";
        let current = format!("SELECT 1; {}", del.text);
        let (start, expanded) = accepted_at(previous, &current, current.len()).expect("aceito");
        assert_eq!((start, expanded), (10, &del));
        assert_eq!(accepted_at(previous, &current, current.len() - 1), None);
        assert_eq!(accepted_at("", &del.text, del.text.len()), None);
        assert_eq!(accepted_at(previous, &format!("{previous} {};", del.text), current.len()), None);
        // Maiúsculas no gatilho continuam valendo.
        let previous = "UPD";
        let upd = expanded_for("upd").expect("snippet upd");
        let current = upd.text.clone();
        let (start, expanded) = accepted_at(previous, &current, current.len()).expect("aceito");
        assert_eq!((start, expanded), (0, &upd));
    }

    #[test]
    fn modelo_invalido_da_erro() {
        assert_eq!(parse_template("x ${} y"), Err(SnippetError::MissingIndex(2)));
        assert_eq!(parse_template("x ${1:abc"), Err(SnippetError::Unclosed(2)));
        assert_eq!(parse_template("x ${1!} y"), Err(SnippetError::Invalid(2)));
    }
}
