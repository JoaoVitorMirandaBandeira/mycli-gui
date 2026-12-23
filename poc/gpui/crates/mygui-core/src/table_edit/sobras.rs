//! Atributos do `SHOW CREATE TABLE` que o modelo não lê (#35): comentário de índice, `WITH PARSER`,
//! `KEY_BLOCK_SIZE`, `COLUMN_FORMAT`, `STORAGE`, `SRID`, `INVISIBLE` e o que mais vier, inclusive em
//! comentário versionado (`/*!…*/`). Quando o `ALTER` recria um item (`MODIFY COLUMN`, `DROP` + `ADD`
//! de índice ou de chave estrangeira), o servidor reescreve a definição só com o que o `ALTER` diz, e
//! esses atributos se perdem. Aqui se lê o que o modelo entende e se devolve o resto, por item.
use crate::schema_diff::chave_nome;
use crate::sql::{Token, TokenKind, lex};

/// Item do `ALTER`, pelo nome original (como está no servidor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Coluna(String),
    Indice(String),
    Chave(String),
}

impl Item {
    /// Como as mensagens chamam o item.
    pub fn rotulo(&self) -> String {
        match self {
            Item::Coluna(n) => format!("a coluna `{n}`"),
            Item::Indice(n) => format!("o índice `{n}`"),
            Item::Chave(n) => format!("a chave estrangeira `{n}`"),
        }
    }

    /// Mesmo tipo de item e mesmo nome (sem diferença de caixa).
    fn mesmo(&self, outro: &Item) -> bool {
        match (self, outro) {
            (Item::Coluna(a), Item::Coluna(b))
            | (Item::Indice(a), Item::Indice(b))
            | (Item::Chave(a), Item::Chave(b)) => chave_nome(a) == chave_nome(b),
            _ => false,
        }
    }
}

/// Atributos de um item que o modelo não lê. `texto` é o que o `SHOW CREATE` mostra, como está.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sobra {
    pub item: Item,
    pub texto: String,
}

/// Lê o `SHOW CREATE TABLE` e devolve, por item, o que sobrou sem ser entendido. `None` quando o texto
/// não tem a forma esperada: sem ele não se sabe o que se perderia, e quem chama trata como não
/// garantido. Só itens com sobra entram na lista.
pub fn sobras(create: &str) -> Option<Vec<Sobra>> {
    let t = lex(create);
    let tabela = t.iter().position(|k| palavra(k, "TABLE"))?;
    let abre = (tabela + 1..t.len()).find(|&i| op(&t[i], "("))?;
    let fecha = fecho(&t, abre, t.len())?;
    let mut out = Vec::new();
    for (ini, fim) in segmentos(&t, abre + 1, fecha) {
        if t[ini..fim].iter().all(|k| k.kind == TokenKind::Comment) || eh_check(&t, ini, fim) {
            continue;
        }
        let (item, resto) = definicao(&t, ini, fim)?;
        for texto in resto {
            out.push(Sobra { item: item.clone(), texto });
        }
    }
    Some(out)
}

/// Bloqueios das recriações do `ALTER`: cada item recriado que tem sobra, ou que não se pode ler
/// (`sobras` `None`). Item que o `ALTER` não recria não bloqueia: adicionar outra coluna segue.
pub fn perdas(recriados: &[Item], sobras: Option<&[Sobra]>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in recriados {
        let msg = match sobras {
            None => format!(
                "não foi possível ler os atributos de {} (SHOW CREATE TABLE indisponível): o editor não garante preservá-los",
                item.rotulo()
            ),
            Some(s) => match s.iter().find(|x| x.item.mesmo(item)) {
                Some(x) => {
                    format!("{} tem atributos que o editor não lê ({}): recriá-lo os apagaria", item.rotulo(), x.texto)
                }
                None => continue,
            },
        };
        if !out.contains(&msg) {
            out.push(msg);
        }
    }
    out
}

