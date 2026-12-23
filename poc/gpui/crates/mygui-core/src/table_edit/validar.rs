//! Validação do rascunho antes de gerar SQL. Cada problema diz onde está (`Onde`, para a interface
//! pôr a mensagem ao lado do campo), o campo e a mensagem em português. `alterar` e `criar` recusam
//! rascunho com problema.
use super::padrao::EscolhaError;
use super::rascunho::{Alvo, Rascunho, tem_auto_increment};
use crate::schema_diff::{Padrao, chave_nome};
use crate::sql::{TokenKind, lex};

/// Campo do padrão de uma coluna: os problemas dele aparecem ao lado do campo do valor, na tela.
pub const CAMPO_PADRAO: &str = "padrão";

/// Onde o problema está. Coluna pelo `id`; índice e FK pela posição no rascunho (a validação roda
/// de novo a cada mudança, então a posição vale para a lista mostrada).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Onde {
    Tabela,
    Coluna(usize),
    Indice(usize),
    Chave(usize),
    /// Regra do conjunto de colunas como um todo (a tabela precisa de pelo menos uma).
    Colunas,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problema {
    pub onde: Onde,
    pub campo: String,
    pub mensagem: String,
}

/// Limite do MySQL e do MariaDB para nomes de tabela, coluna, índice e FK.
const LIMITE_NOME: usize = 64;

/// Problemas do rascunho. Vazio quando ele pode virar SQL.
pub fn validar(r: &Rascunho) -> Vec<Problema> {
    let mut out = Vec::new();
    validar_tabela(r, &mut out);
    validar_colunas(r, &mut out);
    validar_indices(r, &mut out);
    validar_chaves(r, &mut out);
    out
}

fn problema(out: &mut Vec<Problema>, onde: Onde, campo: impl Into<String>, mensagem: impl Into<String>) {
    out.push(Problema { onde, campo: campo.into(), mensagem: mensagem.into() });
}

/// Nome vazio, com espaço nas pontas ou acima do limite. `true` quando o nome serve.
fn nome_ok(nome: &str, onde: Onde, campo: &str, out: &mut Vec<Problema>) -> bool {
    if nome.trim().is_empty() {
        problema(out, onde, campo, "o nome está vazio");
        return false;
    }
    if nome.trim() != nome {
        problema(out, onde, campo, "o nome não pode começar nem terminar com espaço");
        return false;
    }
    let tamanho = nome.chars().count();
    if tamanho > LIMITE_NOME {
        problema(out, onde, campo, format!("o nome tem {tamanho} caracteres; o limite é {LIMITE_NOME}"));
        return false;
    }
    true
}

/// Letras, números e `_`: o que o servidor aceita em nomes de motor, conjunto e collation.
fn palavra_simples(texto: &str) -> bool {
    texto.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Motivo pelo qual `texto` não pode entrar cru numa definição de SQL, ou `None` se pode. Texto
/// cru é tipo, padrão como expressão, expressão gerada e atributos extras: o que o usuário digita
/// vai direto para o SQL, então não pode fechar a instrução, comentar o resto nem desbalancear.
pub(super) fn texto_cru(texto: &str) -> Option<&'static str> {
    let mut profundidade: i32 = 0;
    for token in lex(texto) {
        match token.kind {
            TokenKind::Comment => return Some("tem comentário"),
            TokenKind::Str | TokenKind::Id => {
                // O corpo termina numa aspa de fechamento quando o número de aspas no fim é ímpar
                // (`''` dentro do texto é escape, e a última aspa fecha).
                let t = token.text;
                let q = t.chars().next().unwrap_or('\'');
                let corpo = &t[q.len_utf8()..];
                let sem_fecho = corpo.trim_end_matches(q);
                if (corpo.len() - sem_fecho.len()) % 2 == 0 {
                    return Some("tem aspas sem fechar");
                }
                // Barra invertida logo antes da aspa de fechamento: com número ímpar de barras, a
                // aspa foi escapada e o texto não fecha de verdade.
                let barras = sem_fecho.len() - sem_fecho.trim_end_matches('\\').len();
                if barras % 2 == 1 {
                    return Some("tem barra invertida logo antes da aspa de fechamento");
                }
            }
            TokenKind::Op => match token.text {
                ";" => return Some("tem ponto e vírgula"),
                "(" => profundidade += 1,
                ")" => {
                    profundidade -= 1;
                    if profundidade < 0 {
                        return Some("tem parêntese fechado sem abrir");
                    }
                }
                "," if profundidade == 0 => return Some("tem vírgula fora de parênteses"),
                _ => {}
            },
            TokenKind::Num | TokenKind::Word => {}
        }
    }
    (profundidade != 0).then_some("tem parênteses desbalanceados")
}

