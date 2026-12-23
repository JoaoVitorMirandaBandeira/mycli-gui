//! Chaves de comparação: o que MySQL 5.7/8 e MariaDB mostram de jeitos diferentes mas significa
//! o mesmo. Só a comparação usa estas chaves; o script e o relatório usam o texto original.
use super::model::Padrao;

const INTEIROS: [&str; 6] = ["tinyint", "smallint", "mediumint", "int", "integer", "bigint"];

/// Espaços colapsados e aparados.
fn compacta(texto: &str) -> String {
    texto.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Tipo sem largura de inteiro: `int(11)` e `int` são iguais. Com `zerofill` a largura é o
/// próprio formato, então fica. Os valores de `enum(...)` e `set(...)` mantêm a caixa.
pub fn chave_tipo(tipo: &str) -> String {
    let limpo = compacta(tipo);
    let minusculo = limpo.to_ascii_lowercase();
    let fim = minusculo.find(['(', ' ']).unwrap_or(minusculo.len());
    let base = &minusculo[..fim];
    let resto = &limpo[fim..];
    if base == "enum" || base == "set" {
        return format!("{base}{}", compacta(resto));
    }
    if INTEIROS.contains(&base)
        && !minusculo.contains("zerofill")
        && let Some(depois) = resto.trim_start().strip_prefix('(').and_then(|r| r.find(')').map(|i| &r[i + 1..]))
    {
        return compacta(&format!("{base} {}", depois.to_ascii_lowercase()));
    }
    minusculo
}

/// Troca todas as ocorrências de `de` (sem diferença de caixa) por `para`.
fn substitui_ci(texto: &str, de: &str, para: &str) -> String {
    let minusculo = texto.to_ascii_lowercase();
    let mut out = String::new();
    let mut resto = 0;
    for (i, _) in minusculo.match_indices(de) {
        out.push_str(&texto[resto..i]);
        out.push_str(para);
        resto = i + de.len();
    }
    out.push_str(&texto[resto..]);
    out
}

/// Conjunto de caracteres e collation: `utf8` é `utf8mb3`, e `utf8_*` é `utf8mb3_*`.
/// `utf8mb4` não muda.
pub fn chave_charset(nome: &str) -> String {
    let minusculo = nome.trim().to_ascii_lowercase();
    if minusculo == "utf8" {
        return "utf8mb3".into();
    }
    match minusculo.strip_prefix("utf8_") {
        Some(resto) => format!("utf8mb3_{resto}"),
        None => minusculo,
    }
}

/// Nome de coluna, índice ou tabela: sem diferença de caixa.
pub fn chave_nome(nome: &str) -> String {
    nome.to_ascii_lowercase()
}

/// Expressão SQL: espaços colapsados; `current_timestamp()` e `CURRENT_TIMESTAMP` são o mesmo
/// token. Literais mantêm a caixa, porque `'A'` e `'a'` são valores diferentes.
pub fn chave_expressao(expressao: &str) -> String {
    let compactada = compacta(expressao);
    let interna = sem_parenteses_externos(&compactada);
    let sem_parenteses = substitui_ci(interna, "current_timestamp()", "current_timestamp");
    substitui_ci(&sem_parenteses, "current_timestamp", "current_timestamp")
}

/// Tira o par de parênteses que envolve a expressão toda: MySQL mostra `(`n` * 2)` e MariaDB
/// `` `n` * 2 ``. Só tira quando o `(` inicial fecha no último caractere.
fn sem_parenteses_externos(expressao: &str) -> &str {
    let mut atual = expressao.trim();
    while atual.starts_with('(') && fecha_no_fim(atual) {
        atual = atual[1..atual.len() - 1].trim();
    }
    atual
}

/// `true` quando o primeiro `(` de `s` fecha exatamente no último caractere. Parênteses dentro de
/// aspas ou de crases não contam.
fn fecha_no_fim(s: &str) -> bool {
    let mut profundidade = 0usize;
    let mut aspas: Option<char> = None;
    for (i, c) in s.char_indices() {
        match (aspas, c) {
            (Some(a), _) if c == a => aspas = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => aspas = Some(c),
            (None, '(') => profundidade += 1,
            (None, ')') => {
                profundidade = profundidade.saturating_sub(1);
                if profundidade == 0 {
                    return i + c.len_utf8() == s.len();
                }
            }
            (None, _) => {}
        }
    }
    false
}

/// Padrão: texto compara o valor; expressão compara o SQL normalizado. Sem padrão é outra chave.
pub fn chave_padrao(padrao: Option<&Padrao>) -> String {
    match padrao {
        None => "<sem padrão>".into(),
        Some(Padrao::Texto(texto)) => format!("texto:{texto}"),
        Some(Padrao::Expressao(expressao)) => format!("expressão:{}", chave_expressao(expressao)),
    }
}

/// Marcas que o servidor põe no `extra` e que não são atributos de coluna: `DEFAULT_GENERATED`
/// (MySQL 8) e, em coluna gerada, `VIRTUAL`/`STORED`/`PERSISTENT`/`GENERATED`. A gerada é
/// descrita por `ColunaGerada`, então essas palavras saem do `extra`.
const MARCAS_DO_EXTRA: [&str; 5] = ["default_generated", "generated", "virtual", "stored", "persistent"];

fn tokens_do_extra(extra: &str) -> Vec<&str> {
    extra.split_whitespace().filter(|t| !MARCAS_DO_EXTRA.iter().any(|m| t.eq_ignore_ascii_case(m))).collect()
}

/// Atributos extras para comparar: sem marcas e com `current_timestamp()` normalizado.
pub fn chave_extra(extra: &str) -> String {
    let limpo = tokens_do_extra(extra).join(" ").to_ascii_lowercase();
    substitui_ci(&limpo, "current_timestamp()", "current_timestamp")
}

/// Atributos extras que vão para o SQL: sem as marcas (que o MySQL 8 mostra mas não aceita).
pub fn extra_sql(extra: &str) -> String {
    tokens_do_extra(extra).join(" ")
}

/// Ação de FK: `NO ACTION` e `RESTRICT` são o mesmo comportamento no InnoDB.
pub fn chave_acao(acao: &str) -> String {
    let maiuscula = compacta(&acao.to_ascii_uppercase());
    if maiuscula == "NO ACTION" { "RESTRICT".into() } else { maiuscula }
}

/// Definição de view ou rotina: espaços e `;` final não contam.
pub fn chave_definicao(definicao: &str) -> String {
    compacta(definicao).trim_end_matches(';').trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_diff::model::Padrao;

    #[test]
    fn largura_de_inteiro_nao_conta() {
        assert_eq!(chave_tipo("int(11)"), chave_tipo("INT"));
        assert_eq!(chave_tipo("tinyint(1)"), "tinyint");
        assert_eq!(chave_tipo("int(10) unsigned"), "int unsigned");
        assert_eq!(chave_tipo("int (11)  unsigned"), "int unsigned");
        assert_ne!(chave_tipo("int unsigned"), chave_tipo("int"));
        assert_eq!(chave_tipo("varchar(80)"), "varchar(80)");
        assert_eq!(chave_tipo("enum('int(11)','A')"), "enum('int(11)','A')");
        assert_ne!(chave_tipo("enum('A')"), chave_tipo("enum('a')"));
        assert_ne!(chave_tipo("int(10) unsigned zerofill"), chave_tipo("int unsigned zerofill"));
    }

    #[test]
    fn utf8_e_utf8mb3() {
        assert_eq!(chave_charset("utf8"), chave_charset("utf8mb3"));
        assert_eq!(chave_charset("utf8_general_ci"), chave_charset("UTF8MB3_GENERAL_CI"));
        assert_ne!(chave_charset("utf8mb4"), chave_charset("utf8mb3"));
        assert_eq!(chave_charset("utf8mb4_unicode_ci"), "utf8mb4_unicode_ci");
    }

    #[test]
    fn parenteses_externos_nao_mudam_a_expressao() {
        assert_eq!(chave_expressao("(`n` * 2)"), chave_expressao("`n` * 2"));
        assert_eq!(chave_expressao("((`a`))"), chave_expressao("`a`"));
        // parênteses que não envolvem a expressão toda ficam
        assert_ne!(chave_expressao("(`a`) + (`b`)"), chave_expressao("`a` + `b`"));
        assert_eq!(chave_expressao("(')' + `a`)"), chave_expressao("')' + `a`"));
    }

    #[test]
    fn current_timestamp_com_ou_sem_parenteses() {
        let a = chave_padrao(Some(&Padrao::Expressao("current_timestamp()".into())));
        let b = chave_padrao(Some(&Padrao::Expressao("CURRENT_TIMESTAMP".into())));
        assert_eq!(a, b);
        assert_ne!(chave_padrao(Some(&Padrao::Texto("0".into()))), chave_padrao(None));
        assert_ne!(
            chave_padrao(Some(&Padrao::Texto("CURRENT_TIMESTAMP".into()))),
            chave_padrao(Some(&Padrao::Expressao("CURRENT_TIMESTAMP".into())))
        );
    }

    #[test]
    fn extra_ignora_default_generated_e_normaliza_timestamp() {
        assert_eq!(
            chave_extra("DEFAULT_GENERATED on update CURRENT_TIMESTAMP()"),
            chave_extra("on update current_timestamp")
        );
        assert_eq!(chave_extra("on update CURRENT_TIMESTAMP(6)"), "on update current_timestamp(6)");
        assert_eq!(extra_sql("DEFAULT_GENERATED on update current_timestamp()"), "on update current_timestamp()");
        assert_eq!(extra_sql("auto_increment"), "auto_increment");
        assert_eq!(extra_sql("VIRTUAL GENERATED"), "");
        assert_eq!(chave_extra("STORED GENERATED"), chave_extra(""));
    }

    #[test]
    fn literal_de_expressao_mantem_a_caixa() {
        assert_ne!(chave_expressao("'A'"), chave_expressao("'a'"));
        assert_eq!(chave_expressao("CURRENT_TIMESTAMP"), chave_expressao("current_timestamp()"));
    }

    #[test]
    fn restrict_e_no_action_sao_iguais() {
        assert_eq!(chave_acao("NO ACTION"), chave_acao("restrict"));
        assert_eq!(chave_acao("cascade"), "CASCADE");
    }

    #[test]
    fn definicao_ignora_espacos_e_ponto_e_virgula_final() {
        assert_eq!(chave_definicao("CREATE VIEW v AS\n  SELECT 1;"), chave_definicao("CREATE VIEW v AS SELECT 1"));
    }
}
