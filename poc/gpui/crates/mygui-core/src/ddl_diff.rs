//! Diff da definição de um objeto (`SHOW CREATE`) contra a última vez que ela foi vista (#35).
//! Regras puras: o `AUTO_INCREMENT=N` das opções da tabela não conta como mudança (muda a cada
//! INSERT), mas o texto comparado e o exibido continuam os originais; o bloco em comentários fica
//! antes do DDL e cada linha começa com `-- `, então nada nele pode ser executado.
//!
//! O diff é um LCS simples por linhas, depois de cortar prefixo e sufixo iguais. Acima do teto de
//! custo (`2000 x 2000` linhas restantes), mostra as linhas restantes como removidas e depois
//! adicionadas, sem montar a tabela do LCS.

use crate::sql::{Token, TokenKind, lex};

/// Máximo de linhas de diferença mostradas; o resto é resumido no rodapé.
pub const MAX_LINHAS_BLOCO: usize = 200;

/// Teto do produto das linhas restantes para montar a tabela do LCS.
pub const MAX_LINHAS_LCS: usize = 2000;
const TETO_CUSTO_LCS: usize = MAX_LINHAS_LCS * MAX_LINHAS_LCS;

/// Se a linha antiga saiu (`-- - `) ou a nova entrou (`-- + `).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoDiferenca {
    Removida,
    Adicionada,
}

/// Uma linha que mudou, com o texto original (sem o prefixo de comentário).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinhaDiferenca {
    pub tipo: TipoDiferenca,
    pub texto: String,
}

fn eh_palavra(t: &Token<'_>, palavra: &str) -> bool {
    t.kind == TokenKind::Word && t.text.eq_ignore_ascii_case(palavra)
}

fn eh_op(t: &Token<'_>, op: &str) -> bool {
    t.kind == TokenKind::Op && t.text == op
}

/// Tira do texto, só para comparação, as opções de tabela `AUTO_INCREMENT=N`. O que está entre
/// aspas, crases ou comentários e as opções de coluna dentro dos parênteses ficam intactos.
pub fn ignorar_auto_increment(definicao: &str) -> String {
    let tokens = lex(definicao);
    let mut i = 0;
    while i < tokens.len() && tokens[i].kind == TokenKind::Comment {
        i += 1;
    }
    if i >= tokens.len() || !eh_palavra(&tokens[i], "create") {
        return definicao.to_string();
    }
    i += 1;
    if i < tokens.len() && eh_palavra(&tokens[i], "temporary") {
        i += 1;
    }
    if i >= tokens.len() || !eh_palavra(&tokens[i], "table") {
        return definicao.to_string();
    }
    i += 1;

    // Acha o parêntese principal (colunas e índices): as opções da tabela vêm depois dele.
    let mut depth: i32 = 0;
    let mut abriu = false;
    while i < tokens.len() {
        let t = &tokens[i];
        if eh_op(t, "(") {
            depth += 1;
            abriu = true;
        } else if eh_op(t, ")") {
            depth -= 1;
            if abriu && depth == 0 {
                i += 1;
                break;
            }
        }
        i += 1;
    }
    if !abriu {
        return definicao.to_string();
    }

    let mut remocoes: Vec<(usize, usize)> = Vec::new();
    let mut j = i;
    while j < tokens.len() {
        let t = &tokens[j];
        if eh_op(t, "(") {
            depth += 1;
        } else if eh_op(t, ")") {
            depth -= 1;
        }
        if depth == 0
            && eh_palavra(t, "auto_increment")
            && j + 2 < tokens.len()
            && eh_op(&tokens[j + 1], "=")
            && tokens[j + 2].kind == TokenKind::Num
        {
            let numero = &tokens[j + 2];
            let mut inicio = t.pos;
            let bytes = definicao.as_bytes();
            while inicio > 0 && matches!(bytes[inicio - 1], b' ' | b'\t') {
                inicio -= 1;
            }
            remocoes.push((inicio, numero.pos + numero.text.len()));
            j += 3;
            continue;
        }
        j += 1;
    }
    if remocoes.is_empty() {
        return definicao.to_string();
    }

    let mut saiu = String::with_capacity(definicao.len());
    let mut ultimo = 0;
    for (inicio, fim) in remocoes {
        if inicio < ultimo {
            continue;
        }
        saiu.push_str(&definicao[ultimo..inicio]);
        ultimo = fim;
    }
    saiu.push_str(&definicao[ultimo..]);
    saiu
}

