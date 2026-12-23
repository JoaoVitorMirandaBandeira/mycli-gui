//! A lista da comparação: uma linha de tela por lado de cada diferença, com o símbolo do tipo, o
//! lado, a chave e as colunas. Célula que mudou sai com fundo forte e "≠" na frente (o símbolo vale
//! também sem cor). NULL, vazio e o texto "NULL" aparecem de jeitos diferentes. Só as linhas visíveis
//! são montadas: a lista é virtualizada e 100 mil linhas não custam mais que a tela.

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement as _, Styled, TestSupportExt as _, div, px, uniform_list,
};
use mygui_core::result_diff::{Diferenca, Lado, LinhaDiff};
use mygui_db::Row;

use super::regras::Visivel;
use super::{Comparacao, ResultDiffView};
use crate::theme::Palette;

/// Altura de uma linha da lista (uma linha de texto por lado).
pub(super) const ALTURA: f32 = 24.;
const COL_W: f32 = 170.;
const SIMBOLO_W: f32 = 26.;
const LADO_W: f32 = 60.;
/// Caracteres de um valor na tela; o que passa disso sai com "…".
const MAX_TEXTO: usize = 60;
/// Caracteres antes da primeira diferença que entram num valor longo cortado.
const MARGEM: usize = 10;

/// Uma coluna da lista: a chave primeiro, depois as colunas comuns. `antes` e `depois` são as
/// posições em cada resultado; `comum` indexa `Diferenca::colunas_comuns` (as células alteradas).
pub(super) struct Coluna {
    pub nome: String,
    pub chave: bool,
    pub antes: usize,
    pub depois: usize,
    pub comum: Option<usize>,
}

/// As colunas da lista para uma comparação: chave e depois as colunas comuns.
pub(super) fn colunas(d: &Diferenca) -> Vec<Coluna> {
    d.chave
        .iter()
        .map(|c| Coluna { nome: c.nome.clone(), chave: true, antes: c.antes, depois: c.depois, comum: None })
        .chain(d.colunas_comuns.iter().enumerate().map(|(i, c)| Coluna {
            nome: c.nome.clone(),
            chave: false,
            antes: c.antes,
            depois: c.depois,
            comum: Some(i),
        }))
        .collect()
}

/// Uma célula da tela: o texto já pronto, se é NULL e se mudou em relação ao outro lado.
struct Celula {
    texto: String,
    nulo: bool,
    mudou: bool,
}

/// Uma linha de tela: o símbolo do tipo, o lado e uma célula por coluna de [`colunas`].
struct LinhaTela {
    simbolo: &'static str,
    lado: Lado,
    celulas: Vec<Celula>,
}

/// O valor de uma posição da linha: `None` se a linha ou a posição não existe; `Some(None)` é NULL.
fn lido(linha: Option<&Row>, posicao: usize) -> Option<Option<&str>> {
    linha.and_then(|r| r.get(posicao)).map(|c| c.as_deref())
}

