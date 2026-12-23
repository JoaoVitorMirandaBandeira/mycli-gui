//! Regras do painel do servidor (#36), sem falar com o servidor: ordem e filtro dos processos, o
//! alvo do `KILL`, o histórico da pulsação, a árvore dos bloqueios e a busca nas variáveis.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Display;

use mygui_core::deadlock::Trava;
use mygui_db::server_panel::{Bloqueio, Processo};

/// Processo que passa disso (em segundos) aparece destacado.
pub const LONGO_S: u64 = 10;
/// Pontos da sparkline da pulsação: um por leitura (2 s), dois minutos.
pub const PONTOS: usize = 60;
/// Caracteres do SQL que aparecem na linha da tabela e na confirmação do `KILL`.
pub const SQL_VISTO: usize = 300;
/// Linhas da árvore de bloqueios desenhadas no máximo; passando disso, o painel avisa.
pub const LINHAS_ARVORE: usize = 400;

/// As posições (em `processos`) dos que casam com o filtro: ativos primeiro, mais tempo dentro de cada
/// grupo e, em empate, pelo id (assim as linhas não trocam de lugar a cada leitura). Devolve posições
/// para a tela não copiar os processos a cada desenho.
pub fn ordem_processos(processos: &[Processo], filtro: &str) -> Vec<usize> {
    let needle = filtro.trim().to_lowercase();
    let mut out: Vec<usize> =
        (0..processos.len()).filter(|&i| needle.is_empty() || casa(&processos[i], &needle)).collect();
    out.sort_by(|&a, &b| {
        let (a, b) = (&processos[a], &processos[b]);
        e_inativo(a).cmp(&e_inativo(b)).then(b.tempo_s.cmp(&a.tempo_s)).then(a.id.cmp(&b.id))
    });
    out
}

/// O filtro procura no id, usuário, host, banco, comando, estado e SQL, sem diferença de caixa. O SQL é
/// o corte que a lista traz (o começo da consulta).
fn casa(p: &Processo, needle: &str) -> bool {
    let contem = |s: &str| s.to_lowercase().contains(needle);
    contem(&p.id.to_string())
        || contem(&p.usuario)
        || contem(&p.host)
        || contem(p.banco.as_deref().unwrap_or(""))
        || contem(&p.comando)
        || contem(p.estado.as_deref().unwrap_or(""))
        || contem(p.sql.as_deref().unwrap_or(""))
}

/// Passou do limite: o processo aparece destacado.
pub fn e_longo(p: &Processo) -> bool {
    !e_inativo(p) && p.tempo_s > LONGO_S
}

fn e_inativo(p: &Processo) -> bool {
    let comando = p.comando.to_ascii_lowercase();
    matches!(comando.as_str(), "sleep" | "daemon") || comando.starts_with("binlog dump")
}

/// É o processo da própria conexão do painel? Esse não pode ser encerrado por engano.
pub fn e_deste_painel(p: &Processo, proprio: Option<u64>) -> bool {
    proprio == Some(p.id)
}

/// O processo que a confirmação do `KILL` mostrou. O comando segue o id; usuário e host dizem se o
/// id ainda é o mesmo processo na hora de executar. O tamanho e o MD5 são da consulta inteira, para
/// reconferir o `KILL QUERY` mesmo quando a tela só tem o corte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alvo {
    pub id: u64,
    pub usuario: String,
    pub host: String,
    pub sql: Option<String>,
    pub sql_tamanho: Option<u64>,
    pub sql_md5: Option<String>,
}

impl Alvo {
    pub fn de(p: &Processo) -> Self {
        Alvo {
            id: p.id,
            usuario: p.usuario.clone(),
            host: p.host.clone(),
            sql: p.sql.clone(),
            sql_tamanho: p.sql_tamanho,
            sql_md5: p.sql_md5.clone(),
        }
    }
}

/// Confere o alvo com a lista mais nova do servidor. `Err` traz o motivo para o usuário: nesse caso
/// nada é encerrado. O `KILL QUERY` exige a mesma consulta: o mesmo tamanho e o mesmo MD5 do texto
/// inteiro, e sem tamanho ou MD5 de referência a conferência recusa.
pub fn confere_alvo(atual: &[Processo], alvo: &Alvo, so_consulta: bool) -> Result<(), String> {
    let Some(p) = atual.iter().find(|p| p.id == alvo.id) else {
        return Err(format!("O processo {} já não existe. Nada foi encerrado.", alvo.id));
    };
    if p.usuario != alvo.usuario || p.host != alvo.host {
        return Err(format!("O id {} agora é de outro usuário ou host. Nada foi encerrado.", alvo.id));
    }
    if so_consulta {
        let tem_texto = alvo.sql.as_deref().is_some_and(|s| !s.trim().is_empty());
        let mesma = alvo.sql_md5.is_some() && p.sql_tamanho == alvo.sql_tamanho && p.sql_md5 == alvo.sql_md5;
        if !tem_texto || !mesma {
            return Err("o processo já está em outra consulta. Nada foi encerrado.".into());
        }
    }
    Ok(())
}