fn dividir(texto: &str) -> Vec<&str> {
    texto.split('\n').map(|linha| linha.strip_suffix('\r').unwrap_or(linha)).collect()
}

fn empurrar(saida: &mut Vec<LinhaDiferenca>, tipo: TipoDiferenca, originais: &[&str], indice: usize) {
    let texto = originais.get(indice).copied().unwrap_or("").to_string();
    saida.push(LinhaDiferenca { tipo, texto });
}

fn lcs_pares(a: &[&str], b: &[&str]) -> Vec<(usize, usize)> {
    let linhas = a.len();
    let colunas = b.len();
    let largura = colunas + 1;
    let mut dp = vec![0u16; (linhas + 1) * largura];
    for i in (0..linhas).rev() {
        for j in (0..colunas).rev() {
            dp[i * largura + j] = if a[i] == b[j] {
                dp[(i + 1) * largura + j + 1] + 1
            } else {
                dp[(i + 1) * largura + j].max(dp[i * largura + j + 1])
            };
        }
    }
    let mut pares = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < linhas && j < colunas {
        if a[i] == b[j] {
            pares.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * largura + j] >= dp[i * largura + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pares
}

/// Linhas que mudaram, em ordem; prefixo e sufixo iguais não aparecem. Compara sem o
/// `AUTO_INCREMENT=N` das opções da tabela, mas devolve o texto original de cada linha.
pub fn diferencas(antiga: &str, nova: &str) -> Vec<LinhaDiferenca> {
    let antiga_norm = ignorar_auto_increment(antiga);
    let nova_norm = ignorar_auto_increment(nova);
    let antigas = dividir(antiga);
    let novas = dividir(nova);
    let a = dividir(&antiga_norm);
    let b = dividir(&nova_norm);

    let mut prefixo = 0;
    while prefixo < a.len() && prefixo < b.len() && a[prefixo] == b[prefixo] {
        prefixo += 1;
    }
    let mut sufixo = 0;
    while sufixo < a.len().saturating_sub(prefixo)
        && sufixo < b.len().saturating_sub(prefixo)
        && a[a.len() - 1 - sufixo] == b[b.len() - 1 - sufixo]
    {
        sufixo += 1;
    }
    let a_mid = &a[prefixo..a.len() - sufixo];
    let b_mid = &b[prefixo..b.len() - sufixo];

    let mut saida = Vec::new();
    if a_mid.is_empty() {
        for j in 0..b_mid.len() {
            empurrar(&mut saida, TipoDiferenca::Adicionada, &novas, prefixo + j);
        }
        return saida;
    }
    if b_mid.is_empty() {
        for i in 0..a_mid.len() {
            empurrar(&mut saida, TipoDiferenca::Removida, &antigas, prefixo + i);
        }
        return saida;
    }

    if a_mid.len().saturating_mul(b_mid.len()) > TETO_CUSTO_LCS {
        for i in 0..a_mid.len() {
            empurrar(&mut saida, TipoDiferenca::Removida, &antigas, prefixo + i);
        }
        for j in 0..b_mid.len() {
            empurrar(&mut saida, TipoDiferenca::Adicionada, &novas, prefixo + j);
        }
        return saida;
    }

    let pares = lcs_pares(a_mid, b_mid);
    let (mut ia, mut ib) = (0, 0);
    for (pa, pb) in pares {
        for i in ia..pa {
            empurrar(&mut saida, TipoDiferenca::Removida, &antigas, prefixo + i);
        }
        for j in ib..pb {
            empurrar(&mut saida, TipoDiferenca::Adicionada, &novas, prefixo + j);
        }
        ia = pa + 1;
        ib = pb + 1;
    }
    for i in ia..a_mid.len() {
        empurrar(&mut saida, TipoDiferenca::Removida, &antigas, prefixo + i);
    }
    for j in ib..b_mid.len() {
        empurrar(&mut saida, TipoDiferenca::Adicionada, &novas, prefixo + j);
    }
    saida
}

/// Bloco de comentários para colocar antes do DDL, ou `None` quando nada mudou. `nome` é o nome
/// do objeto e `quando` é a data e hora locais da última vez que ele foi visto, já formatadas.
pub fn bloco_comentario(antiga: &str, nova: &str, nome: &str, quando: &str) -> Option<String> {
    let linhas = diferencas(antiga, nova);
    if linhas.is_empty() {
        return None;
    }
    let nome = nome.replace(['\r', '\n'], " ").replace('`', "``");
    let quando = quando.replace(['\r', '\n'], " ");
    let mut bloco = format!("-- `{nome}` mudou desde {quando}:");
    for linha in linhas.iter().take(MAX_LINHAS_BLOCO) {
        let prefixo = match linha.tipo {
            TipoDiferenca::Removida => "-- - ",
            TipoDiferenca::Adicionada => "-- + ",
        };
        bloco.push('\n');
        bloco.push_str(prefixo);
        bloco.push_str(&linha.texto.replace(['\r', '\n'], " "));
    }
    if linhas.len() > MAX_LINHAS_BLOCO {
        bloco.push_str(&format!("\n-- … e {} linhas omitidas", linhas.len() - MAX_LINHAS_BLOCO));
    }
    Some(bloco)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABELA: &str = "CREATE TABLE `t` (\n  `id` int NOT NULL AUTO_INCREMENT,\n  `nome` varchar(20) DEFAULT NULL,\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB AUTO_INCREMENT=5 DEFAULT CHARSET=utf8mb4";

    #[test]
    fn igual_nao_gera_bloco() {
        assert_eq!(bloco_comentario(TABELA, TABELA, "t", "23/12/2026 10:00:00"), None);
        assert!(diferencas(TABELA, TABELA).is_empty());
    }

    #[test]
    fn coluna_adicionada_removida_e_trocada() {
        let com_email = TABELA.replace(
            "  `nome` varchar(20) DEFAULT NULL,\n",
            "  `nome` varchar(20) DEFAULT NULL,\n  `email` varchar(100) DEFAULT NULL,\n",
        );
        let dif = diferencas(TABELA, &com_email);
        assert_eq!(
            dif,
            vec![LinhaDiferenca {
                tipo: TipoDiferenca::Adicionada,
                texto: "  `email` varchar(100) DEFAULT NULL,".into()
            }]
        );

        let sem_nome = TABELA.replace("  `nome` varchar(20) DEFAULT NULL,\n", "");
        assert_eq!(
            diferencas(TABELA, &sem_nome),
            vec![LinhaDiferenca { tipo: TipoDiferenca::Removida, texto: "  `nome` varchar(20) DEFAULT NULL,".into() }]
        );

        let trocada = TABELA.replace("`nome` varchar(20)", "`nome` varchar(120)");
        assert_eq!(
            diferencas(TABELA, &trocada),
            vec![
                LinhaDiferenca { tipo: TipoDiferenca::Removida, texto: "  `nome` varchar(20) DEFAULT NULL,".into() },
                LinhaDiferenca { tipo: TipoDiferenca::Adicionada, texto: "  `nome` varchar(120) DEFAULT NULL,".into() },
            ]
        );
    }

    #[test]
    fn ignora_auto_increment_somente_das_opcoes_da_tabela() {
        let outro_numero = TABELA.replace("AUTO_INCREMENT=5", "AUTO_INCREMENT=987");
        assert!(diferencas(TABELA, &outro_numero).is_empty());
        assert_eq!(bloco_comentario(TABELA, &outro_numero, "t", "23/12/2026 10:00:00"), None);

        let com_espacos = TABELA.replace("AUTO_INCREMENT=5", "AUTO_INCREMENT = 987");
        assert!(diferencas(TABELA, &com_espacos).is_empty());

        // Só a opção da tabela sai; o `AUTO_INCREMENT` da coluna continua.
        let normalizada = ignorar_auto_increment(TABELA);
        assert!(!normalizada.contains("AUTO_INCREMENT=5"));
        assert!(normalizada.contains("`id` int NOT NULL AUTO_INCREMENT"));
        assert!(bloco_comentario(TABELA, &outro_numero, "t", "23/12/2026 10:00:00").is_none());
    }

    #[test]
    fn auto_increment_dentro_de_comentario_conta_como_mudanca() {
        let tabela = "CREATE TABLE `t` (\n  `id` int NOT NULL AUTO_INCREMENT COMMENT 'AUTO_INCREMENT=5',\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB AUTO_INCREMENT=5 DEFAULT CHARSET=utf8mb4";
        let nova = tabela.replace("COMMENT 'AUTO_INCREMENT=5'", "COMMENT 'AUTO_INCREMENT=6'");
        let dif = diferencas(tabela, &nova);
        assert_eq!(dif.len(), 2);
        assert_eq!(dif[0].tipo, TipoDiferenca::Removida);
        assert!(dif[0].texto.contains("COMMENT 'AUTO_INCREMENT=5'"));
        assert_eq!(dif[1].tipo, TipoDiferenca::Adicionada);
        assert!(dif[1].texto.contains("COMMENT 'AUTO_INCREMENT=6'"));
        // A opção da tabela continua ignorada junto com a mudança real do comentário.
        let normalizada = ignorar_auto_increment(tabela);
        assert!(normalizada.contains("COMMENT 'AUTO_INCREMENT=5'"));
        assert!(!normalizada.contains("AUTO_INCREMENT=5 DEFAULT"));

        // COMMENT da própria tabela (entre as opções), com aspas, também é texto de verdade.
        let com_comment_tabela = "CREATE TABLE `t` (\n  `id` int NOT NULL\n) ENGINE=InnoDB AUTO_INCREMENT=5 COMMENT='AUTO_INCREMENT=5' DEFAULT CHARSET=utf8mb4";
        let comment_novo = com_comment_tabela.replace("COMMENT='AUTO_INCREMENT=5'", "COMMENT='AUTO_INCREMENT=6'");
        let dif = diferencas(com_comment_tabela, &comment_novo);
        assert_eq!(dif.len(), 2);
        assert!(dif[0].texto.contains("COMMENT='AUTO_INCREMENT=5'"));
        assert!(dif[1].texto.contains("COMMENT='AUTO_INCREMENT=6'"));
    }

    #[test]
    fn bloco_comenta_todas_as_linhas_inclusive_corpo_com_ponto_e_virgula_e_diretiva() {
        let antiga = "CREATE PROCEDURE `p`()\nBEGIN\n  SELECT 1;\n  /*! DROP TABLE x */;\n  -- DELIMITER $$\nEND";
        let nova = "CREATE PROCEDURE `p`()\nBEGIN\n  SELECT 2;\n  /*! DROP TABLE y */;\n  -- DELIMITER //\nEND";
        let bloco = bloco_comentario(antiga, nova, "p", "23/12/2026 10:00:00").unwrap();
        assert_eq!(bloco.lines().next().unwrap(), "-- `p` mudou desde 23/12/2026 10:00:00:");
        for linha in bloco.lines() {
            assert!(linha.starts_with("-- "), "linha do bloco sem comentário: {linha:?}");
        }
        assert!(bloco.contains("-- -   /*! DROP TABLE x */;"));
        assert!(bloco.contains("-- +   /*! DROP TABLE y */;"));
        assert!(bloco.contains("-- -   -- DELIMITER $$"));
        assert!(bloco.contains("-- +   -- DELIMITER //"));
        let texto = format!("{bloco}\n\nDELIMITER $$\n{nova}\n$$\nDELIMITER ;");
        assert_eq!(crate::sql::statements(&texto).unwrap().len(), 1);
    }

    #[test]
    fn cabecalho_escapa_crase_e_nao_quebra_linha_no_nome() {
        let bloco = bloco_comentario("a", "b", "t`x\nlinha 2", "23/12/2026 10:00\n00").unwrap();
        let primeira = bloco.lines().next().unwrap();
        assert_eq!(primeira, "-- `t``x linha 2` mudou desde 23/12/2026 10:00 00:");
        assert!(bloco.lines().all(|l| l.starts_with("-- ")));
    }

    #[test]
    fn linha_com_delimiter_no_bloco_continua_comentada() {
        let antiga = "DELIMITER ;\nSELECT 1;";
        let nova = "DELIMITER $$\nSELECT 2;";
        let bloco = bloco_comentario(antiga, nova, "p", "23/12/2026 10:00:00").unwrap();
        assert!(bloco.contains("-- + DELIMITER $$"));
        assert!(bloco.lines().all(|l| l.starts_with("-- ")));
        let texto = format!("{bloco}\n\nSELECT 1;");
        let partes = crate::sql::statements(&texto).unwrap();
        assert_eq!(partes.len(), 1);
        assert_eq!(partes[0].delimiter, ";");
    }

    #[test]
    fn limita_as_linhas_do_bloco_e_diz_quantas_faltaram() {
        let antiga: String = (0..250).map(|i| format!("linha antiga {i}")).collect::<Vec<_>>().join("\n");
        let nova: String = (0..250).map(|i| format!("linha nova {i}")).collect::<Vec<_>>().join("\n");
        let dif = diferencas(&antiga, &nova);
        assert_eq!(dif.len(), 500);
        let bloco = bloco_comentario(&antiga, &nova, "p", "23/12/2026 10:00:00").unwrap();
        let linhas: Vec<&str> = bloco.lines().collect();
        assert_eq!(linhas[0], "-- `p` mudou desde 23/12/2026 10:00:00:");
        assert_eq!(linhas.len(), 1 + MAX_LINHAS_BLOCO + 1);
        assert!(linhas[1].starts_with("-- - linha antiga 0"));
        assert!(linhas[MAX_LINHAS_BLOCO].starts_with("-- - linha antiga 199"));
        assert_eq!(linhas[MAX_LINHAS_BLOCO + 1], "-- … e 300 linhas omitidas");
        for linha in &linhas[..linhas.len() - 1] {
            assert!(linha.starts_with("-- "));
        }
    }

    #[test]
    fn acima_do_teto_mostra_tudo_removido_e_adicionado() {
        let antiga: String = (0..2001).map(|i| format!("a{i}")).collect::<Vec<_>>().join("\n");
        let nova: String = (0..2001).map(|i| format!("b{i}")).collect::<Vec<_>>().join("\n");
        let dif = diferencas(&antiga, &nova);
        assert_eq!(dif.len(), 4002);
        assert!(dif[..2001].iter().all(|l| l.tipo == TipoDiferenca::Removida));
        assert!(dif[2001..].iter().all(|l| l.tipo == TipoDiferenca::Adicionada));
        assert_eq!(dif[0].texto, "a0");
        assert_eq!(dif[2001].texto, "b0");
    }

    #[test]
    fn prefixo_e_sufixo_iguais_nao_entram_no_diff() {
        let antiga = "a\nb\nc\nd\ne";
        let nova = "a\nb\nX\nd\ne";
        let dif = diferencas(antiga, nova);
        assert_eq!(
            dif,
            vec![
                LinhaDiferenca { tipo: TipoDiferenca::Removida, texto: "c".into() },
                LinhaDiferenca { tipo: TipoDiferenca::Adicionada, texto: "X".into() },
            ]
        );
    }

    #[test]
    fn auto_increment_de_tabela_que_nao_e_create_table_fica_intacto() {
        let def = "CREATE VIEW `v` AS SELECT 'AUTO_INCREMENT=5' AS x";
        assert_eq!(ignorar_auto_increment(def), def);
        let proc = "CREATE PROCEDURE `p`() SET @x = 'AUTO_INCREMENT=5'";
        assert_eq!(ignorar_auto_increment(proc), proc);
    }
}