fn op(t: &Token, s: &str) -> bool {
    t.kind == TokenKind::Op && t.text == s
}

fn palavra(t: &Token, s: &str) -> bool {
    t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case(s)
}

/// Token `k` antes de `fim`, sem comentário.
fn sig<'a, 'b>(t: &'b [Token<'a>], k: usize, fim: usize) -> Option<&'b Token<'a>> {
    (k..fim.min(t.len())).map(|i| &t[i]).find(|x| x.kind != TokenKind::Comment)
}

/// Índice do token sem comentário que vem a partir de `k`.
fn prox(t: &[Token], k: usize, fim: usize) -> Option<usize> {
    (k..fim.min(t.len())).find(|&i| t[i].kind != TokenKind::Comment)
}

/// Índice do `)` que fecha o `(` em `abre`.
fn fecho(t: &[Token], abre: usize, fim: usize) -> Option<usize> {
    let mut nivel = 0usize;
    for (i, tok) in t.iter().enumerate().take(fim).skip(abre) {
        if op(tok, "(") {
            nivel += 1;
        } else if op(tok, ")") {
            nivel = nivel.checked_sub(1)?;
            if nivel == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// Segmentos `[início, fim)` separados por vírgula fora de parênteses, em `[ini, fim)`.
fn segmentos(t: &[Token], ini: usize, fim: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let (mut inicio, mut nivel) = (ini, 0usize);
    for (i, tok) in t.iter().enumerate().take(fim).skip(ini) {
        if op(tok, "(") {
            nivel += 1;
        } else if op(tok, ")") {
            nivel = nivel.saturating_sub(1);
        } else if nivel == 0 && op(tok, ",") {
            out.push((inicio, i));
            inicio = i + 1;
        }
    }
    if inicio < fim {
        out.push((inicio, fim));
    }
    out
}

/// Item de uma definição (coluna, índice ou chave) e as sobras dela. `None` quando não é uma
/// definição que se reconhece.
fn definicao(t: &[Token], ini: usize, fim: usize) -> Option<(Item, Vec<String>)> {
    let primeiro = prox(t, ini, fim)?;
    let p = &t[primeiro];
    if p.kind == TokenKind::Id {
        let nome = nome_id(p)?;
        let tipo = prox(t, primeiro + 1, fim)?;
        if t[tipo].kind != TokenKind::Word {
            return None;
        }
        // tipo, com o tamanho opcional: `varchar(80)`, `enum('a','b')`
        let mut i = tipo + 1;
        if i < fim && op(&t[i], "(") {
            i = fecho(t, i, fim)? + 1;
        }
        let resto = resto(t, i, fim, conhecido_coluna);
        return Some((Item::Coluna(nome), resto));
    }
    if palavra(p, "CONSTRAINT") {
        let nome_i = prox(t, primeiro + 1, fim)?;
        let nome = nome_id(&t[nome_i])?;
        let kw = prox(t, nome_i + 1, fim)?;
        if !palavra(&t[kw], "FOREIGN") {
            return None;
        }
        let abre = (kw..fim).find(|&i| op(&t[i], "("))?;
        let fecha = fecho(t, abre, fim)?;
        let ref_i = prox(t, fecha + 1, fim)?;
        if !palavra(&t[ref_i], "REFERENCES") {
            return None;
        }
        let abre_ref = (ref_i..fim).find(|&i| op(&t[i], "("))?;
        let fecha_ref = fecho(t, abre_ref, fim)?;
        let resto = resto(t, fecha_ref + 1, fim, conhecido_fk);
        return Some((Item::Chave(nome), resto));
    }
    let mut k = primeiro;
    let mut primaria = false;
    let mut nome: Option<String> = None;
    while k < fim {
        let x = &t[k];
        if x.kind == TokenKind::Comment {
            k += 1;
            continue;
        }
        if palavra(x, "PRIMARY") {
            primaria = true;
        } else if palavra(x, "KEY") || palavra(x, "INDEX") {
            // o nome, se houver, vem antes do `(`
        } else if x.kind == TokenKind::Id && nome.is_none() {
            nome = Some(nome_id(x)?);
        } else if op(x, "(") {
            break;
        } else if !(palavra(x, "UNIQUE") || palavra(x, "FULLTEXT") || palavra(x, "SPATIAL")) {
            return None;
        }
        k += 1;
    }
    if k >= fim {
        return None;
    }
    let nome = if primaria { "PRIMARY".to_string() } else { nome? };
    let fecha = fecho(t, k, fim)?;
    let resto = resto(t, fecha + 1, fim, conhecido_indice);
    Some((Item::Indice(nome), resto))
}

/// Restrição CHECK (`CONSTRAINT nome CHECK (…)`). Não é item de `ALTER`: o aviso de restrição que o
/// modelo não representa é que a cobre.
fn eh_check(t: &[Token], ini: usize, fim: usize) -> bool {
    let Some(p) = prox(t, ini, fim) else { return false };
    if !palavra(&t[p], "CONSTRAINT") {
        return false;
    }
    prox(t, p + 2, fim).is_some_and(|k| palavra(&t[k], "CHECK"))
}

/// Nome de um identificador entre crases (`` `nome` ``), com `` `` `` desfeito.
fn nome_id(t: &Token) -> Option<String> {
    if t.kind != TokenKind::Id {
        return None;
    }
    let dentro = t.text.strip_prefix('`')?.strip_suffix('`')?;
    Some(dentro.replace("``", "`"))
}

/// Percorre os atributos de `i` até `fim`. Os que `conhecido` reconhece são consumidos; o resto vira
/// texto, em trechos contínuos. Comentário comum (`/* */`, `--`) não conta. Comentário versionado
/// (`/*!…*/`) não é entendido, então vira sobra.
fn resto(
    t: &[Token],
    mut i: usize,
    fim: usize,
    conhecido: impl Fn(&[Token], usize, usize) -> Option<usize>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut trecho: Vec<&str> = Vec::new();
    while i < fim {
        let k = &t[i];
        // `/*!` (MySQL) e `/*M!` (MariaDB) são comentários versionados: têm atributo de verdade
        let versionado = k.text.starts_with("/*!") || k.text.starts_with("/*M!");
        if k.kind == TokenKind::Comment && !versionado {
            i += 1;
            continue;
        }
        if k.kind != TokenKind::Comment
            && let Some(prox) = conhecido(t, i, fim)
        {
            if !trecho.is_empty() {
                out.push(trecho.join(" "));
                trecho.clear();
            }
            i = prox;
            continue;
        }
        trecho.push(k.text);
        i += 1;
    }
    if !trecho.is_empty() {
        out.push(trecho.join(" "));
    }
    out
}

/// Atributo de coluna que o modelo lê: nulidade, padrão, AUTO_INCREMENT, ON UPDATE, COMMENT, COLLATE,
/// conjunto, sinais de tipo e coluna gerada. Devolve o índice logo depois dele.
fn conhecido_coluna(t: &[Token], i: usize, fim: usize) -> Option<usize> {
    let k = &t[i];
    if k.kind != TokenKind::Word {
        return None;
    }
    let up = k.text.to_ascii_uppercase();
    match up.as_str() {
        "NOT" if sig_palavra(t, i + 1, fim, "NULL") => Some(prox(t, i + 1, fim)? + 1),
        "NULL" | "AUTO_INCREMENT" | "UNSIGNED" | "SIGNED" | "ZEROFILL" | "BINARY" | "ASCII" | "UNICODE" | "VIRTUAL"
        | "STORED" => Some(i + 1),
        "DEFAULT" => valor(t, prox(t, i + 1, fim)?, fim),
        "ON" if sig_palavra(t, i + 1, fim, "UPDATE") => {
            let v = prox(t, prox(t, i + 1, fim)? + 1, fim)?;
            valor(t, v, fim)
        }
        "COMMENT" => {
            let s = prox(t, i + 1, fim)?;
            (t[s].kind == TokenKind::Str).then_some(s + 1)
        }
        "COLLATE" => {
            let c = prox(t, i + 1, fim)?;
            (t[c].kind == TokenKind::Word).then_some(c + 1)
        }
        "CHARACTER" if sig_palavra(t, i + 1, fim, "SET") => {
            let c = prox(t, prox(t, i + 1, fim)? + 1, fim)?;
            (t[c].kind == TokenKind::Word).then_some(c + 1)
        }
        "CHARSET" => {
            let c = prox(t, i + 1, fim)?;
            (t[c].kind == TokenKind::Word).then_some(c + 1)
        }
        "GENERATED" if sig_palavra(t, i + 1, fim, "ALWAYS") => {
            let a = prox(t, i + 1, fim)?;
            let as_ = prox(t, a + 1, fim)?;
            if !palavra(&t[as_], "AS") {
                return None;
            }
            expressao_gerada(t, as_, fim)
        }
        "AS" => expressao_gerada(t, i, fim),
        _ => None,
    }
}

/// `AS (expr)` seguido de `VIRTUAL`/`STORED` opcional.
fn expressao_gerada(t: &[Token], as_: usize, fim: usize) -> Option<usize> {
    let abre = prox(t, as_ + 1, fim)?;
    if !op(&t[abre], "(") {
        return None;
    }
    let fecha = fecho(t, abre, fim)?;
    let depois = match prox(t, fecha + 1, fim) {
        Some(x) if palavra(&t[x], "VIRTUAL") || palavra(&t[x], "STORED") => x + 1,
        _ => fecha + 1,
    };
    Some(depois)
}

/// Valor de `DEFAULT` ou de `ON UPDATE` que começa em `v`: texto, número, `NULL`, `-n`, função com
/// parênteses, `_charset'texto'`, `b'0'`, `X'0A'` ou `0x0A`. Devolve o índice logo depois dele.
fn valor(t: &[Token], v: usize, fim: usize) -> Option<usize> {
    let k = &t[v];
    match k.kind {
        TokenKind::Str | TokenKind::Num => Some(v + 1),
        TokenKind::Op if op(k, "(") => Some(fecho(t, v, fim)? + 1),
        TokenKind::Op if op(k, "-") => {
            let n = prox(t, v + 1, fim)?;
            (t[n].kind == TokenKind::Num).then_some(n + 1)
        }
        // introdutor de literal: `_utf8mb4'x'`, `b'0'` (bit) e `X'0A'` (binário em hexadecimal)
        TokenKind::Word if k.text.starts_with('_') || matches!(k.text, "b" | "B" | "x" | "X") => {
            let s = prox(t, v + 1, fim)?;
            (t[s].kind == TokenKind::Str).then_some(s + 1)
        }
        TokenKind::Word => {
            if let Some(abre) = prox(t, v + 1, fim).filter(|&a| op(&t[a], "(")) {
                Some(fecho(t, abre, fim)? + 1)
            } else {
                Some(v + 1)
            }
        }
        _ => None,
    }
}

/// Atributo de índice que o modelo lê: só `USING` (o tipo) e `VISIBLE` (o padrão).
fn conhecido_indice(t: &[Token], i: usize, fim: usize) -> Option<usize> {
    let k = &t[i];
    if k.kind != TokenKind::Word {
        return None;
    }
    if palavra(k, "USING") {
        let tipo = prox(t, i + 1, fim)?;
        return (t[tipo].kind == TokenKind::Word).then_some(tipo + 1);
    }
    palavra(k, "VISIBLE").then_some(i + 1)
}

/// Ação de `ON DELETE`/`ON UPDATE` da chave estrangeira (`CASCADE`, `SET NULL`, `NO ACTION`…).
fn conhecido_fk(t: &[Token], i: usize, fim: usize) -> Option<usize> {
    if !palavra(&t[i], "ON") {
        return None;
    }
    let quando = prox(t, i + 1, fim)?;
    if !(palavra(&t[quando], "DELETE") || palavra(&t[quando], "UPDATE")) {
        return None;
    }
    let acao = prox(t, quando + 1, fim)?;
    match t[acao].text.to_ascii_uppercase().as_str() {
        "CASCADE" | "RESTRICT" => Some(acao + 1),
        "SET" | "NO" => {
            let segundo = prox(t, acao + 1, fim)?;
            (t[segundo].kind == TokenKind::Word).then_some(segundo + 1)
        }
        _ => None,
    }
}

fn sig_palavra(t: &[Token], i: usize, fim: usize, s: &str) -> bool {
    sig(t, i, fim).is_some_and(|k| palavra(k, s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(corpo: &str) -> String {
        format!("CREATE TABLE `t` (\n{corpo}\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci")
    }

    fn texto_de(s: &[Sobra], item: Item) -> Vec<String> {
        s.iter().filter(|x| x.item == item).map(|x| x.texto.clone()).collect()
    }

    #[test]
    fn indice_com_comentario_e_sobra_e_uso_do_tipo_nao_e() {
        let c = create(
            "  `id` int NOT NULL AUTO_INCREMENT,\n  `nome` varchar(80) COLLATE utf8mb4_bin NULL,\n  PRIMARY KEY (`id`),\n  KEY `ix_nome` (`nome`) COMMENT 'x',\n  KEY `ix_h` (`nome`) USING HASH",
        );
        let s = sobras(&c).expect("legível");
        assert_eq!(texto_de(&s, Item::Indice("ix_nome".into())), vec!["COMMENT 'x'".to_string()]);
        assert!(texto_de(&s, Item::Indice("ix_h".into())).is_empty());
        assert!(texto_de(&s, Item::Indice("PRIMARY".into())).is_empty());
        assert!(texto_de(&s, Item::Coluna("nome".into())).is_empty());
    }

    #[test]
    fn comentario_versionado_de_indice_e_de_coluna_vira_sobra() {
        let c = create(
            "  `nome` varchar(80) /*!50606 COLUMN_FORMAT DYNAMIC */ /*!80023 INVISIBLE */ COLLATE utf8mb4_bin NULL,\n  `g` geometry /*!80003 SRID 4326 */ NOT NULL,\n  FULLTEXT KEY `ft` (`nome`) /*!50100 WITH PARSER `ngram` */",
        );
        let s = sobras(&c).expect("legível");
        let col = texto_de(&s, Item::Coluna("nome".into()));
        assert_eq!(col.len(), 1, "{col:?}");
        assert!(col[0].contains("COLUMN_FORMAT") && col[0].contains("INVISIBLE"), "{col:?}");
        assert_eq!(texto_de(&s, Item::Coluna("g".into())), vec!["/*!80003 SRID 4326 */".to_string()]);
        assert_eq!(texto_de(&s, Item::Indice("ft".into())), vec!["/*!50100 WITH PARSER `ngram` */".to_string()]);
    }

    #[test]
    fn atributos_de_coluna_que_o_modelo_le_nao_viram_sobra() {
        let c = create(
            "  `a` int(11) unsigned NOT NULL DEFAULT '0' COMMENT 'c',\n  `b` varchar(10) CHARACTER SET latin1 COLLATE latin1_bin DEFAULT NULL,\n  `d` datetime DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,\n  `e` int DEFAULT (-1),\n  `f` int GENERATED ALWAYS AS (`a` + 1) VIRTUAL,\n  `g` int AS (`a` * 2) STORED,\n  `h` int NOT NULL AUTO_INCREMENT,\n  `k` varchar(5) DEFAULT _utf8mb4'x'",
        );
        let s = sobras(&c).expect("legível");
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn literais_de_bit_binario_e_hex_como_padrao_nao_sao_sobra() {
        let c = create(
            "  `bit` bit(1) NOT NULL DEFAULT b'0',\n  `bin` varbinary(4) NULL DEFAULT X'0A',\n  `hex` varbinary(4) NULL DEFAULT 0x0A,\n  `bin2` binary(2) NOT NULL DEFAULT x'0a0b'",
        );
        let s = sobras(&c).expect("legível");
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn padrao_binario_do_show_create_nao_e_sobra() {
        // formas que o MySQL mostra para `DEFAULT` de coluna binária, inclusive `_binary` e coluna `default`
        let c = create(
            "  `a` varbinary(4) DEFAULT 0xFF00FE,\n  `b` varbinary(8) NOT NULL DEFAULT 0xFF00FE,\n  `c` binary(2) NOT NULL DEFAULT 'ab',\n  `d` varbinary(20) NOT NULL DEFAULT 'a\\\\''\\r\\n\\0\u{1A}\t\"z',\n  `e` binary(2) NOT NULL DEFAULT '\\0\\0',\n  `f` varbinary(4) NOT NULL DEFAULT '',\n  `g` varbinary(4) DEFAULT '\\n\\0',\n  `default` binary(2) NOT NULL DEFAULT _binary'ab',\n  `h` binary(2) NOT NULL COMMENT 'DEFAULT ''x''',\n  `i` varbinary(4) NULL",
        );
        let s = sobras(&c).expect("legível");
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn fk_com_acoes_e_sem_sobra() {
        let c = create(
            "  `cli` int NULL,\n  CONSTRAINT `fk_cli` FOREIGN KEY (`cli`) REFERENCES `clientes` (`id`) ON DELETE SET NULL ON UPDATE CASCADE",
        );
        let s = sobras(&c).expect("legível");
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn check_nao_e_item_e_nao_torna_o_show_create_ilegivel() {
        let c = create("  `a` int NULL,\n  CONSTRAINT `chk` CHECK ((`a` > 0))");
        assert_eq!(sobras(&c), Some(Vec::new()), "CHECK tem aviso próprio do banco");
    }

    #[test]
    fn texto_que_nao_tem_forma_conhecida_nao_se_le() {
        assert_eq!(sobras("CREATE TABLE sem parenteses"), None);
        assert_eq!(sobras("CREATE TABLE `t` (`a` int NOT NULL DEFAULT (1"), None);
    }

    #[test]
    fn perdas_so_pelos_itens_recriados_e_pelo_que_sobrou() {
        let c = create(
            "  `nome` varchar(80) /*!50606 COLUMN_FORMAT DYNAMIC */ NULL,\n  `cli` int NULL,\n  KEY `ix_nome` (`nome`) COMMENT 'x'",
        );
        let s = sobras(&c).expect("legível");
        // adicionar outra coluna não recria nenhum item: sem bloqueio
        assert!(perdas(&[], Some(&s)).is_empty());
        // recriar `cli` (sem sobra) passa
        assert!(perdas(&[Item::Coluna("cli".into())], Some(&s)).is_empty());
        // recriar o índice com comentário bloqueia, nomeando o que se perde
        let p = perdas(&[Item::Indice("IX_NOME".into())], Some(&s));
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("COMMENT 'x'") && p[0].contains("índice `IX_NOME`"), "{p:?}");
        // recriar a coluna com COLUMN_FORMAT bloqueia
        assert!(perdas(&[Item::Coluna("nome".into())], Some(&s))[0].contains("COLUMN_FORMAT"));
        // sem como ler o SHOW CREATE, qualquer recriação é não garantida
        let sem = perdas(&[Item::Chave("fk".into())], None);
        assert!(sem[0].contains("não garante"), "{sem:?}");
    }
}
