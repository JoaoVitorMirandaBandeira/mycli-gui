//! Parâmetros da consulta (`:nome`, `${nome}` e `?`): acha os marcadores fora de textos,
//! comentários e identificadores, e troca cada um por um literal SQL seguro com o valor do
//! formulário. Um valor nunca sai do literal: texto com barra invertida ou caractere de controle
//! vira hexadecimal, que vale nos dois modos (`NO_BACKSLASH_ESCAPES` ligado ou não).
use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::format::{Token, TokenKind, lex};
use super::lexer::{Quotes, char_at, quoted, trivia};
use super::statements::statements;

/// Um marcador achado: a chave do campo (`nome`, ou `?1`, `?2`… para o `?`) e os bytes que ocupa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub key: String,
    pub from: usize,
    pub to: usize,
}

/// O valor escolhido no formulário.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Text(String),
    Number(String),
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParamError {
    #[error("Aspas ambíguas perto de um parâmetro: dentro de um texto, escreva a aspas como '' e não como \\'")]
    AmbiguousQuote,
    #[error("\"{0}\" não é um número válido")]
    InvalidNumber(String),
    #[error("Falta o valor do parâmetro {0}")]
    Missing(String),
    #[error("O comentário executável ou dica (/*!, /*M! ou /*+) não fecha com `*/` perto de um parâmetro")]
    UnclosedDirective,
    #[error(
        "O comentário executável ou dica (/*!, /*M! ou /*+) contém aspas, `#`, `--` ou `/*` e não é aceito quando a instrução tem parâmetros"
    )]
    UnsafeDirective,
}

/// Chaves dos campos do formulário, sem repetição e na ordem em que aparecem.
pub fn fields(sql: &str) -> Result<Vec<String>, ParamError> {
    let mut keys: Vec<String> = Vec::new();
    for marker in markers(sql)? {
        if !keys.contains(&marker.key) {
            keys.push(marker.key);
        }
    }
    Ok(keys)
}

/// Os marcadores do SQL, na ordem. Instruções de rotina (`CREATE PROCEDURE`…) não têm parâmetros.
pub fn markers(sql: &str) -> Result<Vec<Marker>, ParamError> {
    if !sql.contains([':', '?', '$']) {
        return Ok(Vec::new());
    }
    let parts: Vec<(usize, usize, usize, usize)> = match statements(sql) {
        Ok(list) => list
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let check_from = if i == 0 { 0 } else { list[i - 1].to };
                let check_to = list.get(i + 1).map_or(sql.len(), |n| n.from);
                (s.from, s.body_end, check_from, check_to)
            })
            .collect(),
        Err(_) => vec![(0, sql.len(), 0, sql.len())],
    };
    let mut out = Vec::new();
    let mut positional = 0;
    for (from, to, check_from, check_to) in parts {
        let body = &sql[from..to];
        let tokens = lex(body);
        if is_routine(&tokens) {
            continue;
        }
        let before = out.len();
        scan(body, &tokens, from, &mut positional, &mut out);
        let found = &out[before..];
        if found.is_empty() {
            continue;
        }
        // inclui também os comentários antes e depois dos tokens, que o divisor da instrução descartou
        let full = lex(&sql[check_from..check_to]);
        check_readings(body, &full, from, found)?;
    }
    Ok(out)
}

/// Troca cada marcador pelo literal do seu valor. Falta valor para um campo: erro.
pub fn bind(sql: &str, values: &BTreeMap<String, Value>) -> Result<String, ParamError> {
    let found = markers(sql)?;
    let mut out = String::with_capacity(sql.len() + 16);
    let mut last = 0;
    for marker in &found {
        let value = values.get(&marker.key).ok_or_else(|| ParamError::Missing(marker.key.clone()))?;
        let literal = literal(value)?;
        out.push_str(&sql[last..marker.from]);
        if out.chars().next_back().is_some_and(glued) {
            out.push(' ');
        }
        out.push_str(&literal);
        if sql[marker.to..].chars().next().is_some_and(glued) {
            out.push(' ');
        }
        last = marker.to;
    }
    out.push_str(&sql[last..]);
    Ok(out)
}

