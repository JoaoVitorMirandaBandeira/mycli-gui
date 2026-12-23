//! Regras das consultas salvas que não dependem de disco nem de interface: quais aparecem para a
//! conexão atual, a árvore de pastas com o filtro por nome, o estado "modificado" do editor e o
//! aviso quando a consulta é de outra conexão ou banco. Arquivos e formato ficam no `mygui-db`.
use std::collections::{BTreeSet, HashMap, HashSet};

/// O que a lista precisa de cada consulta: sem o SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entrada {
    pub nome: String,
    /// Pasta relativa à raiz, com `/` como separador; vazia para a raiz.
    pub pasta: String,
    pub conexao: Option<String>,
    pub banco: Option<String>,
}

/// Para quem a lista mostra consultas: a conexão e o banco da aba ativa (qualquer um pode faltar)
/// ou todas as consultas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Escopo {
    Todas,
    Atual { conexao: Option<String>, banco: Option<String> },
}

/// Um metadado ausente não restringe. Assim, uma consulta sem conexão vale para qualquer conexão
/// (se o banco bater), e uma só com `banco=` vale para esse banco em qualquer conexão.
pub fn visivel(entrada: &Entrada, escopo: &Escopo) -> bool {
    match escopo {
        Escopo::Todas => true,
        Escopo::Atual { conexao, banco } => {
            entrada.conexao.as_ref().is_none_or(|c| conexao.as_ref() == Some(c))
                && entrada.banco.as_ref().is_none_or(|b| banco.as_ref() == Some(b))
        }
    }
}

/// Descrição do que o arquivo diz sobre a origem, para avisos.
pub fn origem(conexao: Option<&str>, banco: Option<&str>) -> String {
    match (conexao, banco) {
        (None, None) => "todas as conexões".into(),
        (Some(c), None) => format!("a conexão “{c}”"),
        (None, Some(b)) => format!("o banco “{b}”"),
        (Some(c), Some(b)) => format!("a conexão “{c}”, banco “{b}”"),
    }
}

/// Aviso para uma consulta aberta fora do escopo dela. `None` quando ela vale para o escopo.
pub fn aviso_de_origem(entrada: &Entrada, atual: &Escopo) -> Option<String> {
    (!visivel(entrada, atual)).then(|| {
        format!(
            "Esta consulta é de {}. Ela foi aberta na conexão atual, sem executar.",
            origem(entrada.conexao.as_deref(), entrada.banco.as_deref())
        )
    })
}

/// Uma linha da lista: pasta (com o estado aberta/recolhida) ou consulta, pelo índice em `entradas`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Linha {
    Pasta { caminho: String, nome: String, profundidade: usize, aberta: bool },
    Consulta { indice: usize, profundidade: usize },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Arvore {
    pub linhas: Vec<Linha>,
    /// Quantas consultas casam com o escopo e o filtro, inclusive as de pastas recolhidas.
    pub consultas: usize,
}

/// Componentes não vazios de um caminho relativo com `/`.
fn componentes(caminho: &str) -> Vec<&str> {
    caminho.split('/').filter(|s| !s.is_empty()).collect()
}

/// Uma pasta fica escondida se alguma das de cima está recolhida.
fn escondida(comps: &[&str], recolhidas: &HashSet<String>) -> bool {
    (1..comps.len()).any(|k| recolhidas.contains(&comps[..k].join("/")))
}

/// Monta a árvore na ordem de exibição: consultas da raiz e, depois, cada pasta com as consultas
/// dela logo abaixo. O filtro (sem diferença de caixa) vale para o nome. Sem filtro, aparecem
/// todas as pastas, vazias inclusive; com filtro, só as que levam a uma consulta que casa.
pub fn arvore(
    entradas: &[Entrada],
    pastas: &[String],
    escopo: &Escopo,
    filtro: &str,
    recolhidas: &HashSet<String>,
) -> Arvore {
    let filtro = filtro.trim().to_lowercase();
    let casam: Vec<usize> = (0..entradas.len())
        .filter(|&i| visivel(&entradas[i], escopo) && entradas[i].nome.to_lowercase().contains(&filtro))
        .collect();
    // BTreeSet de componentes: a ordem já sai em profundidade (`a` antes de `a/b`, e `a/b` antes de `a-x`)
    let mut nos: BTreeSet<Vec<&str>> = BTreeSet::new();
    let mut candidatas: Vec<Vec<&str>> = casam.iter().map(|&i| componentes(&entradas[i].pasta)).collect();
    if filtro.is_empty() {
        candidatas.extend(pastas.iter().map(|p| componentes(p)));
    }
    for comps in candidatas {
        for k in 1..=comps.len() {
            nos.insert(comps[..k].to_vec());
        }
    }
    let mut por_pasta: HashMap<String, Vec<usize>> = HashMap::new();
    for &i in &casam {
        por_pasta.entry(componentes(&entradas[i].pasta).join("/")).or_default().push(i);
    }
    let mut linhas = vec![];
    let filtrando = !filtro.is_empty();
    let consulta = |i: usize, profundidade: usize| Linha::Consulta { indice: i, profundidade };
    linhas.extend(por_pasta.get("").into_iter().flatten().map(|&i| consulta(i, 0)));
    for comps in &nos {
        if !filtrando && escondida(comps, recolhidas) {
            continue;
        }
        let caminho = comps.join("/");
        let aberta = filtrando || !recolhidas.contains(&caminho);
        let nome = comps.last().copied().unwrap_or_default().to_string();
        linhas.push(Linha::Pasta { caminho: caminho.clone(), nome, profundidade: comps.len() - 1, aberta });
        if aberta {
            linhas.extend(por_pasta.get(&caminho).into_iter().flatten().map(|&i| consulta(i, comps.len())));
        }
    }
    Arvore { linhas, consultas: casam.len() }
}

