//! Chaves de comparação: o que MySQL 5.7/8 e MariaDB mostram de jeitos diferentes mas significa
//! o mesmo. Só a comparação usa estas chaves; o script e o relatório usam o texto original.
//! Trechos de SQL são separados em tokens pelo analisador da `sql`: textos, crases e comentários
//! saem como estão, e só o espaço entre os demais tokens é normalizado.
use super::model::Padrao;
use crate::sql::{Token, TokenKind, lex};

const INTEIROS: [&str; 6] = ["tinyint", "smallint", "mediumint", "int", "integer", "bigint"];

/// Espaços colapsados e aparados, fora de textos, crases e comentários.
fn compacta(texto: &str) -> String {
    chave_de_tokens(&lex(texto), false)
}

/// Junta os tokens: cada um sai como está, com um espaço onde o texto tinha espaço. Depois de
/// comentário de linha vai quebra de linha, para o código seguinte não cair dentro do comentário.
/// Com `timestamp`, `current_timestamp()` e `CURRENT_TIMESTAMP` viram o mesmo `current_timestamp`.
fn chave_de_tokens(tokens: &[Token<'_>], timestamp: bool) -> String {
    let mut out = String::new();
    let mut apos_comentario_de_linha = false;
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        let (texto, ocupados) = match current_timestamp_em(tokens, i) {
            Some(ocupados) if timestamp => ("current_timestamp", ocupados),
            _ => (t.text, 1),
        };
        if !out.is_empty() {
            if apos_comentario_de_linha {
                out.push('\n');
            } else if t.sp {
                out.push(' ');
            }
        }
        out.push_str(texto);
        apos_comentario_de_linha =
            t.kind == TokenKind::Comment && (t.text.starts_with("--") || t.text.starts_with('#'));
        i += ocupados;
    }
    out
}

/// `current_timestamp` (sem diferença de caixa) com `()` logo depois, se houver: quantos tokens ocupa.
/// `current_timestamp(6)` fica como está, com o argumento.
fn current_timestamp_em(tokens: &[Token<'_>], i: usize) -> Option<usize> {
    let t = tokens.get(i)?;
    if t.kind != TokenKind::Word || !t.text.eq_ignore_ascii_case("current_timestamp") {
        return None;
    }
    let abre = tokens.get(i + 1).is_some_and(|x| x.kind == TokenKind::Op && x.text == "(");
    let fecha = tokens.get(i + 2).is_some_and(|x| x.kind == TokenKind::Op && x.text == ")");
    Some(if abre && fecha { 3 } else { 1 })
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
/// token, fora de textos e crases. Literais mantêm a caixa, porque `'A'` e `'a'` são valores
/// diferentes.
pub fn chave_expressao(expressao: &str) -> String {
    let tokens = lex(expressao);
    let mut interna: &[Token<'_>] = &tokens;
    // MySQL mostra `(`n` * 2)` e MariaDB `` `n` * 2 ``: tira o par que envolve a expressão toda.
    while interna.len() >= 2 && interna[0].kind == TokenKind::Op && interna[0].text == "(" && fecha_no_fim(interna) {
        interna = &interna[1..interna.len() - 1];
    }
    chave_de_tokens(interna, true)
}

/// `true` quando o primeiro `(` de `tokens` fecha no último token. Parênteses dentro de textos,
/// crases e comentários não são tokens de parêntese, então não contam.
fn fecha_no_fim(tokens: &[Token<'_>]) -> bool {
    let mut profundidade = 0usize;
    for (i, t) in tokens.iter().enumerate() {
        if t.kind != TokenKind::Op {
            continue;
        }
        match t.text {
            "(" => profundidade += 1,
            ")" => {
                profundidade = profundidade.saturating_sub(1);
                if profundidade == 0 {
                    return i + 1 == tokens.len();
                }
            }
            _ => {}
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
    let tokens = lex(definicao);
    let mut sem_fim: &[Token<'_>] = &tokens;
    while let Some((ultimo, antes)) = sem_fim.split_last() {
        if ultimo.kind != TokenKind::Op || ultimo.text != ";" {
            break;
        }
        sem_fim = antes;
    }
    chave_de_tokens(sem_fim, false)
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
        assert_eq!(chave_definicao("SELECT 1;;"), chave_definicao("SELECT 1"));
    }

    #[test]
    fn espacos_dentro_de_texto_e_crase_contam() {
        assert_ne!(chave_definicao("SELECT 'a  b'"), chave_definicao("SELECT 'a b'"));
        assert_ne!(chave_definicao("SELECT \"a  b\""), chave_definicao("SELECT \"a b\""));
        assert_ne!(chave_definicao("SELECT `a  b` FROM t"), chave_definicao("SELECT `a b` FROM t"));
        assert_ne!(chave_expressao("'a  b'"), chave_expressao("'a b'"));
        assert_ne!(chave_expressao("`a  b`"), chave_expressao("`a b`"));
        assert_ne!(chave_tipo("enum('a  b')"), chave_tipo("enum('a b')"));
        // o texto sai como está, inclusive a caixa e as aspas dobradas
        assert_eq!(chave_definicao("SELECT 'It''s  X'"), "SELECT 'It''s  X'");
    }

    #[test]
    fn espacos_fora_de_texto_nao_contam() {
        assert_eq!(chave_definicao("SELECT  1,\n  2 FROM   t"), chave_definicao("SELECT 1, 2 FROM t"));
        assert_eq!(chave_expressao("(`a`  +\n `b`)"), chave_expressao("`a` + `b`"));
        assert_eq!(chave_definicao("SELECT 1"), "SELECT 1");
    }

    #[test]
    fn comentario_de_linha_nao_engole_o_codigo() {
        // sem quebra de linha, o `FROM` cairia dentro do comentário: as chaves têm de diferir
        assert_ne!(chave_definicao("SELECT 1 -- x\nFROM t"), chave_definicao("SELECT 1 -- x FROM t"));
        assert_ne!(chave_definicao("SELECT 1 # x\nFROM t"), chave_definicao("SELECT 1 # x FROM t"));
        // a quebra de linha depois do comentário não muda nada
        assert_eq!(chave_definicao("SELECT 1 -- x\n  FROM t"), chave_definicao("SELECT 1 -- x\nFROM t"));
        assert_eq!(chave_definicao("SELECT 1 -- x"), chave_definicao("SELECT 1 -- x\n"));
        // comentário de bloco não quebra a linha: o código segue na mesma linha
        assert_eq!(chave_definicao("SELECT 1 /* x */ FROM t"), "SELECT 1 /* x */ FROM t");
    }

    #[test]
    fn current_timestamp_so_fora_de_texto() {
        assert_eq!(chave_expressao("CURRENT_TIMESTAMP()"), "current_timestamp");
        assert_eq!(chave_expressao("current_timestamp ()"), "current_timestamp");
        assert_eq!(chave_expressao("current_timestamp(6)"), "current_timestamp(6)");
        // dentro de texto ou de crase, o nome fica como está
        assert_eq!(chave_expressao("'CURRENT_TIMESTAMP()'"), "'CURRENT_TIMESTAMP()'");
        assert_eq!(chave_expressao("`current_timestamp`"), "`current_timestamp`");
        assert_ne!(chave_expressao("'current_timestamp'"), chave_expressao("current_timestamp"));
        // identificador que só contém o nome não é trocado
        assert_eq!(chave_expressao("my_current_timestamp_col"), "my_current_timestamp_col");
    }
}