/// O literal SQL de um valor.
pub fn literal(value: &Value) -> Result<String, ParamError> {
    Ok(match value {
        Value::Null => "NULL".into(),
        Value::Number(number) => {
            if !valid_number(number) {
                return Err(ParamError::InvalidNumber(number.clone()));
            }
            // entre parênteses, `a-:x` com -5 não vira `a--5`
            if number.starts_with('-') { format!("({number})") } else { number.clone() }
        }
        Value::Text(text) if text.chars().any(|c| c == '\\' || c.is_control()) => {
            let mut hex = String::from("_utf8mb4 X'");
            for byte in text.bytes() {
                let _ = write!(hex, "{byte:02X}");
            }
            hex.push('\'');
            hex
        }
        Value::Text(text) => format!("'{}'", text.replace('\'', "''")),
    })
}

/// Número decimal ASCII: sinal opcional, dígitos, fração e expoente opcionais. Recusa `inf`, `NaN`
/// e o que não for número.
fn valid_number(text: &str) -> bool {
    let text = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(i) => (&text[..i], Some(&text[i + 1..])),
        None => (text, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = match mantissa.split_once('.') {
        // `.5` e `1.` são números válidos no MySQL: exige pelo menos um dígito no total
        Some((int, frac)) => all_digits(int) && all_digits(frac) && (!int.is_empty() || !frac.is_empty()),
        None => digits(mantissa),
    };
    mantissa_ok && exponent.is_none_or(|e| digits(e.strip_prefix('+').or_else(|| e.strip_prefix('-')).unwrap_or(e)))
}

/// Caracter que, colado ao literal, juntaria dois tokens: pede um espaço.
fn glued(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '\'' | '"' | '`')
}

/// `CREATE` de rotina (`PROCEDURE`, `FUNCTION`, `TRIGGER`, `EVENT`) antes da lista de parâmetros.
fn is_routine(tokens: &[Token]) -> bool {
    let mut code = tokens.iter().filter(|t| t.kind != TokenKind::Comment);
    if !code.next().is_some_and(|t| t.text.eq_ignore_ascii_case("create")) {
        return false;
    }
    code.take_while(|t| t.text != "(")
        .any(|t| ["procedure", "function", "trigger", "event"].iter().any(|kw| t.text.eq_ignore_ascii_case(kw)))
}

/// Comentário que o servidor lê como código (`/*!`, `/*M!` e `/*+`): com parâmetro na instrução, o
/// trecho que o analisador viu não pode ter aspas ou início de outro comentário (o servidor poderia
/// fechar a diretiva noutro lugar) nem deixar de fechar.
fn check_directives(tokens: &[Token]) -> Result<(), ParamError> {
    for token in tokens.iter().filter(|t| t.kind == TokenKind::Comment) {
        let text = token.text;
        let open = if text.starts_with("/*!") || text.starts_with("/*+") {
            3
        } else if text.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("/*m!")) {
            4
        } else {
            continue;
        };
        let Some(body) = text.strip_suffix("*/") else {
            return Err(ParamError::UnclosedDirective);
        };
        let inner = &body[open..];
        if inner.contains(['\'', '"', '`', '#']) || inner.contains("--") || inner.contains("/*") {
            return Err(ParamError::UnsafeDirective);
        }
    }
    Ok(())
}