/// Se o editor tem alterações em relação ao texto que o arquivo tinha. Fim de linha não conta:
/// o editor trabalha com LF, e um arquivo com CRLF não deve aparecer alterado logo ao abrir.
pub fn modificado(editor: &str, salvo: &str) -> bool {
    editor.replace("\r\n", "\n") != salvo.replace("\r\n", "\n")
}

/// O nome com `.sql` no fim (sem diferença de caixa), para o diálogo de salvar. `v1.2` vira `v1.2.sql`.
pub fn com_extensao_sql(nome: &str) -> String {
    let nome = nome.trim();
    if nome.to_lowercase().ends_with(".sql") { nome.to_string() } else { format!("{nome}.sql") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entrada(nome: &str, pasta: &str, conexao: Option<&str>, banco: Option<&str>) -> Entrada {
        Entrada {
            nome: nome.into(),
            pasta: pasta.into(),
            conexao: conexao.map(Into::into),
            banco: banco.map(Into::into),
        }
    }

    fn atual(conexao: Option<&str>, banco: Option<&str>) -> Escopo {
        Escopo::Atual { conexao: conexao.map(Into::into), banco: banco.map(Into::into) }
    }

    #[test]
    fn metadado_ausente_nao_restringe() {
        let escopo = atual(Some("loja"), Some("vendas"));
        assert!(visivel(&entrada("g", "", None, None), &escopo));
        assert!(visivel(&entrada("c", "", Some("loja"), None), &escopo));
        assert!(visivel(&entrada("b", "", None, Some("vendas")), &escopo));
        assert!(visivel(&entrada("cb", "", Some("loja"), Some("vendas")), &escopo));
        assert!(!visivel(&entrada("outra", "", Some("prod"), None), &escopo));
        assert!(!visivel(&entrada("outro_banco", "", Some("loja"), Some("estoque")), &escopo));
        assert!(!visivel(&entrada("b_outro", "", None, Some("estoque")), &escopo));
    }

    #[test]
    fn sem_conexao_atual_so_aparecem_as_globais_e_todas_mostram_tudo() {
        let sem = atual(None, None);
        assert!(visivel(&entrada("g", "", None, None), &sem));
        assert!(!visivel(&entrada("c", "", Some("loja"), None), &sem));
        assert!(visivel(&entrada("c", "", Some("loja"), None), &Escopo::Todas));
    }

    #[test]
    fn aviso_de_origem_so_quando_a_consulta_e_de_outro_lugar() {
        let escopo = atual(Some("loja"), Some("vendas"));
        assert_eq!(aviso_de_origem(&entrada("c", "", Some("loja"), None), &escopo), None);
        let aviso = aviso_de_origem(&entrada("c", "", Some("prod"), Some("x")), &escopo).unwrap();
        assert!(aviso.contains("a conexão “prod”, banco “x”"));
        assert_eq!(origem(None, Some("vendas")), "o banco “vendas”");
    }

    #[test]
    fn arvore_segue_a_ordem_em_profundidade_e_recolhe() {
        let entradas =
            [entrada("raiz", "", None, None), entrada("b1", "a/b", None, None), entrada("a1", "a", None, None)];
        let pastas = ["a".to_string(), "a-x".to_string(), "a/b".to_string()];
        let arv = arvore(&entradas, &pastas, &Escopo::Todas, "", &HashSet::new());
        assert_eq!(
            arv.linhas,
            vec![
                Linha::Consulta { indice: 0, profundidade: 0 },
                Linha::Pasta { caminho: "a".into(), nome: "a".into(), profundidade: 0, aberta: true },
                Linha::Consulta { indice: 2, profundidade: 1 },
                Linha::Pasta { caminho: "a/b".into(), nome: "b".into(), profundidade: 1, aberta: true },
                Linha::Consulta { indice: 1, profundidade: 2 },
                Linha::Pasta { caminho: "a-x".into(), nome: "a-x".into(), profundidade: 0, aberta: true },
            ]
        );
        assert_eq!(arv.consultas, 3);
        let recolhidas = HashSet::from(["a".to_string()]);
        let arv = arvore(&entradas, &pastas, &Escopo::Todas, "", &recolhidas);
        assert_eq!(
            arv.linhas,
            vec![
                Linha::Consulta { indice: 0, profundidade: 0 },
                Linha::Pasta { caminho: "a".into(), nome: "a".into(), profundidade: 0, aberta: false },
                Linha::Pasta { caminho: "a-x".into(), nome: "a-x".into(), profundidade: 0, aberta: true },
            ]
        );
        assert_eq!(arv.consultas, 3);
    }

    #[test]
    fn filtro_mostra_so_pastas_com_consulta_que_casa() {
        let entradas = [entrada("Vendas_Mes", "relatorios/2026", None, None), entrada("estoque", "", None, None)];
        let pastas = ["relatorios".to_string(), "relatorios/2026".to_string(), "vazia".to_string()];
        let arv = arvore(&entradas, &pastas, &Escopo::Todas, "  VENDAS ", &HashSet::new());
        assert_eq!(arv.consultas, 1);
        assert_eq!(
            arv.linhas,
            vec![
                Linha::Pasta { caminho: "relatorios".into(), nome: "relatorios".into(), profundidade: 0, aberta: true },
                Linha::Pasta { caminho: "relatorios/2026".into(), nome: "2026".into(), profundidade: 1, aberta: true },
                Linha::Consulta { indice: 0, profundidade: 2 },
            ]
        );
    }

    #[test]
    fn filtro_abre_pastas_recolhidas_e_limpar_volta_como_estavam() {
        let entradas = [entrada("Vendas_Mes", "relatorios/2026", None, None)];
        let pastas = ["relatorios".to_string(), "relatorios/2026".to_string()];
        let recolhidas = HashSet::from(["relatorios".to_string(), "relatorios/2026".to_string()]);
        // com filtro, as pastas que levam ao resultado aparecem abertas mesmo recolhidas
        let arv = arvore(&entradas, &pastas, &Escopo::Todas, "vendas", &recolhidas);
        assert_eq!(
            arv.linhas,
            vec![
                Linha::Pasta { caminho: "relatorios".into(), nome: "relatorios".into(), profundidade: 0, aberta: true },
                Linha::Pasta { caminho: "relatorios/2026".into(), nome: "2026".into(), profundidade: 1, aberta: true },
                Linha::Consulta { indice: 0, profundidade: 2 },
            ]
        );
        // ao limpar o filtro, voltam recolhidas como estavam
        let arv = arvore(&entradas, &pastas, &Escopo::Todas, "", &recolhidas);
        assert_eq!(
            arv.linhas,
            vec![Linha::Pasta {
                caminho: "relatorios".into(),
                nome: "relatorios".into(),
                profundidade: 0,
                aberta: false
            }]
        );
        assert_eq!(arv.consultas, 1);
    }

    #[test]
    fn escopo_filtra_antes_da_arvore_e_pasta_recolhida_esconde_os_filhos() {
        let entradas = [
            entrada("loja_a", "pasta", Some("loja"), None),
            entrada("prod_a", "pasta", Some("prod"), None),
            entrada("so_pasta", "", Some("prod"), None),
        ];
        let pastas = ["pasta".to_string()];
        let escopo = atual(Some("loja"), None);
        let arv = arvore(&entradas, &pastas, &escopo, "", &HashSet::new());
        assert_eq!(arv.consultas, 1);
        assert_eq!(
            arv.linhas,
            vec![
                Linha::Pasta { caminho: "pasta".into(), nome: "pasta".into(), profundidade: 0, aberta: true },
                Linha::Consulta { indice: 0, profundidade: 1 },
            ]
        );
        let recolhidas = HashSet::from(["pasta".to_string()]);
        let arv = arvore(&entradas, &pastas, &escopo, "", &recolhidas);
        assert_eq!(arv.consultas, 1);
        assert_eq!(
            arv.linhas,
            vec![Linha::Pasta { caminho: "pasta".into(), nome: "pasta".into(), profundidade: 0, aberta: false }]
        );
    }

    #[test]
    fn modificado_ignora_fim_de_linha_mas_nao_o_texto() {
        assert!(!modificado("select 1;\n", "select 1;\n"));
        assert!(!modificado("select 1;\n", "select 1;\r\n"));
        assert!(modificado("select 2;\n", "select 1;\r\n"));
        assert!(modificado("select 1;", "select 1;\n"));
    }

    #[test]
    fn nome_ganha_extensao_sql_sem_duplicar() {
        assert_eq!(com_extensao_sql("v1.2"), "v1.2.sql");
        assert_eq!(com_extensao_sql("  mensal.SQL "), "mensal.SQL");
        assert_eq!(com_extensao_sql("x"), "x.sql");
    }
}
