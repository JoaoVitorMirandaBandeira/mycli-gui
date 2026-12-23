//! ALTER TABLE para gravar comentários de colunas ("Documentar com IA", #40). Pura: não lê nem
//! executa nada.
//!
//! A definição de cada coluna vem do `SHOW CREATE TABLE` do servidor. O ALTER troca só o
//! `COMMENT` e repete o resto da definição como veio, para não perder tipo, `NULL`, `DEFAULT`,
//! charset ou `AUTO_INCREMENT`. Quando não dá para garantir isso (coluna gerada, `COMMENT` que
//! não é o último atributo, texto com barra invertida ou controle, mais de 1024 caracteres), o
//! ALTER não é montado: o chamador mostra só os comentários, com "Copiar".

/// Teto de `COMMENT` de coluna no MySQL e no MariaDB.
pub const MAX_COLUMN_COMMENT: usize = 1024;

/// Uma coluna como o servidor a define, sem o `COMMENT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSpec {
    pub name: String,
    /// A definição sem o `COMMENT` (`int NOT NULL AUTO_INCREMENT`). `None`: não dá para reconstruí-la.
    pub definition: Option<String>,
}

/// As colunas do `SHOW CREATE TABLE`, na ordem do servidor. `None` se nenhuma linha de coluna foi
/// reconhecida (saída inesperada: nada é montado).
pub fn column_specs(create: &str) -> Option<Vec<ColumnSpec>> {
    let mut specs = Vec::new();
    for line in create.lines() {
        // colunas vêm como "  `nome` definição," dentro do CREATE; chaves começam por PRIMARY/KEY/CONSTRAINT
        let Some(rest) = line.strip_prefix("  `") else { continue };
        let (name, after) = read_ident(rest)?;
        let def = after.strip_prefix(' ')?.trim_end();
        let def = def.strip_suffix(',').unwrap_or(def);
        specs.push(ColumnSpec { name, definition: base_definition(def) });
    }
    (!specs.is_empty()).then_some(specs)
}

/// Lê um identificador entre crases (já sem a crase inicial). Devolve o nome e o que vem depois da
/// crase final. `` `` `` dentro do nome é uma crase só.
fn read_ident(rest: &str) -> Option<(String, &str)> {
    let mut name = String::new();
    let mut chars = rest.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '`' {
            if matches!(chars.peek(), Some((_, '`'))) {
                chars.next();
                name.push('`');
                continue;
            }
            return Some((name, &rest[i + 1..]));
        }
        name.push(c);
    }
    None
}

/// A definição sem o `COMMENT` final, ou `None` se não dá para reconstruí-la com segurança.
fn base_definition(def: &str) -> Option<String> {
    let words = top_words(def)?;
    // colunas geradas têm `AS (…)` e `GENERATED ALWAYS`: não se reescrevem
    if words.iter().any(|(_, w)| w.eq_ignore_ascii_case("AS") || w.eq_ignore_ascii_case("GENERATED")) {
        return None;
    }
    // `CHECK` de coluna (o MariaDB mostra assim o JSON, `CHECK (json_valid(…))`): não se sabe onde
    // o COMMENT cabe depois dele, então não se reescreve
    if words.iter().any(|(_, w)| w.eq_ignore_ascii_case("CHECK")) {
        return None;
    }
    let Some((at, _)) = words.iter().find(|(_, w)| w.eq_ignore_ascii_case("COMMENT")) else {
        return Some(def.to_string());
    };
    // depois do COMMENT só pode vir o próprio texto entre aspas: se vier outro atributo, não mexe
    let literal = def[at + "COMMENT".len()..].trim_start();
    let end = literal_end(literal)?;
    literal[end..].trim().is_empty().then(|| def[..*at].trim_end().to_string())
}

/// Palavras de nível superior (fora de parênteses e aspas) com a posição, ou `None` se a
/// definição não fecha as aspas ou os parênteses.
fn top_words(def: &str) -> Option<Vec<(usize, &str)>> {
    let bytes = def.as_bytes();
    let mut words = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\'' | b'"' | b'`' => i = quoted_end(bytes, i)?,
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.checked_sub(1)?;
                i += 1;
            }
            _ if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if depth == 0 {
                    words.push((start, &def[start..i]));
                }
            }
            _ => i += 1,
        }
    }
    (depth == 0).then_some(words)
}