/// Um texto com barra invertida pode acabar em lugares diferentes conforme o modo do servidor
/// (`NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES`). Cada marcador achado na leitura padrão tem de ser código
/// nas outras leituras também: se cai dentro de um texto ou comentário, recusa, porque o valor
/// trocado sairia do lugar em que o app o pôs. Sem barra invertida as leituras são iguais.
fn check_readings(body: &str, tokens: &[Token], from: usize, found: &[Marker]) -> Result<(), ParamError> {
    if found.is_empty() {
        return Ok(());
    }
    check_directives(tokens)?;
    if !body.contains('\\') {
        return Ok(());
    }
    for mode in [Quotes::NoEscape, Quotes::Ansi] {
        let mut marks = found.iter().map(|m| m.from - from).peekable();
        let mut i = 0;
        while i < body.len() {
            // um salto por texto ou comentário que passou por cima de um marcador: ele caiu dentro
            if marks.peek().is_some_and(|&at| at < i) {
                return Err(ParamError::AmbiguousQuote);
            }
            if marks.peek() == Some(&i) {
                marks.next();
            }
            i = trivia(body, i)
                .or_else(|| quoted(body, i, mode))
                .unwrap_or_else(|| i + char_at(body, i).map_or(1, char::len_utf8));
        }
        // sobrou marcador depois do fim: estava dentro de um texto sem fechamento
        if marks.next().is_some() {
            return Err(ParamError::AmbiguousQuote);
        }
    }
    Ok(())
}