/// O SQL cortado em `max` caracteres, sem espaços nas pontas; o corte ganha reticências.
pub fn corta_sql(sql: &str, max: usize) -> String {
    let texto = sql.trim();
    match texto.char_indices().nth(max) {
        Some((fim, _)) => format!("{}…", texto[..fim].trim_end()),
        None => texto.to_string(),
    }
}

/// Os últimos `PONTOS` valores de uma taxa. `None` é lacuna (a leitura não tinha taxa), não zero.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Historico {
    pontos: VecDeque<Option<f64>>,
}

impl Historico {
    pub fn empurra(&mut self, valor: Option<f64>) {
        if self.pontos.len() == PONTOS {
            self.pontos.pop_front();
        }
        self.pontos.push_back(valor);
    }

    pub fn pontos(&self) -> Vec<Option<f64>> {
        self.pontos.iter().copied().collect()
    }
}

/// Altura de cada ponto, de 0 a 1, relativa ao maior valor. Lacuna continua lacuna; se nenhum valor
/// passa de zero, todos ficam em zero.
pub fn alturas(pontos: &[Option<f64>]) -> Vec<Option<f32>> {
    let maior = pontos.iter().flatten().copied().fold(0.0_f64, f64::max);
    pontos.iter().map(|p| p.map(|v| if maior > 0.0 { (v / maior) as f32 } else { 0.0 })).collect()
}

/// Um valor para a tela: `—` quando o servidor não deu (NULL ou sem leitura), nunca zero.
pub fn valor<T: Display>(v: Option<T>) -> String {
    v.map_or_else(|| "—".to_string(), |v| v.to_string())
}

/// As variáveis (ou o status) cujo nome ou valor casa com o filtro, na ordem do nome.
pub fn filtra_pares<'a>(pares: &'a BTreeMap<String, String>, filtro: &str) -> Vec<(&'a str, &'a str)> {
    let needle = filtro.trim().to_lowercase();
    pares
        .iter()
        .filter(|(nome, valor)| {
            needle.is_empty() || nome.to_lowercase().contains(&needle) || valor.to_lowercase().contains(&needle)
        })
        .map(|(nome, valor)| (nome.as_str(), valor.as_str()))
        .collect()
}

/// Uma linha da árvore de bloqueios, já com os ramos: `texto` é o que a tela mostra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinhaArvore {
    pub texto: String,
    pub id: u64,
    pub em_ciclo: bool,
}

#[derive(Default)]
struct No {
    filhos: BTreeMap<u64, No>,
}

/// A árvore "quem trava quem" a partir das cadeias. Cada processo que bloqueia é um nó e os que ele
/// trava ficam embaixo, com a tabela do bloqueio ao lado. Processos em ciclo saem marcados.
pub fn arvore(cadeias: &[Vec<u64>], ciclos: &[Vec<u64>], bloqueios: &[Bloqueio]) -> Vec<LinhaArvore> {
    let mut raiz = No::default();
    for cadeia in cadeias {
        let mut no = &mut raiz;
        for id in cadeia {
            no = no.filhos.entry(*id).or_default();
        }
    }
    let tabelas: BTreeMap<(u64, u64), &str> =
        bloqueios.iter().filter_map(|b| Some(((b.bloqueador, b.bloqueado), b.tabela.as_deref()?))).collect();
    let em_ciclo: BTreeSet<u64> = ciclos.iter().flatten().copied().collect();
    let mut out = vec![];
    desenha(&raiz, None, "", true, &tabelas, &em_ciclo, &mut out);
    out
}