/// A linha de tela para uma linha visível da comparação. Uma linha que não existe (não deveria
/// acontecer, a lista sai da própria comparação) vira uma linha com `?`.
fn linha_tela(c: &Comparacao, v: Visivel) -> LinhaTela {
    let Some(linha) = c.diff.linhas.get(v.linha) else {
        return LinhaTela { simbolo: "?", lado: v.lado, celulas: Vec::new() };
    };
    let (simbolo, indice_antes, indice_depois, mudou): (&'static str, Option<usize>, Option<usize>, &[usize]) =
        match linha {
            LinhaDiff::Removida { antes } => ("−", Some(*antes), None, &[]),
            LinhaDiff::Nova { depois } => ("+", None, Some(*depois), &[]),
            LinhaDiff::Alterada { antes, depois, celulas } => ("≠", Some(*antes), Some(*depois), celulas),
            LinhaDiff::Indeterminada { lado: Lado::Antes, indice } => ("?", Some(*indice), None, &[]),
            LinhaDiff::Indeterminada { lado: Lado::Depois, indice } => ("?", None, Some(*indice), &[]),
        };
    let linha_antes = indice_antes.and_then(|i| c.antes.rows.get(i));
    let linha_depois = indice_depois.and_then(|i| c.depois.rows.get(i));
    let celulas = c
        .colunas
        .iter()
        .map(|col| {
            let mudou_aqui = col.comum.is_some_and(|i| mudou.contains(&i));
            // o trecho mostrado começa perto da primeira diferença, senão os dois lados parecem iguais
            let inicio = match (lido(linha_antes, col.antes), lido(linha_depois, col.depois)) {
                (Some(Some(a)), Some(Some(b))) if mudou_aqui => prefixo_comum(a, b).saturating_sub(MARGEM),
                _ => 0,
            };
            let valor = match v.lado {
                Lado::Antes => lido(linha_antes, col.antes),
                Lado::Depois => lido(linha_depois, col.depois),
            };
            celula(valor, mudou_aqui, inicio)
        })
        .collect();
    LinhaTela { simbolo, lado: v.lado, celulas }
}

fn celula(valor: Option<Option<&str>>, mudou: bool, inicio: usize) -> Celula {
    let (texto, nulo) = match valor {
        None => ("?".to_string(), false),
        Some(None) => ("NULL".to_string(), true),
        // vazio e o texto "NULL" ganham aspas: sem elas ficam parecidos com NULL ou com nada
        Some(Some("")) => ("\"\"".to_string(), false),
        Some(Some("NULL")) => ("\"NULL\"".to_string(), false),
        Some(Some(texto)) => (trecho(texto, inicio), false),
    };
    let texto = if mudou { format!("≠ {texto}") } else { texto };
    Celula { texto, nulo, mudou }
}

/// Quantos caracteres iguais no começo dos dois textos.
fn prefixo_comum(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

/// O trecho de um valor para a célula: a partir de `inicio`, até `MAX_TEXTO` caracteres, com quebras
/// e tabulações como símbolos e "…" onde cortou. Só percorre o que mostra, então um `LONGTEXT` não
/// é lido inteiro a cada quadro.
pub(super) fn trecho(texto: &str, inicio: usize) -> String {
    let mut saida: String = texto.chars().skip(inicio).take(MAX_TEXTO + 1).map(simbolo_de_controle).collect();
    if saida.chars().count() > MAX_TEXTO {
        saida = saida.chars().take(MAX_TEXTO).chain(['…']).collect();
    }
    if inicio > 0 {
        saida.insert(0, '…');
    }
    saida
}

fn simbolo_de_controle(c: char) -> char {
    match c {
        '\n' | '\r' => '↵',
        '\t' => '⇥',
        outro => outro,
    }
}

/// Cores que a lista usa, copiadas da paleta para o closure da lista virtualizada.
#[derive(Clone, Copy)]
struct Cores {
    fg: Hsla,
    bg: Hsla,
    bg2: Hsla,
    bg3: Hsla,
    line: Hsla,
    mut_: Hsla,
    ok: Hsla,
    err: Hsla,
    warn: Hsla,
}

impl Cores {
    fn de(p: &Palette) -> Self {
        Cores {
            fg: p.fg,
            bg: p.bg,
            bg2: p.bg2,
            bg3: p.bg3,
            line: p.line,
            mut_: p.mut_,
            ok: p.ok,
            err: p.err,
            warn: p.warn,
        }
    }
}

/// A lista inteira: cabeçalho fixo e as linhas visíveis, com rolagem horizontal quando as colunas
/// não cabem. As linhas são montadas pelo `uniform_list` só para o que aparece.
pub(super) fn lista(
    comparacao: Rc<Comparacao>,
    visiveis: Rc<[Visivel]>,
    p: &Palette,
    cx: &mut Context<ResultDiffView>,
) -> AnyElement {
    let cores = Cores::de(p);
    let mono = Palette::mono(cx);
    let largura = SIMBOLO_W + LADO_W + comparacao.colunas.len() as f32 * COL_W;
    let cabecalho = cabecalho(&comparacao.colunas, cores);
    let itens = visiveis.clone();
    let c = comparacao.clone();
    let linhas = uniform_list(
        "diff-linhas",
        visiveis.len(),
        cx.processor(move |_, range: Range<usize>, _, _| {
            range.map(|i| linha(&c, i, itens[i], cores, &mono).into_any_element()).collect::<Vec<AnyElement>>()
        }),
    )
    .flex_1()
    .min_h_0();
    // ocupa a altura do pai (a moldura de 380 px): sem ela a lista vira zero de altura
    div()
        .id("diff-rolagem")
        .size_full()
        .overflow_x_scroll()
        .child(div().flex().flex_col().h_full().w(px(largura)).child(cabecalho).child(linhas))
        .into_any_element()
}

fn cabecalho(colunas: &[Coluna], cores: Cores) -> impl IntoElement {
    let mut linha = div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(ALTURA))
        .w_full()
        .bg(cores.bg3)
        .border_b_1()
        .border_color(cores.line)
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(12.))
        .child(div().w(px(SIMBOLO_W)).flex_none())
        .child(div().w(px(LADO_W)).flex_none().px(px(6.)).child("lado"));
    for col in colunas {
        let nome = trecho(&col.nome, 0);
        let rotulo = if col.chave { format!("◆ {nome}") } else { nome };
        linha = linha.child(div().w(px(COL_W)).flex_none().px(px(6.)).truncate().child(rotulo));
    }
    linha
}