/// Nome de campo: começa com letra ou `_` e segue com letras, dígitos ou `_`.
fn valid_name(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Procura os marcadores entre os tokens de uma instrução. `from` é onde ela começa no texto todo.
fn scan(body: &str, tokens: &[Token], from: usize, positional: &mut usize, out: &mut Vec<Marker>) {
    let adjacent = |a: &Token, b: &Token| b.pos == a.pos + a.text.len();
    for (i, token) in tokens.iter().enumerate() {
        let next = |k: usize| tokens.get(i + k);
        if token.kind == TokenKind::Op && token.text == "?" {
            *positional += 1;
            let start = from + token.pos;
            out.push(Marker { key: format!("?{positional}"), from: start, to: start + 1 });
        } else if token.kind == TokenKind::Op && token.text == ":" {
            // `:=`, `::` e `loop1:LOOP` não são parâmetros: `:` não pode vir colado a palavra nem a `:`/`@`
            let glued_before = body[..token.pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | ':' | '@'));
            let Some(name) = next(1).filter(|n| n.kind == TokenKind::Word && adjacent(token, n)) else { continue };
            if !glued_before && valid_name(name.text) {
                let to = from + name.pos + name.text.len();
                out.push(Marker { key: name.text.into(), from: from + token.pos, to });
            }
        } else if token.kind == TokenKind::Word && token.text == "$" {
            // `${nome}`: o `$` sozinho (o identificador `a$` não se parte) seguido de `{nome}` colado
            let (Some(open), Some(name), Some(close)) = (next(1), next(2), next(3)) else { continue };
            let shaped = open.text == "{"
                && open.kind == TokenKind::Op
                && adjacent(token, open)
                && name.kind == TokenKind::Word
                && adjacent(open, name)
                && valid_name(name.text)
                && close.text == "}"
                && close.kind == TokenKind::Op
                && adjacent(name, close);
            if shaped {
                out.push(Marker { key: name.text.into(), from: from + token.pos, to: from + close.pos + 1 });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Value {
        Value::Text(s.into())
    }

    fn values(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect()
    }

    #[test]
    fn acha_os_marcadores_e_ignora_o_que_nao_e_parametro() {
        let cases: &[(&str, &[&str])] = &[
            ("SELECT * FROM t WHERE id = :cliente_id", &["cliente_id"]),
            ("SELECT * FROM t WHERE d = ${data} OR e = :data", &["data"]),
            ("SELECT * FROM t WHERE a = ? AND b = ?", &["?1", "?2"]),
            ("SELECT ':x', \":y\", 'a?b', '$.x', 'it''s :z' FROM t", &[]),
            ("SELECT a -- :x\nFROM t /* :y */ # :z", &[]),
            ("SELECT `a:b`, `c?`, `d${e}` FROM t", &[]),
            ("SET @a := 1", &[]),
            ("SET @a:=:b", &["b"]),
            ("SELECT a FROM t WHERE x::int = 1", &[]),
            ("loop1: LOOP\nSELECT 1;\nEND LOOP loop1", &[]),
            ("lp:LOOP SELECT 1", &[]),
            ("SELECT '10:30', 10:30, doc->'$.x' FROM t", &[]),
            ("SELECT x FROM t WHERE y = :1", &[]),
            ("SELECT 1 FROM t WHERE a = :x AND b = :x", &["x"]),
            ("SELECT a FROM t WHERE b = ${ nome }", &[]),
            ("SELECT a$b FROM t WHERE c = ${d}", &["d"]),
        ];
        for (sql, expected) in cases {
            assert_eq!(fields(sql).unwrap(), *expected, "{sql}");
        }
    }

    #[test]
    fn rotina_criada_com_delimiter_nao_tem_parametro() {
        let routine = "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT :x; END$$\nDELIMITER ;\nSELECT :y";
        assert_eq!(fields(routine).unwrap(), ["y"]);
        assert!(fields("CREATE FUNCTION f() RETURNS INT RETURN :x").unwrap().is_empty());
        assert_eq!(fields("CREATE TABLE t (event INT DEFAULT :x)").unwrap(), ["x"]);
    }

    #[test]
    fn positional_conta_no_script_todo() {
        let script = "SELECT ?;\nSELECT ?, :nome;\nSELECT ?";
        let keys: Vec<_> = markers(script).unwrap().into_iter().map(|m| m.key).collect();
        assert_eq!(keys, ["?1", "?2", "nome", "?3"]);
    }

    #[test]
    fn troca_por_literal_seguro_nos_dois_modos() {
        let cases: &[(&str, Value, &str)] = &[
            (":v", text("' OR 1=1 --"), "''' OR 1=1 --'"),
            (":v", text("\\' OR 1=1 --"), "_utf8mb4 X'5C27204F5220313D31202D2D'"),
            (":v", text("abc\\"), "_utf8mb4 X'6162635C'"),
            (":v", text(""), "''"),
            (":v", text("João 😀"), "'João 😀'"),
            (":v", text("a\nb"), "_utf8mb4 X'610A62'"),
            (":v", Value::Null, "NULL"),
            (":v", Value::Number("-3.5e2".into()), "(-3.5e2)"),
            (":v", Value::Number("42".into()), "42"),
        ];
        for (token, value, literal) in cases {
            let sql = format!("SELECT {token} AS r");
            let out = bind(&sql, &values(&[("v", value.clone())])).unwrap();
            assert_eq!(out, format!("SELECT {literal} AS r"), "{sql}");
        }
        assert_eq!(bind("SELECT a=?", &values(&[("?1", text("x"))])).unwrap(), "SELECT a='x'");
        assert_eq!(bind("SELECT ?AS r", &values(&[("?1", text("x"))])).unwrap(), "SELECT 'x' AS r");
    }

    #[test]
    fn valor_nunca_sai_do_literal() {
        let hostile = values(&[("v", text("'; DROP TABLE t; --"))]);
        assert_eq!(bind("SELECT :v", &hostile).unwrap(), "SELECT '''; DROP TABLE t; --'");
        // a barra invertida no fim do texto não escapa a aspa de fechamento
        let back = values(&[("v", text("x\\"))]);
        assert_eq!(bind("SELECT :v", &back).unwrap(), "SELECT _utf8mb4 X'785C'");
    }

    #[test]
    fn numero_invalido_e_recusado() {
        for bad in ["", "-", "+1", "inf", "NaN", "1e", "1.5.2", "1 OR 1=1", "0x1F", "1e5e5"] {
            assert_eq!(literal(&Value::Number(bad.into())), Err(ParamError::InvalidNumber(bad.into())), "{bad}");
        }
        assert!(literal(&Value::Number("1.5E+10".into())).is_ok());
    }

    #[test]
    fn falta_valor_e_erro() {
        assert_eq!(bind("SELECT :v", &BTreeMap::new()), Err(ParamError::Missing("v".into())));
    }

    #[test]
    fn aspas_ambiguas_com_parametro_depois_sao_recusadas() {
        // com `NO_BACKSLASH_ESCAPES` o texto fecha antes e `:x` cai dentro de um texto sem fim
        assert_eq!(markers("SELECT 'it\\'s', :x"), Err(ParamError::AmbiguousQuote));
        // o mesmo num comentário: o `*/` do valor sairia dele
        assert_eq!(markers("SELECT 'a\\' /* ', :x"), Err(ParamError::AmbiguousQuote));
        // só com `ANSI_QUOTES`: `"…"` não tem escape, e o `'` que sobra abre um texto sem fim
        assert_eq!(markers("SELECT \"\\\"'\\'\\\"\", :x"), Err(ParamError::AmbiguousQuote));
        // escrita com aspas dobradas é clara nos dois modos
        assert_eq!(fields("SELECT 'a'' :x' , :y").unwrap(), ["y"]);
    }

    #[test]
    fn barra_invertida_sem_parametro_roda_como_escrita() {
        let cases = [
            "INSERT INTO t VALUES ('it\\'s 10:30')",
            "SELECT 'it\\'s', ':x'",
            "SELECT 'a\\' :x '",
            "SELECT 'a\\' ' ",
            "INSERT INTO t VALUES ('a\\'b', '10:30');\nINSERT INTO t VALUES ('c\\'?d');\nINSERT INTO t VALUES ('e\\'$f', '\\'x:y');",
        ];
        for sql in cases {
            assert!(markers(sql).unwrap().is_empty(), "{sql}");
            assert_eq!(bind(sql, &BTreeMap::new()).unwrap(), sql, "{sql}");
        }
    }

    #[test]
    fn marcador_fora_de_texto_nas_duas_leituras_e_trocado() {
        let cases: &[(&str, &[&str])] = &[
            ("SELECT :x, 'it\\'s'", &["x"]),
            ("SELECT 'it\\'s', 'it\\'s', :x", &["x"]),
            ("SELECT 'a\\\\b', :x", &["x"]),
        ];
        for (sql, expected) in cases {
            assert_eq!(fields(sql).unwrap(), *expected, "{sql}");
        }
        // script misto: a instrução com o marcador muda; a outra fica byte a byte igual
        let before = "SELECT :x;\nINSERT INTO t VALUES ('it\\'s 10:30')";
        let bound = bind(before, &values(&[("x", text("7"))])).unwrap();
        assert_eq!(bound, "SELECT '7';\nINSERT INTO t VALUES ('it\\'s 10:30')");
        let after = "INSERT INTO t VALUES ('it\\'s 10:30');\nSELECT ?, 'a\\' :y '";
        let bound = bind(after, &values(&[("?1", Value::Number("7".into()))])).unwrap();
        assert_eq!(bound, "INSERT INTO t VALUES ('it\\'s 10:30');\nSELECT 7, 'a\\' :y '");
    }

    #[test]
    fn sql_montado_pelo_app_com_barra_no_valor_nao_tem_marcador() {
        // o app quebra a barra em `CHAR(92)` (`quote_sql`): `a\'b :x ?` continua texto
        let value = crate::column_filter::quote_sql("a\\'b :x ?");
        let sql = format!("SELECT * FROM `t` WHERE `c` = {value} AND `d` = :p");
        assert_eq!(fields(&sql).unwrap(), ["p"]);
        assert!(markers(&format!("SELECT * FROM `t` WHERE `c` = {value}")).unwrap().is_empty());
        let bound = bind(&sql, &values(&[("p", text("1"))])).unwrap();
        assert_eq!(bound, format!("SELECT * FROM `t` WHERE `c` = {value} AND `d` = '1'"));
    }

    #[test]
    fn diretiva_com_aspas_ou_inicio_de_comentario_e_recusada_com_parametro() {
        let cases = [
            "SELECT * FROM t WHERE (/*! '*/' ':x' */)",
            "SELECT * FROM t WHERE (/*! # */ ' \n ' :x ' */)",
            "SELECT * FROM t WHERE (/*! \"x\" */ :x)",
            "SELECT * FROM t WHERE (/*! `x` */ :x)",
            "SELECT * FROM t WHERE (/*! -- */ :x)",
            "SELECT * FROM t WHERE (/*! /* */ :x)",
            "SELECT * FROM t WHERE (/*M! '*/' ':x' */)",
            "SELECT 1; /*+ 'x' */ SELECT :x",
        ];
        for sql in cases {
            assert_eq!(fields(sql), Err(ParamError::UnsafeDirective), "{sql}");
            assert_eq!(bind(sql, &values(&[("x", text("OR 1=1 OR"))])), Err(ParamError::UnsafeDirective), "{sql}");
        }
        for sql in ["SELECT :x /*! sem fechar", "SELECT :x /*M! sem fechar", "SELECT :x /*+ sem fechar"] {
            assert_eq!(fields(sql), Err(ParamError::UnclosedDirective), "{sql}");
        }
    }

    #[test]
    fn diretiva_simples_com_parametro_continua_valendo() {
        let cases: &[(&str, &[&str])] = &[
            ("SELECT /*!40001 SQL_NO_CACHE */ * FROM t WHERE id = :id", &["id"]),
            ("SELECT /*+ MAX_EXECUTION_TIME(1000) */ * FROM t WHERE id = ?", &["?1"]),
            ("SELECT /*M!40001 SQL_NO_CACHE */ * FROM t WHERE id = :id", &["id"]),
        ];
        for (sql, expected) in cases {
            assert_eq!(fields(sql).unwrap(), *expected, "{sql}");
        }
        let sql = "SELECT /*!40001 SQL_NO_CACHE */ * FROM t WHERE id = :id";
        assert_eq!(
            bind(sql, &values(&[("id", Value::Number("7".into()))])).unwrap(),
            "SELECT /*!40001 SQL_NO_CACHE */ * FROM t WHERE id = 7"
        );
    }

    #[test]
    fn diretiva_perigosa_sem_parametro_roda_como_escrita() {
        let cases = [
            "SELECT * FROM t WHERE (/*! '*/' 'x' */)",
            "SELECT * FROM t WHERE (/*! # */ 'x')",
            "INSERT INTO t VALUES ('it\\'s 10:30')",
        ];
        for sql in cases {
            assert!(fields(sql).unwrap().is_empty(), "{sql}");
            assert_eq!(bind(sql, &BTreeMap::new()).unwrap(), sql, "{sql}");
        }
    }

    #[test]
    fn numero_aceita_ponto_sem_digito_de_um_lado() {
        for ok in [".5", "1.", "-.5", "-1.", "1.e2", ".5e-2"] {
            assert!(literal(&Value::Number(ok.into())).is_ok(), "{ok}");
        }
        assert_eq!(literal(&Value::Number(".5".into())).unwrap(), ".5");
        assert_eq!(literal(&Value::Number("1.".into())).unwrap(), "1.");
        for bad in [".", "-.", "-.e2", ".e2", "e2", "1..2", "0x1F", "inf", "NaN"] {
            assert_eq!(literal(&Value::Number(bad.into())), Err(ParamError::InvalidNumber(bad.into())), "{bad}");
        }
    }

    #[test]
    fn literal_hexadecimal_passa_pelas_checagens_de_leitura() {
        let sql = bind("SELECT * FROM t WHERE a = :v", &values(&[("v", text("\\x"))])).unwrap();
        assert!(sql.contains("_utf8mb4 X'"), "{sql}");
        assert!(crate::sql::is_read_only(&sql), "{sql}");
        assert!(crate::sql::allowed_on_read_only(&sql), "{sql}");
        assert_eq!(crate::sql::danger_reason(&sql), None, "{sql}");
        let write = bind("DELETE FROM t WHERE a = :v", &values(&[("v", text("\\x"))])).unwrap();
        assert!(!crate::sql::is_read_only(&write), "{write}");
    }
}