/// Desenha um nível da árvore. No nível de cima os nós não têm ramo; nos outros, `└─`/`├─`.
fn desenha(
    no: &No,
    pai: Option<u64>,
    prefixo: &str,
    de_cima: bool,
    tabelas: &BTreeMap<(u64, u64), &str>,
    em_ciclo: &BTreeSet<u64>,
    out: &mut Vec<LinhaArvore>,
) {
    let total = no.filhos.len();
    for (i, (id, filho)) in no.filhos.iter().enumerate() {
        if out.len() >= LINHAS_ARVORE {
            return;
        }
        let ultimo = i + 1 == total;
        let (ramo, abaixo) = if de_cima {
            (String::new(), prefixo.to_string())
        } else {
            let ramo = if ultimo { "└─ " } else { "├─ " };
            (ramo.to_string(), format!("{prefixo}{}", if ultimo { "   " } else { "│  " }))
        };
        let mut texto = format!("{prefixo}{ramo}{id}");
        if let Some(tabela) = pai.and_then(|p| tabelas.get(&(p, *id))) {
            texto.push_str(&format!(" · {tabela}"));
        }
        let ciclo = em_ciclo.contains(id);
        if ciclo {
            texto.push_str("  (ciclo)");
        }
        out.push(LinhaArvore { texto, id: *id, em_ciclo: ciclo });
        desenha(filho, Some(*id), &abaixo, false, tabelas, em_ciclo, out);
    }
}

/// Um ciclo como texto, fechado no primeiro id: `2 → 5 → 3 → 2`.
pub fn texto_ciclo(ciclo: &[u64]) -> String {
    let mut partes: Vec<String> = ciclo.iter().map(u64::to_string).collect();
    if let Some(primeiro) = ciclo.first() {
        partes.push(primeiro.to_string());
    }
    partes.join(" → ")
}

/// Uma trava como o cartão do deadlock a escreve: `tabela.índice (modo)`. O que o texto não trouxe vira `—`.
pub fn texto_trava(trava: &Trava) -> String {
    let alvo = match (&trava.tabela, &trava.indice) {
        (Some(tabela), Some(indice)) => format!("{tabela}.{indice}"),
        (Some(tabela), None) => tabela.clone(),
        (None, Some(indice)) => indice.clone(),
        (None, None) => "—".to_string(),
    };
    match &trava.modo {
        Some(modo) => format!("{alvo} ({modo})"),
        None => alvo,
    }
}

/// A ligação entre duas transações: a espera de uma está com a outra.
pub fn texto_ligacao(espera: &Trava, dono: u32) -> String {
    format!("espera {}, que está com a transação {dono}", texto_trava(espera))
}