/// Uma linha de tela (um lado de uma diferença). `i` é a posição na lista, usada no id da linha.
fn linha(c: &Comparacao, i: usize, v: Visivel, cores: Cores, mono: &SharedString) -> impl IntoElement {
    let tela = linha_tela(c, v);
    let simbolo_cor = match tela.simbolo {
        "+" => cores.ok,
        "−" => cores.err,
        "≠" => cores.warn,
        _ => cores.mut_,
    };
    let lado = match tela.lado {
        Lado::Antes => "antes",
        Lado::Depois => "depois",
    };
    let mut linha = div()
        .id(("diff-linha", i))
        .flex()
        .flex_none()
        .items_center()
        .h(px(ALTURA))
        .w_full()
        .bg(cores.bg)
        .border_b_1()
        .border_color(cores.bg2)
        .font_family(mono.clone())
        .text_size(px(12.5))
        .text_color(cores.fg)
        .child(
            div()
                .w(px(SIMBOLO_W))
                .flex_none()
                .text_color(simbolo_cor)
                .font_weight(FontWeight::BOLD)
                .child(tela.simbolo),
        )
        .child(div().w(px(LADO_W)).flex_none().px(px(6.)).text_color(cores.mut_).child(lado));
    for celula in tela.celulas {
        let base = div().w(px(COL_W)).flex_none().px(px(6.)).truncate();
        let base = if celula.mudou {
            base.bg(cores.warn).text_color(cores.bg).font_weight(FontWeight::BOLD)
        } else if celula.nulo {
            base.text_color(cores.mut_).italic()
        } else {
            base
        };
        linha = linha.child(base.child(celula.texto));
    }
    linha.test_support()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_core::result_diff::{Resultado, comparar};

    fn tabela(v: &[&[Option<&str>]]) -> Vec<Row> {
        v.iter().map(|l| l.iter().map(|c| c.map(Into::into)).collect::<Row>()).collect()
    }

    #[test]
    fn null_vazio_e_texto_null_saem_diferentes() {
        assert_eq!(celula(Some(None), false, 0).texto, "NULL");
        assert!(celula(Some(None), false, 0).nulo);
        assert_eq!(celula(Some(Some("")), false, 0).texto, "\"\"");
        assert_eq!(celula(Some(Some("NULL")), false, 0).texto, "\"NULL\"");
        assert!(!celula(Some(Some("NULL")), false, 0).nulo);
        assert_eq!(celula(None, false, 0).texto, "?");
    }

    #[test]
    fn celula_alterada_leva_o_simbolo() {
        let c = celula(Some(Some("x")), true, 0);
        assert_eq!(c.texto, "≠ x");
        assert!(c.mudou);
    }

    #[test]
    fn trecho_corta_e_escapa_controles_com_o_inicio_perto_da_diferenca() {
        assert_eq!(trecho("a\tb\nc", 0), "a⇥b↵c");
        let longo = "x".repeat(200);
        let corte = trecho(&longo, 0);
        assert_eq!(corte.chars().count(), MAX_TEXTO + 1);
        assert!(corte.ends_with('…'));
        let meio = trecho(&format!("{}B", "x".repeat(200)), 150);
        assert!(meio.starts_with('…'), "começa com reticências quando não começa no início");
        assert!(meio.contains('B'));
    }

    #[test]
    fn linha_de_tela_marca_so_as_celulas_que_mudaram() {
        let colunas: Vec<String> = ["id", "nome", "extra"].iter().map(|s| s.to_string()).collect();
        let a = tabela(&[&[Some("1"), Some("ana"), None]]);
        let b = tabela(&[&[Some("1"), Some("ana"), Some("")]]);
        let antes = Resultado { colunas: &colunas, linhas: &a, truncado: false };
        let depois = Resultado { colunas: &colunas, linhas: &b, truncado: false };
        let diff = comparar(&antes, &depois, &["id".to_string()]).unwrap();
        let comparacao = Comparacao {
            contagens: super::super::regras::Contagens::de(&diff),
            colunas: super::colunas(&diff),
            diff,
            antes: std::sync::Arc::new(mygui_db::ResultSet { columns: colunas.clone(), rows: a, ..Default::default() }),
            depois: std::sync::Arc::new(mygui_db::ResultSet {
                columns: colunas.clone(),
                rows: b,
                ..Default::default()
            }),
        };
        let tela = linha_tela(&comparacao, Visivel { linha: 0, lado: Lado::Depois });
        assert_eq!(tela.simbolo, "≠");
        let marcadas: Vec<bool> = tela.celulas.iter().map(|c| c.mudou).collect();
        assert_eq!(marcadas, vec![false, false, true]);
        assert_eq!(tela.celulas[2].texto, "≠ \"\"");
        // NULL do antes contra vazio do depois: a célula muda, e NULL continua sendo NULL
        let antes_tela = linha_tela(&comparacao, Visivel { linha: 0, lado: Lado::Antes });
        assert_eq!(antes_tela.celulas[2].texto, "≠ NULL");
        assert!(antes_tela.celulas[2].nulo);
    }
}