/// Posição logo depois da aspa que fecha o literal que começa em `start`. Aceita `''` e, em
/// texto e aspas duplas, a barra invertida.
fn quoted_end(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = bytes[start];
    let mut i = start + 1;
    loop {
        let c = *bytes.get(i)?;
        if c == b'\\' && quote != b'`' {
            i += 2;
        } else if c == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
            } else {
                return Some(i + 1);
            }
        } else {
            i += 1;
        }
    }
}

/// Fim de um literal de texto que começa no primeiro caractere de `s`.
fn literal_end(s: &str) -> Option<usize> {
    s.starts_with('\'').then(|| quoted_end(s.as_bytes(), 0)).flatten()
}

/// O literal SQL do comentário. Recusa o que mudaria de sentido conforme o `sql_mode` (barra
/// invertida) ou o que quebra a linha do ALTER (controle), e o que passa do teto do servidor.
fn comment_literal(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.contains('\\') || text.chars().any(char::is_control) {
        return None;
    }
    (text.chars().count() <= MAX_COLUMN_COMMENT).then(|| format!("'{}'", text.replace('\'', "''")))
}

fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// Um ALTER TABLE que grava `comments` (coluna, texto) na tabela `db.table`. Tudo ou nada: `None`
/// se alguma coluna não tem definição reconstruível, não existe nas `specs`, ou o texto não cabe.
pub fn comment_alter(
    db: Option<&str>,
    table: &str,
    specs: &[ColumnSpec],
    comments: &[(String, String)],
) -> Option<String> {
    if comments.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(comments.len());
    for (name, text) in comments {
        let spec = specs.iter().find(|s| &s.name == name)?;
        let definition = spec.definition.as_ref()?;
        let literal = comment_literal(text)?;
        parts.push(format!("MODIFY COLUMN {} {definition} COMMENT {literal}", ident(name)));
    }
    let target = match db {
        Some(db) => format!("{}.{}", ident(db), ident(table)),
        None => ident(table),
    };
    Some(format!("ALTER TABLE {target}\n  {};", parts.join(",\n  ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREATE: &str = "CREATE TABLE `clientes` (\n\
        \x20 `id` int NOT NULL AUTO_INCREMENT,\n\
        \x20 `nome` varchar(80) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci NOT NULL DEFAULT 'x' COMMENT 'nome, completo',\n\
        \x20 `obs` text COMMENT 'it''s ok',\n\
        \x20 `criado` timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,\n\
        \x20 `tipo` enum('a','b') DEFAULT 'a' COMMENT 'DEFAULT COMMENT',\n\
        \x20 `total` decimal(10,2) GENERATED ALWAYS AS (`id` * 2) STORED,\n\
        \x20 PRIMARY KEY (`id`)\n\
        ) ENGINE=InnoDB";

    fn spec(name: &str, definition: Option<&str>) -> ColumnSpec {
        ColumnSpec { name: name.into(), definition: definition.map(str::to_string) }
    }

    #[test]
    fn le_as_colunas_e_tira_o_comment_da_definicao() {
        let specs = column_specs(CREATE).unwrap();
        let names: Vec<_> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["id", "nome", "obs", "criado", "tipo", "total"]);
        assert_eq!(specs[0].definition.as_deref(), Some("int NOT NULL AUTO_INCREMENT"));
        assert_eq!(
            specs[1].definition.as_deref(),
            Some("varchar(80) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci NOT NULL DEFAULT 'x'")
        );
        assert_eq!(specs[2].definition.as_deref(), Some("text"));
        assert_eq!(
            specs[3].definition.as_deref(),
            Some("timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP")
        );
        // a palavra COMMENT dentro de um DEFAULT entre aspas não conta
        assert_eq!(specs[4].definition.as_deref(), Some("enum('a','b') DEFAULT 'a'"));
        // coluna gerada: não se reescreve
        assert_eq!(specs[5].definition, None);
        assert!(column_specs("CREATE TABLE t (\n  PRIMARY KEY (x)\n)").is_none());
    }

    #[test]
    fn comment_que_nao_e_o_ultimo_atributo_nao_e_reescrito() {
        let create = "CREATE TABLE t (\n  `a` int COMMENT 'x' NOT NULL,\n  `b` int COMMENT 'x' CHECK (`b` > 0),\n  `c` int COMMENT 'sem fechar\n)";
        let specs = column_specs(create).unwrap();
        assert_eq!(specs[0].definition, None);
        assert_eq!(specs[1].definition, None);
        assert_eq!(specs[2].definition, None);
    }

    #[test]
    fn coluna_com_check_nao_se_reescreve() {
        // JSON no MariaDB: `longtext` com CHECK de nível de coluna; com ou sem COMMENT, não se monta
        let create = "CREATE TABLE t (\n  `doc` longtext CHECK (json_valid(`doc`)),\n  `meta` longtext CHECK (json_valid(`meta`)) COMMENT 'antigo'\n)";
        let specs = column_specs(create).unwrap();
        assert_eq!(specs[0].definition, None);
        assert_eq!(specs[1].definition, None);
        assert!(comment_alter(None, "t", &specs, &[("doc".into(), "ok".into())]).is_none());
    }

    #[test]
    fn monta_o_alter_so_com_o_comentario_trocado() {
        let specs = column_specs(CREATE).unwrap();
        let sql = comment_alter(
            Some("loja"),
            "clientes",
            &specs,
            &[("id".into(), "Identificador".into()), ("obs".into(), "Obs. do it's".into())],
        )
        .unwrap();
        assert_eq!(
            sql,
            "ALTER TABLE `loja`.`clientes`\n  MODIFY COLUMN `id` int NOT NULL AUTO_INCREMENT COMMENT 'Identificador',\n  MODIFY COLUMN `obs` text COMMENT 'Obs. do it''s';"
        );
        assert!(
            comment_alter(None, "t`x", &specs, &[("id".into(), "ok".into())])
                .unwrap()
                .starts_with("ALTER TABLE `t``x`")
        );
    }

    #[test]
    fn recusa_o_que_nao_da_para_gravar_com_seguranca() {
        let specs = column_specs(CREATE).unwrap();
        let um = |c: &str| vec![("id".to_string(), c.to_string())];
        // coluna gerada, coluna sem nome na lista, lista vazia: nada é montado
        assert!(comment_alter(None, "t", &specs, &[("total".into(), "ok".into())]).is_none());
        assert!(comment_alter(None, "t", &specs, &[("nao_existe".into(), "ok".into())]).is_none());
        assert!(comment_alter(None, "t", &specs, &[]).is_none());
        // barra invertida depende do sql_mode; controle quebra a linha do ALTER
        assert!(comment_alter(None, "t", &specs, &um(r"a\b")).is_none());
        assert!(comment_alter(None, "t", &specs, &um("linha\nnova")).is_none());
        assert!(comment_alter(None, "t", &specs, &um("   ")).is_none());
        // passa do teto de 1024 caracteres
        assert!(comment_alter(None, "t", &specs, &um(&"á".repeat(MAX_COLUMN_COMMENT))).is_some());
        assert!(comment_alter(None, "t", &specs, &um(&"á".repeat(MAX_COLUMN_COMMENT + 1))).is_none());
        // uma coluna ruim derruba o ALTER inteiro
        let misto = vec![("id".to_string(), "ok".to_string()), ("total".to_string(), "ok".to_string())];
        assert!(comment_alter(None, "t", &specs, &misto).is_none());
    }

    #[test]
    fn tokens_com_aspas_nao_escapam_do_literal() {
        // aspa dentro do texto vira `''`; um `'` solto não fecha o literal antes da hora
        let specs = vec![spec("c", Some("varchar(9)"))];
        assert_eq!(
            comment_alter(None, "t", &specs, &[("c".into(), "a'b; DROP TABLE x; --".into())]).unwrap(),
            "ALTER TABLE `t`\n  MODIFY COLUMN `c` varchar(9) COMMENT 'a''b; DROP TABLE x; --';"
        );
        assert_eq!(base_definition("int COMMENT 'a\\'b' DEFAULT 1"), None);
        assert_eq!(base_definition("int DEFAULT 'x"), None);
    }
}