fn validar_tabela(r: &Rascunho, out: &mut Vec<Problema>) {
    nome_ok(&r.nome, Onde::Tabela, "tabela", out);
    if r.colunas.is_empty() {
        problema(out, Onde::Colunas, "colunas", "a tabela precisa de pelo menos uma coluna");
    }
    for (campo, valor) in [("motor", &r.engine), ("conjunto de caracteres", &r.charset), ("collation", &r.collation)] {
        if !valor.is_empty() && !palavra_simples(valor) {
            problema(out, Onde::Tabela, campo, format!("`{valor}` só pode ter letras, números e `_`"));
        }
    }
}

/// Tipos numéricos que aceitam AUTO_INCREMENT: inteiros e de ponto flutuante.
fn tipo_aceita_auto_increment(tipo: &str) -> bool {
    let base = tipo.trim().to_ascii_lowercase();
    let base = base.split(|c: char| c == '(' || c.is_whitespace()).next().unwrap_or_default();
    matches!(base, "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "float" | "double" | "real")
}

fn validar_colunas(r: &Rascunho, out: &mut Vec<Problema>) {
    let mut nomes: Vec<String> = Vec::new();
    let mut origens: Vec<String> = Vec::new();
    let mut ids: Vec<usize> = Vec::new();
    let mut com_auto_increment = Vec::new();
    for c in &r.colunas {
        let onde = Onde::Coluna(c.id);
        let campo = if c.coluna.nome.trim().is_empty() {
            "coluna sem nome".to_string()
        } else {
            format!("coluna `{}`", c.coluna.nome)
        };
        if ids.contains(&c.id) {
            problema(out, onde, &campo, format!("o id {} se repete em outra coluna", c.id));
        }
        ids.push(c.id);
        if let Some(origem) = &c.origem {
            let chave = chave_nome(origem);
            if origens.contains(&chave) {
                problema(
                    out,
                    onde,
                    &campo,
                    format!("outra coluna já foi editada a partir da coluna original `{origem}`"),
                );
            }
            origens.push(chave);
        }
        if nome_ok(&c.coluna.nome, onde, &campo, out) {
            let chave = chave_nome(&c.coluna.nome);
            if nomes.contains(&chave) {
                problema(out, onde, &campo, "outra coluna já tem este nome (sem diferença de maiúsculas)");
            }
            nomes.push(chave);
        }
        if c.coluna.tipo.trim().is_empty() {
            problema(out, onde, &campo, "o tipo está vazio");
        } else if let Some(motivo) = texto_cru(&c.coluna.tipo) {
            problema(out, onde, &campo, format!("o tipo {motivo}"));
        }
        match &c.coluna.padrao {
            Some(Padrao::Expressao(expressao)) if expressao.trim().is_empty() => {
                problema(out, onde, CAMPO_PADRAO, EscolhaError::ExpressaoVazia.to_string());
            }
            Some(Padrao::Expressao(expressao)) => {
                if let Some(motivo) = texto_cru(expressao) {
                    problema(out, onde, CAMPO_PADRAO, format!("o padrão como expressão {motivo}"));
                }
            }
            _ => {}
        }
        if let Some(g) = &c.coluna.gerada {
            if g.expressao.trim().is_empty() {
                problema(out, onde, &campo, "a expressão da coluna gerada está vazia");
            } else if let Some(motivo) = texto_cru(&g.expressao) {
                problema(out, onde, &campo, format!("a expressão gerada {motivo}"));
            }
            if c.coluna.padrao.is_some() {
                problema(out, onde, &campo, "coluna gerada não pode ter padrão");
            }
        }
        if let Some(motivo) = texto_cru(&c.coluna.extra) {
            problema(out, onde, &campo, format!("os atributos extras {motivo}"));
        }
        if let Some(collation) = &c.coluna.collation
            && !palavra_simples(collation)
        {
            problema(out, onde, &campo, format!("a collation `{collation}` só pode ter letras, números e `_`"));
        }
        if tem_auto_increment(&c.coluna.extra) {
            com_auto_increment.push((c.id, campo));
        }
    }
    let total = com_auto_increment.len();
    for (id, campo) in com_auto_increment {
        let onde = Onde::Coluna(id);
        let Some(c) = r.coluna(id) else { continue };
        // a regra vale para a tabela, mas o aviso vai em cada coluna que tem AUTO_INCREMENT: é ali que a pessoa olha
        if total > 1 {
            problema(out, onde, &campo, format!("só uma coluna pode ter AUTO_INCREMENT (há {total})"));
        }
        if !tipo_aceita_auto_increment(&c.coluna.tipo) {
            problema(out, onde, &campo, "AUTO_INCREMENT só vale para coluna inteira ou de ponto flutuante");
        }
        // InnoDB: a coluna AUTO_INCREMENT precisa começar alguma chave (índice ou PRIMARY).
        if !r.indices.iter().any(|ix| ix.colunas.first().is_some_and(|f| f.coluna == id)) {
            problema(
                out,
                onde,
                &campo,
                "AUTO_INCREMENT precisa ser a primeira coluna de uma chave (índice ou PRIMARY)",
            );
        }
    }
}

const TIPOS_DE_INDICE: [&str; 4] = ["BTREE", "HASH", "FULLTEXT", "SPATIAL"];
const ACOES_DE_CHAVE: [&str; 5] = ["CASCADE", "SET NULL", "RESTRICT", "NO ACTION", "SET DEFAULT"];

fn validar_indices(r: &Rascunho, out: &mut Vec<Problema>) {
    let mut nomes: Vec<String> = Vec::new();
    let mut origens: Vec<String> = Vec::new();
    for (i, ix) in r.indices.iter().enumerate() {
        let onde = Onde::Indice(i);
        let campo =
            if ix.nome.trim().is_empty() { "índice sem nome".to_string() } else { format!("índice `{}`", ix.nome) };
        if let Some(origem) = &ix.origem {
            let chave = chave_nome(origem);
            if origens.contains(&chave) {
                problema(
                    out,
                    onde,
                    &campo,
                    format!("outro índice já foi editado a partir do índice original `{origem}`"),
                );
            }
            origens.push(chave);
        }
        // PRIMARY é o nome reservado da chave primária: só a grafia exata vale.
        if chave_nome(&ix.nome) == "primary" && ix.nome != "PRIMARY" {
            problema(out, onde, &campo, "o nome PRIMARY é reservado à chave primária, com esta grafia");
        } else if nome_ok(&ix.nome, onde, &campo, out) {
            let chave = chave_nome(&ix.nome);
            if nomes.contains(&chave) {
                problema(out, onde, &campo, "outro índice já tem este nome (sem diferença de maiúsculas)");
            }
            nomes.push(chave);
        }
        if ix.colunas.is_empty() {
            problema(out, onde, &campo, "o índice não tem coluna");
        }
        let mut vistas: Vec<usize> = Vec::new();
        for c in &ix.colunas {
            match r.coluna(c.coluna) {
                None => problema(out, onde, &campo, "aponta para uma coluna que não existe mais no rascunho"),
                Some(_) if vistas.contains(&c.coluna) => problema(
                    out,
                    onde,
                    &campo,
                    format!("a coluna `{}` aparece mais de uma vez", r.nome_coluna(c.coluna)),
                ),
                Some(_) => vistas.push(c.coluna),
            }
        }
        if !ix.tipo.is_empty() && !TIPOS_DE_INDICE.contains(&ix.tipo.to_ascii_uppercase().as_str()) {
            problema(out, onde, &campo, format!("tipo de índice desconhecido: `{}`", ix.tipo));
        }
    }
}

fn validar_chaves(r: &Rascunho, out: &mut Vec<Problema>) {
    let mut nomes: Vec<String> = Vec::new();
    let mut origens: Vec<String> = Vec::new();
    for (i, f) in r.chaves.iter().enumerate() {
        let onde = Onde::Chave(i);
        let campo = if f.nome.trim().is_empty() {
            "chave estrangeira sem nome".to_string()
        } else {
            format!("chave estrangeira `{}`", f.nome)
        };
        if let Some(origem) = &f.origem {
            let chave = chave_nome(origem);
            if origens.contains(&chave) {
                problema(
                    out,
                    onde,
                    &campo,
                    format!("outra chave estrangeira já foi editada a partir da chave original `{origem}`"),
                );
            }
            origens.push(chave);
        }
        // texto digitado que não resolve: o motivo é o que a pessoa precisa ver, e os valores antigos não valem
        if let Some((_, texto)) = r.chaves_digitadas.iter().find(|(k, _)| *k == i)
            && let Err(motivo) = r.resolver_chave(texto)
        {
            problema(out, onde, &campo, motivo);
            continue;
        }
        if nome_ok(&f.nome, onde, &campo, out) {
            let chave = chave_nome(&f.nome);
            if nomes.contains(&chave) {
                problema(out, onde, &campo, "outra chave já tem este nome (sem diferença de maiúsculas)");
            }
            nomes.push(chave);
        }
        if f.colunas.is_empty() {
            problema(out, onde, &campo, "a chave não tem coluna local");
        }
        for &id in &f.colunas {
            if r.coluna(id).is_none() {
                problema(out, onde, &campo, "aponta para uma coluna local que não existe mais no rascunho");
            }
        }
        nome_ok(&f.tabela_ref, onde, &campo, out);
        if f.colunas_ref.is_empty() {
            problema(out, onde, &campo, "a chave não diz as colunas referenciadas");
        }
        if f.colunas.len() != f.colunas_ref.len() {
            problema(
                out,
                onde,
                &campo,
                format!(
                    "tem {} coluna(s) local(is) e {} referenciada(s); precisam ser iguais",
                    f.colunas.len(),
                    f.colunas_ref.len()
                ),
            );
        }
        for alvo in &f.colunas_ref {
            match alvo {
                Alvo::Propria(id) if r.coluna(*id).is_none() => {
                    problema(out, onde, &campo, "aponta para uma coluna da própria tabela que não existe mais")
                }
                Alvo::Propria(_) => {}
                Alvo::Externa(nome) => {
                    nome_ok(nome, onde, &campo, out);
                }
            }
        }
        for (acao, valor) in [("ON DELETE", &f.on_delete), ("ON UPDATE", &f.on_update)] {
            let normalizada = valor.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
            if !normalizada.is_empty() && !ACOES_DE_CHAVE.contains(&normalizada.as_str()) {
                problema(out, onde, &campo, format!("{acao} `{valor}` não é uma ação conhecida"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::rascunho::{Alvo, ChaveRascunho, ColunaIndiceRascunho, IndiceRascunho};
    use super::*;
    use crate::schema_diff::testes::coluna;

    /// Rascunho com `colunas` e nada mais, nome `t`.
    fn com_colunas(colunas: &[(&str, &str)]) -> Rascunho {
        let mut r = Rascunho::nova("t");
        for (nome, tipo) in colunas {
            r.adicionar_coluna(coluna(nome, tipo));
        }
        r
    }

    fn mensagens(r: &Rascunho) -> Vec<String> {
        validar(r).into_iter().map(|p| format!("{}: {}", p.campo, p.mensagem)).collect()
    }

    fn tem(r: &Rascunho, trecho: &str) -> bool {
        mensagens(r).iter().any(|m| m.contains(trecho))
    }

    #[test]
    fn rascunho_correto_nao_tem_problema() {
        let mut r = com_colunas(&[("id", "int"), ("nome", "varchar(80)")]);
        let id = r.colunas[0].id;
        r.colunas[0].coluna.extra = "auto_increment".into();
        r.indices.push(IndiceRascunho {
            origem: None,
            nome: "PRIMARY".into(),
            unico: true,
            tipo: String::new(),
            colunas: vec![ColunaIndiceRascunho { coluna: id, prefixo: None, desc: false }],
        });
        assert!(validar(&r).is_empty(), "{:?}", mensagens(&r));
    }

    #[test]
    fn nome_vazio_repetido_ou_grande_demais() {
        assert!(tem(&com_colunas(&[("", "int")]), "o nome está vazio"));
        assert!(tem(&com_colunas(&[("a", "int"), ("A", "int")]), "outra coluna já tem este nome"));
        assert!(tem(&com_colunas(&[(" a", "int")]), "espaço"));
        let longo = "x".repeat(65);
        assert!(tem(&com_colunas(&[(longo.as_str(), "int")]), "65 caracteres"));
        let limite = "x".repeat(64);
        assert!(validar(&com_colunas(&[(limite.as_str(), "int")])).is_empty());
    }

    #[test]
    fn tabela_sem_coluna_e_nome_de_tabela_invalido() {
        assert!(tem(&Rascunho::nova("t"), "pelo menos uma coluna"));
        assert!(validar(&Rascunho::nova("t")).iter().any(|p| p.onde == Onde::Colunas));
        let mut r = com_colunas(&[("a", "int")]);
        r.engine = "InnoDB; DROP".into();
        assert!(tem(&r, "só pode ter letras"));
    }

    #[test]
    fn tipo_vazio_ou_com_texto_que_sairia_da_definicao() {
        assert!(tem(&com_colunas(&[("a", "  ")]), "o tipo está vazio"));
        assert!(tem(&com_colunas(&[("a", "int; DROP TABLE x")]), "ponto e vírgula"));
        assert!(tem(&com_colunas(&[("a", "int -- oi")]), "comentário"));
        assert!(tem(&com_colunas(&[("a", "int /* x */")]), "comentário"));
        assert!(tem(&com_colunas(&[("a", "varchar(80")]), "desbalanceados"));
        assert!(tem(&com_colunas(&[("a", "int)")]), "sem abrir"));
        assert!(tem(&com_colunas(&[("a", "enum('a)")]), "aspas sem fechar"));
        assert!(tem(&com_colunas(&[("a", "int, DROP COLUMN b")]), "vírgula fora de parênteses"));
        assert!(validar(&com_colunas(&[("a", "decimal(10,2)")])).is_empty());
        assert!(validar(&com_colunas(&[("a", "enum('x,y','z')")])).is_empty());
    }

    #[test]
    fn padrao_expressao_vazia_e_recusado_no_campo_do_padrao() {
        let mut r = com_colunas(&[("a", "int")]);
        r.colunas[0].coluna.padrao = Some(Padrao::Expressao(String::new()));
        let p = validar(&r);
        assert!(
            p.iter().any(|x| x.campo == CAMPO_PADRAO && x.mensagem == EscolhaError::ExpressaoVazia.to_string()),
            "{p:?}"
        );
        r.colunas[0].coluna.padrao = Some(Padrao::Expressao("uuid()".into()));
        assert!(validar(&r).is_empty());
    }

    #[test]
    fn expressao_de_padrao_e_gerada_passam_pelo_mesmo_crivo() {
        let mut r = com_colunas(&[("a", "int")]);
        r.colunas[0].coluna.padrao = Some(Padrao::Expressao("uuid(); DROP".into()));
        assert!(tem(&r, "padrão como expressão tem ponto e vírgula"));
        let mut g = com_colunas(&[("a", "int")]);
        g.colunas[0].coluna.gerada =
            Some(crate::schema_diff::ColunaGerada { expressao: "1 # x".into(), armazenada: false });
        assert!(tem(&g, "expressão gerada tem comentário"));
        g.colunas[0].coluna.padrao = Some(Padrao::Texto("0".into()));
        assert!(tem(&g, "coluna gerada não pode ter padrão"));
    }

    #[test]
    fn auto_increment_sem_chave_duplicado_ou_em_tipo_nao_numerico() {
        let mut sem_chave = com_colunas(&[("id", "int")]);
        sem_chave.colunas[0].coluna.extra = "auto_increment".into();
        assert!(tem(&sem_chave, "primeira coluna de uma chave"));

        let mut dois = com_colunas(&[("a", "int"), ("b", "int")]);
        dois.colunas[0].coluna.extra = "auto_increment".into();
        dois.colunas[1].coluna.extra = "auto_increment".into();
        assert!(tem(&dois, "só uma coluna pode ter AUTO_INCREMENT"));

        let mut texto = com_colunas(&[("id", "varchar(10)")]);
        texto.colunas[0].coluna.extra = "auto_increment".into();
        texto.indices.push(IndiceRascunho {
            origem: None,
            nome: "ix".into(),
            unico: false,
            tipo: String::new(),
            colunas: vec![ColunaIndiceRascunho { coluna: texto.colunas[0].id, prefixo: None, desc: false }],
        });
        assert!(tem(&texto, "só vale para coluna inteira"));
    }

    #[test]
    fn dois_auto_increment_aparecem_em_cada_coluna_que_tem() {
        let mut r = com_colunas(&[("a", "int"), ("b", "int")]);
        let (a, b) = (r.colunas[0].id, r.colunas[1].id);
        r.colunas[0].coluna.extra = "auto_increment".into();
        r.colunas[1].coluna.extra = "auto_increment".into();
        let ondes: Vec<Onde> = validar(&r)
            .iter()
            .filter(|p| p.mensagem.contains("só uma coluna pode ter AUTO_INCREMENT"))
            .map(|p| p.onde)
            .collect();
        assert_eq!(ondes, vec![Onde::Coluna(a), Onde::Coluna(b)]);
    }

    #[test]
    fn indice_com_nome_reservado_vazio_ou_com_coluna_ruim() {
        let mut r = com_colunas(&[("a", "int")]);
        let id = r.colunas[0].id;
        let ix = |nome: &str, colunas: Vec<usize>| IndiceRascunho {
            origem: None,
            nome: nome.into(),
            unico: false,
            tipo: String::new(),
            colunas: colunas
                .into_iter()
                .map(|coluna| ColunaIndiceRascunho { coluna, prefixo: None, desc: false })
                .collect(),
        };
        r.indices.push(ix("primary", vec![id]));
        assert!(tem(&r, "PRIMARY é reservado"));
        r.indices[0] = ix("ix", vec![]);
        assert!(tem(&r, "o índice não tem coluna"));
        r.indices[0] = ix("ix", vec![999]);
        assert!(tem(&r, "não existe mais no rascunho"));
        r.indices[0] = ix("ix", vec![id, id]);
        assert!(tem(&r, "aparece mais de uma vez"));
        r.indices[0] = ix("ix", vec![id]);
        r.indices.push(ix("IX", vec![id]));
        assert!(tem(&r, "outro índice já tem este nome"));
    }

    #[test]
    fn origem_repetida_e_id_de_coluna_repetido_sao_recusados() {
        let mut r = com_colunas(&[("a", "int"), ("b", "int")]);
        r.colunas[0].origem = Some("a".into());
        r.colunas[1].origem = Some("a".into());
        assert!(tem(&r, "partir da coluna original `a`"));

        let mut r = com_colunas(&[("a", "int"), ("b", "int")]);
        let id = r.colunas[0].id;
        r.colunas[1].id = id;
        assert!(tem(&r, "se repete em outra coluna"));

        let mut r = com_colunas(&[("a", "int")]);
        let id = r.colunas[0].id;
        let mut ix = IndiceRascunho {
            origem: Some("ix_a".into()),
            nome: "ix_a".into(),
            unico: false,
            tipo: String::new(),
            colunas: vec![ColunaIndiceRascunho { coluna: id, prefixo: None, desc: false }],
        };
        r.indices.push(ix.clone());
        ix.nome = "ix_b".into();
        r.indices.push(ix);
        assert!(tem(&r, "partir do índice original `ix_a`"));

        let mut r = com_colunas(&[("a", "int")]);
        let id = r.colunas[0].id;
        let mut fk = ChaveRascunho {
            origem: Some("fk_a".into()),
            nome: "fk_a".into(),
            colunas: vec![id],
            tabela_ref: "outra".into(),
            colunas_ref: vec![Alvo::Externa("id".into())],
            on_delete: String::new(),
            on_update: String::new(),
        };
        r.chaves.push(fk.clone());
        fk.nome = "fk_b".into();
        r.chaves.push(fk);
        assert!(tem(&r, "partir da chave original `fk_a`"));
    }

    #[test]
    fn fk_sem_coluna_com_coluna_removida_ou_com_numero_diferente() {
        let mut r = com_colunas(&[("a", "int"), ("b", "int")]);
        let (a, b) = (r.colunas[0].id, r.colunas[1].id);
        let fk = |colunas: Vec<usize>, refs: Vec<Alvo>| ChaveRascunho {
            origem: None,
            nome: "fk".into(),
            colunas,
            tabela_ref: "outra".into(),
            colunas_ref: refs,
            on_delete: String::new(),
            on_update: String::new(),
        };
        r.chaves.push(fk(vec![], vec![Alvo::Externa("id".into())]));
        assert!(tem(&r, "não tem coluna local"));
        r.chaves[0] = fk(vec![a, b], vec![Alvo::Externa("id".into())]);
        assert!(tem(&r, "2 coluna(s) local(is) e 1 referenciada(s)"));
        r.chaves[0] = fk(vec![999], vec![Alvo::Externa("id".into())]);
        assert!(tem(&r, "coluna local que não existe mais"));
        r.chaves[0] = fk(vec![a], vec![Alvo::Propria(999)]);
        assert!(tem(&r, "da própria tabela que não existe mais"));
        r.chaves[0] = fk(vec![a], vec![Alvo::Externa("id".into())]);
        r.chaves[0].on_delete = "CASCADE; DROP".into();
        assert!(tem(&r, "não é uma ação conhecida"));
        r.chaves[0].on_delete = "set  null".into();
        assert!(validar(&r).is_empty(), "{:?}", mensagens(&r));
    }

    #[test]
    fn coluna_de_fk_removida_aparece_no_problema() {
        let mut r = com_colunas(&[("a", "int")]);
        let id = r.colunas[0].id;
        r.chaves.push(ChaveRascunho {
            origem: None,
            nome: "fk".into(),
            colunas: vec![id],
            tabela_ref: "outra".into(),
            colunas_ref: vec![Alvo::Externa("id".into())],
            on_delete: String::new(),
            on_update: String::new(),
        });
        r.colunas.clear();
        assert!(tem(&r, "coluna local que não existe mais"));
    }

    #[test]
    fn problema_diz_onde_esta() {
        let mut r = com_colunas(&[("a", "int"), ("b", "  ")]);
        let b = r.colunas[1].id;
        r.indices.push(IndiceRascunho {
            origem: None,
            nome: "".into(),
            unico: false,
            tipo: String::new(),
            colunas: vec![],
        });
        let ondes: Vec<Onde> = validar(&r).iter().map(|p| p.onde).collect();
        assert!(ondes.contains(&Onde::Coluna(b)), "{ondes:?}");
        assert!(ondes.contains(&Onde::Indice(0)), "{ondes:?}");
        assert!(!ondes.contains(&Onde::Tabela));
    }

    #[test]
    fn texto_cru_aceita_o_que_o_servidor_aceita() {
        assert_eq!(texto_cru("varchar(80)"), None);
        assert_eq!(texto_cru("enum('it''s','a')"), None);
        assert_eq!(texto_cru("`a` + 1"), None);
        assert_eq!(texto_cru("'a''b'"), None);
        assert_eq!(texto_cru("'a''"), Some("tem aspas sem fechar"));
        assert_eq!(texto_cru("'a\\'"), Some("tem barra invertida logo antes da aspa de fechamento"));
        assert_eq!(texto_cru("'a\\\\d+'"), None);
    }
}