/// O SQL de uma transação numa linha só (as quebras viram espaço), cortado em `max` caracteres.
pub fn sql_numa_linha(sql: &str, max: usize) -> String {
    corta_sql(&sql.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Um processo; o tamanho e o MD5 saem do próprio `sql` (o MD5 é sintético: muda com o texto).
    fn proc(id: u64, usuario: &str, host: &str, tempo_s: u64, sql: Option<&str>) -> Processo {
        Processo {
            id,
            usuario: usuario.into(),
            host: host.into(),
            banco: Some("demo".into()),
            comando: "Query".into(),
            tempo_s,
            estado: None,
            sql: sql.map(String::from),
            sql_tamanho: sql.map(|s| s.chars().count() as u64),
            sql_md5: sql.map(|s| format!("md5:{s}")),
        }
    }

    fn bl(bloqueado: u64, bloqueador: u64, tabela: Option<&str>) -> Bloqueio {
        Bloqueio { bloqueado, bloqueador, tabela: tabela.map(String::from), sql: None }
    }

    /// Os ids na ordem em que a tela os mostra.
    fn ids(lista: &[Processo], filtro: &str) -> Vec<u64> {
        ordem_processos(lista, filtro).into_iter().map(|i| lista[i].id).collect()
    }

    #[test]
    fn inativos_ficam_no_fim_sem_destaque() {
        let mut lista = vec![proc(1, "app", "h", 11, None), proc(2, "app", "h", 20, None)];
        for (i, comando) in ["sLeEp", "DAEMON", "Binlog Dump", "binlog dump GTID"].iter().enumerate() {
            let mut p = proc(i as u64 + 3, "app", "h", 100 + i as u64, None);
            p.comando = comando.to_string();
            assert!(!e_longo(&p));
            lista.push(p);
        }
        assert!(e_longo(&lista[0]));
        assert_eq!(ids(&lista, ""), [2, 1, 6, 5, 4, 3]);
    }

    #[test]
    fn kill_query_confere_a_consulta_inteira_e_kill_so_confere_dono() {
        // a lista traz só o corte de 1000 caracteres: a mesma cabeça com outro final não pode passar
        let corte = "a".repeat(1000);
        let p = Processo {
            sql: Some(corte),
            sql_tamanho: Some(1100),
            sql_md5: Some("md5-1".into()),
            ..proc(7, "app", "h", 30, None)
        };
        let alvo = Alvo::de(&p);
        assert_eq!(confere_alvo(std::slice::from_ref(&p), &alvo, true), Ok(()));
        let mudou = [
            // mesmo corte, outro final: só o MD5 denuncia
            Processo { sql_md5: Some("md5-2".into()), ..p.clone() },
            // mesmo corte, mais longa: o tamanho denuncia
            Processo { sql_tamanho: Some(1101), ..p.clone() },
            // o servidor não deu tamanho nem MD5 (INFO nulo)
            Processo { sql: None, sql_tamanho: None, sql_md5: None, ..p.clone() },
        ];
        for atual in &mudou {
            let atual = std::slice::from_ref(atual);
            assert!(confere_alvo(atual, &alvo, true).unwrap_err().contains("o processo já está em outra consulta"));
            // o KILL de conexão não olha a consulta: continua conferindo só o dono
            assert_eq!(confere_alvo(atual, &alvo, false), Ok(()));
        }
        // sem MD5 de referência, o KILL QUERY não tem o que conferir
        let sem_md5 = Alvo { sql_md5: None, ..alvo.clone() };
        assert!(confere_alvo(std::slice::from_ref(&p), &sem_md5, true).is_err());
        // processo ocioso (sem consulta): o KILL QUERY não tem o que encerrar
        let ocioso = proc(7, "app", "h", 0, None);
        assert!(confere_alvo(std::slice::from_ref(&ocioso), &Alvo::de(&ocioso), true).is_err());
    }

    #[test]
    fn processos_mais_longos_primeiro_e_empate_pelo_id() {
        let lista = [proc(3, "a", "h", 5, None), proc(9, "b", "h", 20, None), proc(4, "c", "h", 5, None)];
        assert_eq!(ids(&lista, ""), [9, 3, 4]);
    }

    #[test]
    fn filtro_casa_usuario_sql_e_id_sem_diferenca_de_caixa() {
        let lista = [
            proc(1, "Ana", "10.0.0.5", 1, Some("SELECT * FROM pedidos")),
            proc(2, "bruno", "10.0.0.6", 1, Some("UPDATE contas SET x = 1")),
        ];
        assert_eq!(ids(&lista, "ANA")[0], 1);
        assert_eq!(ids(&lista, "pedidos")[0], 1);
        assert_eq!(ids(&lista, "contas")[0], 2);
        assert_eq!(ids(&lista, "2")[0], 2);
        assert!(ids(&lista, "nada-disso").is_empty());
        assert_eq!(ids(&lista, "  ").len(), 2);
    }

    #[test]
    fn destaque_so_acima_do_limite() {
        assert!(!e_longo(&proc(1, "app", "h", LONGO_S, None)));
        assert!(e_longo(&proc(1, "app", "h", LONGO_S + 1, None)));
    }

    #[test]
    fn processo_deste_painel_e_identificado() {
        let p = proc(7, "app", "h", 0, None);
        assert!(e_deste_painel(&p, Some(7)));
        assert!(!e_deste_painel(&p, Some(8)));
        assert!(!e_deste_painel(&p, None));
    }

    #[test]
    fn alvo_confere_quando_o_processo_segue_igual() {
        let alvo = Alvo::de(&proc(7, "app", "10.0.0.5", 3, None));
        let atual = [proc(7, "app", "10.0.0.5", 40, None)];
        assert_eq!(confere_alvo(&atual, &alvo, false), Ok(()));
    }

    #[test]
    fn alvo_recusa_processo_que_sumiu_ou_trocou_de_dono() {
        let alvo = Alvo::de(&proc(7, "app", "10.0.0.5", 3, None));
        let sumiu = confere_alvo(&[proc(8, "app", "10.0.0.5", 1, None)], &alvo, false).unwrap_err();
        assert!(sumiu.contains("já não existe"), "{sumiu}");
        let outro_user = confere_alvo(&[proc(7, "outra", "10.0.0.5", 1, None)], &alvo, false).unwrap_err();
        assert!(outro_user.contains("outro usuário ou host"), "{outro_user}");
        let outro_host = confere_alvo(&[proc(7, "app", "10.0.0.9", 1, None)], &alvo, false).unwrap_err();
        assert!(outro_host.contains("Nada foi encerrado"), "{outro_host}");
    }

    #[test]
    fn sql_cortado_sem_quebrar_caractere() {
        assert_eq!(corta_sql("  SELECT 1  ", 300), "SELECT 1");
        assert_eq!(corta_sql("SELECT 1234", 6), "SELECT…");
        // caractere de vários bytes no meio do corte não pode partir
        assert_eq!(corta_sql(&"é".repeat(10), 3), "ééé…");
    }

    #[test]
    fn historico_guarda_so_os_ultimos_pontos_e_mantem_lacunas() {
        let mut h = Historico::default();
        h.empurra(None);
        for i in 0..PONTOS {
            h.empurra(Some(i as f64));
        }
        let pontos = h.pontos();
        assert_eq!(pontos.len(), PONTOS);
        // a lacuna inicial saiu; o primeiro ponto agora é o valor 0
        assert_eq!(pontos[0], Some(0.0));
        assert_eq!(pontos[PONTOS - 1], Some((PONTOS - 1) as f64));
    }

    #[test]
    fn alturas_normalizam_pelo_maior_e_respeitam_lacunas() {
        assert_eq!(alturas(&[Some(2.0), None, Some(4.0)]), [Some(0.5), None, Some(1.0)]);
        assert_eq!(alturas(&[Some(0.0), None]), [Some(0.0), None]);
        assert!(alturas(&[]).is_empty());
    }

    #[test]
    fn valor_desconhecido_e_traco_e_nunca_zero() {
        assert_eq!(valor::<u64>(None), "—");
        assert_eq!(valor(Some(0)), "0");
    }

    #[test]
    fn busca_em_variaveis_por_nome_ou_valor() {
        let pares: BTreeMap<String, String> = [
            ("innodb_buffer_pool_size".to_string(), "134217728".to_string()),
            ("version".to_string(), "8.4.0".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(filtra_pares(&pares, "buffer"), [("innodb_buffer_pool_size", "134217728")]);
        assert_eq!(filtra_pares(&pares, "8.4"), [("version", "8.4.0")]);
        assert_eq!(filtra_pares(&pares, "").len(), 2);
    }

    #[test]
    fn arvore_mostra_ramos_tabelas_e_raizes() {
        // 1 trava 2 (na tabela demo.t) e 2 trava 3; 1 também trava 4
        let cadeias = [vec![1, 2, 3], vec![1, 4]];
        let bloqueios = [bl(2, 1, Some("demo.t")), bl(3, 2, None), bl(4, 1, None)];
        let linhas: Vec<String> = arvore(&cadeias, &[], &bloqueios).into_iter().map(|l| l.texto).collect();
        assert_eq!(linhas, ["1", "├─ 2 · demo.t", "│  └─ 3", "└─ 4"]);
    }

    #[test]
    fn arvore_marca_processos_em_ciclo() {
        // 1 e 2 esperam um pelo outro, e 3 espera pelo 2
        let cadeias = [vec![1, 2, 3]];
        let ciclos = [vec![1, 2]];
        let linhas = arvore(&cadeias, &ciclos, &[]);
        assert_eq!(linhas[0].texto, "1  (ciclo)");
        assert!(linhas[0].em_ciclo);
        assert_eq!(linhas[1].texto, "└─ 2  (ciclo)");
        assert!(!linhas[2].em_ciclo);
    }

    #[test]
    fn arvore_sem_cadeias_e_vazia() {
        assert!(arvore(&[], &[], &[]).is_empty());
    }

    #[test]
    fn texto_do_ciclo_fecha_no_primeiro_id() {
        assert_eq!(texto_ciclo(&[2, 5, 3]), "2 → 5 → 3 → 2");
        assert_eq!(texto_ciclo(&[]), "");
    }

    #[test]
    fn trava_do_deadlock_como_texto() {
        let registro = Trava {
            tabela: Some("demo.conta".into()),
            indice: Some("PRIMARY".into()),
            modo: Some("X".into()),
            pagina: None,
            heaps: vec![],
        };
        assert_eq!(texto_trava(&registro), "demo.conta.PRIMARY (X)");
        // trava de tabela não tem índice; o que faltou no texto aparece como traço, sem chute
        let tabela = Trava { indice: None, modo: Some("IX".into()), ..registro.clone() };
        assert_eq!(texto_trava(&tabela), "demo.conta (IX)");
        assert_eq!(texto_trava(&Trava::default()), "—");
        assert_eq!(texto_ligacao(&registro, 2), "espera demo.conta.PRIMARY (X), que está com a transação 2");
    }

    #[test]
    fn sql_do_cartao_numa_linha_cortado_com_reticencias() {
        assert_eq!(sql_numa_linha("SELECT *\n\n  FROM  clientes", 300), "SELECT * FROM clientes");
        assert_eq!(sql_numa_linha("UPDATE t SET a = 1 WHERE id = 1", 12), "UPDATE t SET…");
        assert_eq!(sql_numa_linha("", 10), "");
    }
}
