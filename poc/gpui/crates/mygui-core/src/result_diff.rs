//! Comparação de dois resultados pela chave primária (#37): linhas novas, removidas, iguais e
//! alteradas, com a coluna de cada célula diferente. Trabalha com o texto já formatado (`None` é
//! NULL), como a grade; não executa SQL nem fala com o banco.
//! Chave e valores são comparados como texto exato: sem caixa, sem collation e sem aparar espaços.
//!
//! O resultado guarda só índices. Os valores são lidos de volta dos dois resultados quando precisa
//! (na exportação), então a comparação não copia células.

use std::collections::HashMap;
use std::fmt;

/// Caracteres de cada valor no texto exportado: um `LONGTEXT` não entra inteiro.
const CELULA_MAX: usize = 60;
/// Caracteres antes da primeira diferença que aparecem num valor cortado.
const MARGEM: usize = 10;
/// Limite padrão do texto exportado, em caracteres.
pub const LIMITE_TEXTO: usize = 20_000;

/// Qual resultado: `Antes` é o primeiro, `Depois` o segundo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lado {
    Antes,
    Depois,
}

impl fmt::Display for Lado {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Lado::Antes => "antes",
            Lado::Depois => "depois",
        })
    }
}

/// Um dos resultados: colunas, linhas (cada uma com uma célula por coluna, `None` é NULL) e se a
/// consulta veio truncada pelo limite de linhas.
pub struct Resultado<'a, R> {
    pub colunas: &'a [String],
    pub linhas: &'a [R],
    pub truncado: bool,
}

/// Coluna presente nos dois resultados e a posição dela em cada um. Vale para a chave e para as
/// demais colunas comuns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColunaComum {
    pub nome: String,
    pub antes: usize,
    pub depois: usize,
}

/// Uma diferença de linha. Os índices são posições (a partir de 0) na linha de cada resultado;
/// `celulas` indexa [`Diferenca::colunas_comuns`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinhaDiff {
    Removida {
        antes: usize,
    },
    Nova {
        depois: usize,
    },
    Alterada {
        antes: usize,
        depois: usize,
        celulas: Vec<usize>,
    },
    /// Sem par no outro resultado, que veio truncado: não dá para afirmar remoção nem inclusão.
    /// `lado` é o resultado onde a linha existe.
    Indeterminada {
        lado: Lado,
        indice: usize,
    },
}

/// Resultado da comparação. `linhas` segue a ordem do primeiro resultado e, no fim, as novas na
/// ordem do segundo. `iguais` conta só as linhas sem diferença.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diferenca {
    pub chave: Vec<ColunaComum>,
    pub linhas_antes: usize,
    pub linhas_depois: usize,
    pub iguais: usize,
    pub linhas: Vec<LinhaDiff>,
    pub colunas_comuns: Vec<ColunaComum>,
    pub so_antes: Vec<String>,
    pub so_depois: Vec<String>,
    pub avisos: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ErroDiferenca {
    #[error("informe ao menos uma coluna de chave")]
    ChaveVazia,
    #[error("a coluna de chave `{0}` está repetida na lista de chave")]
    ChaveRepetida(String),
    #[error("a coluna de chave `{coluna}` não existe no resultado {lado}")]
    ChaveAusente { lado: Lado, coluna: String },
    #[error("a coluna de chave `{coluna}` aparece mais de uma vez no resultado {lado}")]
    ChaveAmbigua { lado: Lado, coluna: String },
    #[error("a linha {linha} do resultado {lado} tem {encontrado} células, mas há {esperado} colunas")]
    Largura { lado: Lado, linha: usize, esperado: usize, encontrado: usize },
    #[error("a linha {linha} do resultado {lado} tem NULL na chave `{coluna}`")]
    ChaveNula { lado: Lado, linha: usize, coluna: String },
    #[error("a chave {chave} aparece mais de uma vez no resultado {lado} (linhas {primeira} e {linha})")]
    ChaveDuplicada { lado: Lado, linha: usize, primeira: usize, chave: String },
}

/// Compara os dois resultados pela chave (nomes de colunas, não posições). Erros de chave e de
/// formato são devolvidos antes de comparar qualquer valor.
pub fn comparar<RA, SA, RB, SB>(
    antes: &Resultado<'_, RA>,
    depois: &Resultado<'_, RB>,
    chave: &[String],
) -> Result<Diferenca, ErroDiferenca>
where
    RA: AsRef<[Option<SA>]>,
    SA: AsRef<str>,
    RB: AsRef<[Option<SB>]>,
    SB: AsRef<str>,
{
    let casa = casar_colunas(antes.colunas, depois.colunas, chave)?;
    let chaves_antes = extrair_chaves(Lado::Antes, antes.colunas.len(), antes.linhas, &casa.chave_antes, chave)?;
    let chaves_depois = extrair_chaves(Lado::Depois, depois.colunas.len(), depois.linhas, &casa.chave_depois, chave)?;
    indexar(Lado::Antes, &chaves_antes, chave)?;
    let indice_depois = indexar(Lado::Depois, &chaves_depois, chave)?;

    let mut casadas = vec![false; depois.linhas.len()];
    let mut linhas = Vec::new();
    let mut iguais = 0;

    for (i, (linha_antes, k)) in antes.linhas.iter().zip(&chaves_antes).enumerate() {
        let Some(&j) = indice_depois.get(k.as_slice()) else {
            linhas.push(if depois.truncado {
                LinhaDiff::Indeterminada { lado: Lado::Antes, indice: i }
            } else {
                LinhaDiff::Removida { antes: i }
            });
            continue;
        };
        casadas[j] = true;
        let celulas_antes: &[Option<SA>] = linha_antes.as_ref();
        let celulas_depois: &[Option<SB>] = depois.linhas[j].as_ref();
        let celulas: Vec<usize> = casa
            .comuns
            .iter()
            .enumerate()
            .filter(|(_, coluna)| valor(celulas_antes, coluna.antes) != valor(celulas_depois, coluna.depois))
            .map(|(c, _)| c)
            .collect();
        if celulas.is_empty() {
            iguais += 1;
        } else {
            linhas.push(LinhaDiff::Alterada { antes: i, depois: j, celulas });
        }
    }

    for (j, casada) in casadas.iter().enumerate() {
        if *casada {
            continue;
        }
        linhas.push(if antes.truncado {
            LinhaDiff::Indeterminada { lado: Lado::Depois, indice: j }
        } else {
            LinhaDiff::Nova { depois: j }
        });
    }

    let mut avisos = Vec::new();
    if antes.truncado {
        avisos.push(
            "O resultado antes veio truncado: linhas que só existem no depois não são novas com certeza.".to_string(),
        );
    }
    if depois.truncado {
        avisos.push(
            "O resultado depois veio truncado: linhas que só existem no antes não são removidas com certeza."
                .to_string(),
        );
    }

    let chave_colunas = chave
        .iter()
        .zip(&casa.chave_antes)
        .zip(&casa.chave_depois)
        .map(|((nome, &antes), &depois)| ColunaComum { nome: nome.clone(), antes, depois })
        .collect();

    Ok(Diferenca {
        chave: chave_colunas,
        linhas_antes: antes.linhas.len(),
        linhas_depois: depois.linhas.len(),
        iguais,
        linhas,
        colunas_comuns: casa.comuns,
        so_antes: casa.so_antes,
        so_depois: casa.so_depois,
        avisos,
    })
}

impl Diferenca {
    pub fn removidas(&self) -> usize {
        self.contar(|l| matches!(l, LinhaDiff::Removida { .. }))
    }

    pub fn novas(&self) -> usize {
        self.contar(|l| matches!(l, LinhaDiff::Nova { .. }))
    }

    pub fn alteradas(&self) -> usize {
        self.contar(|l| matches!(l, LinhaDiff::Alterada { .. }))
    }

    pub fn indeterminadas(&self) -> usize {
        self.contar(|l| matches!(l, LinhaDiff::Indeterminada { .. }))
    }

    fn contar(&self, criterio: impl Fn(&LinhaDiff) -> bool) -> usize {
        self.linhas.iter().filter(|l| criterio(l)).count()
    }

    /// Resumo em texto para copiar ou salvar: contagens, avisos, colunas só de um lado e uma linha
    /// por diferença, com `coluna: antes → depois` nas células alteradas. Os valores vêm dos dois
    /// resultados usados em [`comparar`]. Não passa de `limite` caracteres (contados como `char`);
    /// o que não couber vira um aviso no fim.
    pub fn exportar_texto<RA, SA, RB, SB>(
        &self,
        antes: &Resultado<'_, RA>,
        depois: &Resultado<'_, RB>,
        limite: usize,
    ) -> String
    where
        RA: AsRef<[Option<SA>]>,
        SA: AsRef<str>,
        RB: AsRef<[Option<SB>]>,
        SB: AsRef<str>,
    {
        let mut saida = Saida::new(limite, self.linhas.len());
        let corte = self.montar(antes, depois, &mut saida);
        if corte != Corte::Nada {
            saida.texto.push_str(&aviso_corte(&corte, limite));
            saida.texto.push('\n');
        }
        saida.texto.chars().take(limite).collect()
    }

    fn montar<RA, SA, RB, SB>(&self, antes: &Resultado<'_, RA>, depois: &Resultado<'_, RB>, saida: &mut Saida) -> Corte
    where
        RA: AsRef<[Option<SA>]>,
        SA: AsRef<str>,
        RB: AsRef<[Option<SB>]>,
        SB: AsRef<str>,
    {
        for linha in self.cabecalho() {
            if !saida.bloco(&linha) {
                return Corte::Cabecalho;
            }
        }
        for (i, linha) in self.linhas.iter().enumerate() {
            if !saida.bloco(&self.texto_linha(linha, antes, depois)) {
                return Corte::Linhas(self.linhas.len() - i);
            }
        }
        Corte::Nada
    }

    /// Cabeçalho: contagens e avisos vêm antes das listas de colunas, para uma lista longa não
    /// empurrar os avisos para fora do limite.
    fn cabecalho(&self) -> Vec<String> {
        let nomes: Vec<String> = self.chave.iter().map(|c| escapar(&c.nome)).collect();
        let mut linhas = vec![
            format!("Diferença de resultados · chave: {}", nomes.join(", ")),
            format!("Linhas: antes {} · depois {}", self.linhas_antes, self.linhas_depois),
            format!(
                "Iguais: {} · alteradas: {} · removidas: {} · novas: {} · indeterminadas: {}",
                self.iguais,
                self.alteradas(),
                self.removidas(),
                self.novas(),
                self.indeterminadas()
            ),
        ];
        linhas.extend(self.avisos.iter().map(|aviso| format!("Aviso: {aviso}")));
        if !self.so_antes.is_empty() {
            linhas.push(format!("Colunas só no antes: {}", nomes_escapados(&self.so_antes)));
        }
        if !self.so_depois.is_empty() {
            linhas.push(format!("Colunas só no depois: {}", nomes_escapados(&self.so_depois)));
        }
        if self.linhas.is_empty() {
            linhas.push("Nenhuma linha diferente.".to_string());
        }
        linhas
    }

    fn texto_linha<RA, SA, RB, SB>(
        &self,
        linha: &LinhaDiff,
        antes: &Resultado<'_, RA>,
        depois: &Resultado<'_, RB>,
    ) -> String
    where
        RA: AsRef<[Option<SA>]>,
        SA: AsRef<str>,
        RB: AsRef<[Option<SB>]>,
        SB: AsRef<str>,
    {
        match linha {
            LinhaDiff::Removida { antes: i } => {
                format!("- removida: {}", self.chave_texto(Lado::Antes, celulas_de::<RA, SA>(antes.linhas, *i)))
            }
            LinhaDiff::Nova { depois: j } => {
                format!("- nova: {}", self.chave_texto(Lado::Depois, celulas_de::<RB, SB>(depois.linhas, *j)))
            }
            LinhaDiff::Indeterminada { lado: Lado::Antes, indice } => format!(
                "- indeterminada, só no antes: {}",
                self.chave_texto(Lado::Antes, celulas_de::<RA, SA>(antes.linhas, *indice))
            ),
            LinhaDiff::Indeterminada { lado: Lado::Depois, indice } => format!(
                "- indeterminada, só no depois: {}",
                self.chave_texto(Lado::Depois, celulas_de::<RB, SB>(depois.linhas, *indice))
            ),
            LinhaDiff::Alterada { antes: i, depois: j, celulas } => {
                let ca = celulas_de::<RA, SA>(antes.linhas, *i);
                let cd = celulas_de::<RB, SB>(depois.linhas, *j);
                let mut texto = format!("- alterada: {}", self.chave_texto(Lado::Antes, ca));
                for &c in celulas {
                    let Some(coluna) = self.colunas_comuns.get(c) else { continue };
                    let a = ca.and_then(|cs| lido(cs, coluna.antes));
                    let b = cd.and_then(|cs| lido(cs, coluna.depois));
                    // A janela começa perto da primeira diferença, para o trecho mostrar a mudança.
                    let inicio = match (a, b) {
                        (Some(Some(x)), Some(Some(y))) => prefixo_comum(x, y).saturating_sub(MARGEM),
                        _ => 0,
                    };
                    texto.push_str(&format!(
                        "\n    {}: {} → {}",
                        escapar(&coluna.nome),
                        texto_valor(a, inicio),
                        texto_valor(b, inicio)
                    ));
                }
                texto
            }
        }
    }

    /// `id="2", tipo=NULL` a partir das células do resultado de cada lado.
    fn chave_texto<S: AsRef<str>>(&self, lado: Lado, celulas: Option<&[Option<S>]>) -> String {
        self.chave
            .iter()
            .map(|c| {
                let pos = if lado == Lado::Antes { c.antes } else { c.depois };
                format!("{}={}", escapar(&c.nome), texto_valor(celulas.and_then(|cs| lido(cs, pos)), 0))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Por que o texto exportado foi cortado.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Corte {
    Nada,
    Cabecalho,
    Linhas(usize),
}

fn aviso_corte(corte: &Corte, limite: usize) -> String {
    match corte {
        Corte::Nada => String::new(),
        Corte::Cabecalho => format!("… resumo cortado: não coube no limite de {limite} caracteres"),
        Corte::Linhas(n) => format!("… {n} linhas de diferença não couberam no limite de {limite} caracteres"),
    }
}

/// Acumula blocos de texto sem passar do limite, guardando espaço para o aviso final.
struct Saida {
    texto: String,
    usados: usize,
    limite: usize,
    reserva: usize,
}

impl Saida {
    fn new(limite: usize, total: usize) -> Self {
        let maior_aviso = [aviso_corte(&Corte::Cabecalho, limite), aviso_corte(&Corte::Linhas(total), limite)]
            .iter()
            .map(|a| a.chars().count())
            .max()
            .unwrap_or(0);
        Self { texto: String::new(), usados: 0, limite, reserva: maior_aviso + 1 }
    }

    /// Acrescenta um bloco (uma ou mais linhas) se couber; devolve `false` quando não cabe.
    fn bloco(&mut self, bloco: &str) -> bool {
        let tamanho = bloco.chars().count() + 1;
        if self.usados + tamanho + self.reserva > self.limite {
            return false;
        }
        self.texto.push_str(bloco);
        self.texto.push('\n');
        self.usados += tamanho;
        true
    }
}

/// Posições da chave e das colunas comuns, já validadas.
struct Casamento {
    chave_antes: Vec<usize>,
    chave_depois: Vec<usize>,
    comuns: Vec<ColunaComum>,
    so_antes: Vec<String>,
    so_depois: Vec<String>,
}

/// Casa as colunas pelo nome. A chave precisa existir e ser única em cada lado. Fora dela, a
/// ocorrência `k` de um nome casa com a `k`-ésima do outro lado; a sobra fica como "só de um lado".
fn casar_colunas(antes: &[String], depois: &[String], chave: &[String]) -> Result<Casamento, ErroDiferenca> {
    if chave.is_empty() {
        return Err(ErroDiferenca::ChaveVazia);
    }
    for (i, nome) in chave.iter().enumerate() {
        if chave[..i].contains(nome) {
            return Err(ErroDiferenca::ChaveRepetida(nome.clone()));
        }
    }
    let mapa_antes = ocorrencias(antes);
    let mapa_depois = ocorrencias(depois);
    let chave_antes =
        chave.iter().map(|nome| posicao_unica(&mapa_antes, nome, Lado::Antes)).collect::<Result<Vec<_>, _>>()?;
    let chave_depois =
        chave.iter().map(|nome| posicao_unica(&mapa_depois, nome, Lado::Depois)).collect::<Result<Vec<_>, _>>()?;

    let mut comuns = Vec::new();
    let mut so_antes = Vec::new();
    let mut usadas = vec![false; depois.len()];
    let mut vistas: HashMap<&str, usize> = HashMap::new();
    for (i, nome) in antes.iter().enumerate() {
        let contador = vistas.entry(nome.as_str()).or_insert(0);
        let ordem = *contador;
        *contador += 1;
        if chave.contains(nome) {
            continue;
        }
        match mapa_depois.get(nome.as_str()).and_then(|posicoes| posicoes.get(ordem)) {
            Some(&j) => {
                usadas[j] = true;
                comuns.push(ColunaComum { nome: nome.clone(), antes: i, depois: j });
            }
            None => so_antes.push(nome.clone()),
        }
    }
    let so_depois = depois
        .iter()
        .enumerate()
        .filter(|&(j, nome)| !usadas[j] && !chave.contains(nome))
        .map(|(_, nome)| nome.clone())
        .collect();

    Ok(Casamento { chave_antes, chave_depois, comuns, so_antes, so_depois })
}

/// Nome → posições de cada ocorrência (um nome pode aparecer mais de uma vez).
fn ocorrencias(nomes: &[String]) -> HashMap<&str, Vec<usize>> {
    let mut mapa: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, nome) in nomes.iter().enumerate() {
        mapa.entry(nome.as_str()).or_default().push(i);
    }
    mapa
}

fn posicao_unica(mapa: &HashMap<&str, Vec<usize>>, nome: &str, lado: Lado) -> Result<usize, ErroDiferenca> {
    match mapa.get(nome).map(Vec::as_slice) {
        None => Err(ErroDiferenca::ChaveAusente { lado, coluna: nome.to_string() }),
        Some([posicao]) => Ok(*posicao),
        Some(_) => Err(ErroDiferenca::ChaveAmbigua { lado, coluna: nome.to_string() }),
    }
}

type Chaves<'a> = Vec<Vec<Option<&'a str>>>;

/// Valores da chave de cada linha, sem copiar as células. Confere a largura e o NULL na chave.
fn extrair_chaves<'a, R, S>(
    lado: Lado,
    largura: usize,
    linhas: &'a [R],
    posicoes: &[usize],
    chave: &[String],
) -> Result<Chaves<'a>, ErroDiferenca>
where
    R: AsRef<[Option<S>]>,
    S: AsRef<str> + 'a,
{
    let mut saida = Vec::with_capacity(linhas.len());
    for (i, linha) in linhas.iter().enumerate() {
        let celulas: &'a [Option<S>] = linha.as_ref();
        if celulas.len() != largura {
            return Err(ErroDiferenca::Largura { lado, linha: i + 1, esperado: largura, encontrado: celulas.len() });
        }
        let mut valores = Vec::with_capacity(posicoes.len());
        for (&p, nome) in posicoes.iter().zip(chave) {
            match celulas[p].as_ref() {
                Some(v) => valores.push(Some(S::as_ref(v))),
                None => return Err(ErroDiferenca::ChaveNula { lado, linha: i + 1, coluna: nome.clone() }),
            }
        }
        saida.push(valores);
    }
    Ok(saida)
}

/// Mapa chave → posição. Chave repetida num lado torna a comparação ambígua, então é erro.
fn indexar<'k, 'a>(
    lado: Lado,
    chaves: &'k [Vec<Option<&'a str>>],
    chave: &[String],
) -> Result<HashMap<&'k [Option<&'a str>], usize>, ErroDiferenca> {
    let mut mapa = HashMap::with_capacity(chaves.len());
    for (i, k) in chaves.iter().enumerate() {
        if let Some(&primeira) = mapa.get(k.as_slice()) {
            let texto = chave
                .iter()
                .zip(k.iter())
                .map(|(nome, v)| format!("{}={}", escapar(nome), texto_valor(Some(*v), 0)))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ErroDiferenca::ChaveDuplicada { lado, linha: i + 1, primeira: primeira + 1, chave: texto });
        }
        mapa.insert(k.as_slice(), i);
    }
    Ok(mapa)
}

/// Células de uma linha, se ela existe. Os resultados usados na exportação precisam ser os da
/// comparação; uma linha fora do alcance vira `?` no texto, em vez de pânico.
fn celulas_de<R, S>(linhas: &[R], i: usize) -> Option<&[Option<S>]>
where
    R: AsRef<[Option<S>]>,
{
    linhas.get(i).map(|l| l.as_ref())
}

/// Valor da célula para comparação; `None` é NULL. A largura já foi conferida na extração.
fn valor<S: AsRef<str>>(celulas: &[Option<S>], posicao: usize) -> Option<&str> {
    celulas.get(posicao).and_then(|c| c.as_ref()).map(S::as_ref)
}

/// Valor lido para exibir: `None` se a posição não existe; `Some(None)` é NULL.
fn lido<S: AsRef<str>>(celulas: &[Option<S>], posicao: usize) -> Option<Option<&str>> {
    celulas.get(posicao).map(|c| c.as_ref().map(S::as_ref))
}

/// NULL sem aspas; texto entre aspas e escapado. `?` marca célula fora do alcance.
fn texto_valor(v: Option<Option<&str>>, inicio: usize) -> String {
    match v {
        None => "?".to_string(),
        Some(None) => "NULL".to_string(),
        Some(Some(texto)) => format!("\"{}\"", recorte(texto, inicio, CELULA_MAX)),
    }
}

/// Trecho de até `max` caracteres a partir de `inicio`, com `…` onde cortou. Só percorre o
/// necessário, então um valor enorme não é lido inteiro. O trecho é escapado depois do corte.
fn recorte(texto: &str, inicio: usize, max: usize) -> String {
    let comeco = texto.char_indices().nth(inicio).map_or(texto.len(), |(b, _)| b);
    let resto = &texto[comeco..];
    let (corpo, cortado) = match resto.char_indices().nth(max) {
        Some((fim, _)) => (&resto[..fim], true),
        None => (resto, false),
    };
    let mut saida = String::new();
    if comeco > 0 {
        saida.push('…');
    }
    saida.push_str(&escapar(corpo));
    if cortado {
        saida.push('…');
    }
    saida
}

/// Escapa `\`, `"`, TAB, LF e CR, em valores e em nomes de coluna. Assim valores diferentes em bytes
/// saem diferentes no texto (LF e CRLF, por exemplo), as aspas não se confundem com o delimitador e
/// um nome com TAB ou quebra de linha não quebra o formato linha a linha.
fn escapar(trecho: &str) -> String {
    let mut saida = String::with_capacity(trecho.len());
    for c in trecho.chars() {
        match c {
            '\\' => saida.push_str("\\\\"),
            '"' => saida.push_str("\\\""),
            '\t' => saida.push_str("\\t"),
            '\n' => saida.push_str("\\n"),
            '\r' => saida.push_str("\\r"),
            outro => saida.push(outro),
        }
    }
    saida
}

/// Nomes de coluna escapados e separados por vírgula (as listas do cabeçalho).
fn nomes_escapados(nomes: &[String]) -> String {
    nomes.iter().map(|n| escapar(n)).collect::<Vec<_>>().join(", ")
}

/// Quantos caracteres iguais no começo dos dois textos.
fn prefixo_comum(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nomes(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn linha(v: &[Option<&str>]) -> Vec<Option<String>> {
        v.iter().map(|c| c.map(str::to_string)).collect()
    }

    fn res<'a>(colunas: &'a [String], linhas: &'a [Vec<Option<String>>]) -> Resultado<'a, Vec<Option<String>>> {
        Resultado { colunas, linhas, truncado: false }
    }

    fn comparar_vec(
        c_antes: &[String],
        a: &[Vec<Option<String>>],
        c_depois: &[String],
        b: &[Vec<Option<String>>],
        chave: &[&str],
    ) -> Result<Diferenca, ErroDiferenca> {
        comparar(&res(c_antes, a), &res(c_depois, b), &nomes(chave))
    }

    /// Compara e exporta com o limite dado.
    fn texto_vec(
        c_antes: &[String],
        a: &[Vec<Option<String>>],
        c_depois: &[String],
        b: &[Vec<Option<String>>],
        chave: &[&str],
        limite: usize,
    ) -> String {
        let antes = res(c_antes, a);
        let depois = res(c_depois, b);
        let d = comparar(&antes, &depois, &nomes(chave)).unwrap();
        d.exportar_texto(&antes, &depois, limite)
    }

    fn cc(nome: &str, antes: usize, depois: usize) -> ColunaComum {
        ColunaComum { nome: nome.into(), antes, depois }
    }

    #[test]
    fn separa_novas_removidas_iguais_e_alteradas() {
        let c = nomes(&["id", "nome"]);
        let a = vec![linha(&[Some("1"), Some("a")]), linha(&[Some("2"), Some("b")]), linha(&[Some("3"), Some("c")])];
        let b = vec![linha(&[Some("1"), Some("a")]), linha(&[Some("2"), Some("B")]), linha(&[Some("4"), Some("d")])];
        let d = comparar_vec(&c, &a, &c, &b, &["id"]).unwrap();
        assert_eq!(d.iguais, 1);
        assert_eq!(
            d.linhas,
            vec![
                LinhaDiff::Alterada { antes: 1, depois: 1, celulas: vec![0] },
                LinhaDiff::Removida { antes: 2 },
                LinhaDiff::Nova { depois: 2 },
            ]
        );
        assert_eq!(d.chave, vec![cc("id", 0, 0)]);
        assert_eq!(d.colunas_comuns, vec![cc("nome", 1, 1)]);
        assert_eq!((d.removidas(), d.novas(), d.alteradas(), d.indeterminadas()), (1, 1, 1, 0));
        assert!(d.avisos.is_empty());
    }

    #[test]
    fn casa_colunas_pelo_nome_mesmo_em_outra_ordem() {
        let a_c = nomes(&["id", "nome", "extra"]);
        let b_c = nomes(&["nome", "id"]);
        let a = vec![linha(&[Some("1"), Some("a"), Some("x")])];
        let b = vec![linha(&[Some("b"), Some("1")])];
        let d = comparar_vec(&a_c, &a, &b_c, &b, &["id"]).unwrap();
        assert_eq!(d.chave, vec![cc("id", 0, 1)]);
        assert_eq!(d.colunas_comuns, vec![cc("nome", 1, 0)]);
        assert_eq!(d.so_antes, nomes(&["extra"]));
        assert!(d.so_depois.is_empty());
        assert_eq!(d.linhas, vec![LinhaDiff::Alterada { antes: 0, depois: 0, celulas: vec![0] }]);
        let texto = texto_vec(&a_c, &a, &b_c, &b, &["id"], LIMITE_TEXTO);
        assert!(texto.contains("- alterada: id=\"1\"\n    nome: \"a\" → \"b\""));
    }

    #[test]
    fn coluna_so_de_um_lado_nao_gera_linha_diferente() {
        let a_c = nomes(&["id", "nome"]);
        let b_c = nomes(&["id", "nome", "novo"]);
        let a = vec![linha(&[Some("1"), Some("a")])];
        let b = vec![linha(&[Some("1"), Some("a"), Some("z")])];
        let d = comparar_vec(&a_c, &a, &b_c, &b, &["id"]).unwrap();
        assert!(d.linhas.is_empty());
        assert_eq!(d.iguais, 1);
        assert_eq!(d.so_depois, nomes(&["novo"]));
        assert!(d.so_antes.is_empty());
    }

    #[test]
    fn null_e_texto_vazio_sao_diferentes_e_null_igual_a_null_nao() {
        let c = nomes(&["id", "nome"]);
        let a = vec![linha(&[Some("1"), None]), linha(&[Some("2"), None])];
        let b = vec![linha(&[Some("1"), Some("")]), linha(&[Some("2"), None])];
        let d = comparar_vec(&c, &a, &c, &b, &["id"]).unwrap();
        assert_eq!(d.iguais, 1);
        assert_eq!(d.linhas, vec![LinhaDiff::Alterada { antes: 0, depois: 0, celulas: vec![0] }]);
        let texto = texto_vec(&c, &a, &c, &b, &["id"], LIMITE_TEXTO);
        assert!(texto.contains("nome: NULL → \"\""));
    }

    #[test]
    fn chave_composta_casa_pelos_dois_valores() {
        let c = nomes(&["a", "b", "v"]);
        let antes = vec![linha(&[Some("1"), Some("2"), Some("x")]), linha(&[Some("2"), Some("1"), Some("y")])];
        let depois = vec![linha(&[Some("2"), Some("1"), Some("Y")]), linha(&[Some("1"), Some("2"), Some("x")])];
        let d = comparar_vec(&c, &antes, &c, &depois, &["a", "b"]).unwrap();
        assert_eq!(d.iguais, 1);
        assert_eq!(d.chave, vec![cc("a", 0, 0), cc("b", 1, 1)]);
        assert_eq!(d.linhas, vec![LinhaDiff::Alterada { antes: 1, depois: 0, celulas: vec![0] }]);
    }

    #[test]
    fn chave_composta_nao_confunde_valores_com_separadores() {
        let c = nomes(&["a", "b"]);
        let antes = vec![linha(&[Some("a"), Some("bc")])];
        let depois = vec![linha(&[Some("ab"), Some("c")])];
        let d = comparar_vec(&c, &antes, &c, &depois, &["a", "b"]).unwrap();
        assert_eq!((d.iguais, d.removidas(), d.novas()), (0, 1, 1));
    }

    #[test]
    fn chave_com_null_diz_lado_linha_e_coluna() {
        let c = nomes(&["id", "v"]);
        let a = vec![linha(&[Some("1"), Some("x")])];
        let b = vec![linha(&[Some("1"), Some("x")]), linha(&[None, Some("y")])];
        let erro = comparar_vec(&c, &a, &c, &b, &["id"]).unwrap_err();
        assert_eq!(erro, ErroDiferenca::ChaveNula { lado: Lado::Depois, linha: 2, coluna: "id".into() });
        assert_eq!(erro.to_string(), "a linha 2 do resultado depois tem NULL na chave `id`");
    }

    #[test]
    fn chave_repetida_diz_lado_linhas_e_valor() {
        let c = nomes(&["id"]);
        let a = vec![linha(&[Some("1")]), linha(&[Some("5")]), linha(&[Some("5")])];
        let erro = comparar_vec(&c, &a, &c, &[], &["id"]).unwrap_err();
        assert_eq!(
            erro,
            ErroDiferenca::ChaveDuplicada { lado: Lado::Antes, linha: 3, primeira: 2, chave: "id=\"5\"".into() }
        );

        let b = vec![linha(&[Some("7")]), linha(&[Some("7")])];
        let erro = comparar_vec(&c, &[], &c, &b, &["id"]).unwrap_err();
        assert!(matches!(erro, ErroDiferenca::ChaveDuplicada { lado: Lado::Depois, linha: 2, primeira: 1, .. }));
    }

    #[test]
    fn chave_ausente_vazia_ou_repetida_da_erro_claro() {
        let c = nomes(&["id", "v"]);
        let erro = comparar_vec(&c, &[], &c, &[], &["nao_existe"]).unwrap_err();
        assert_eq!(erro, ErroDiferenca::ChaveAusente { lado: Lado::Antes, coluna: "nao_existe".into() });

        let so_antes = nomes(&["id"]);
        let outro = nomes(&["x"]);
        let erro = comparar_vec(&so_antes, &[], &outro, &[], &["id"]).unwrap_err();
        assert_eq!(erro, ErroDiferenca::ChaveAusente { lado: Lado::Depois, coluna: "id".into() });

        let erro = comparar_vec(&c, &[], &c, &[], &[]).unwrap_err();
        assert_eq!(erro, ErroDiferenca::ChaveVazia);

        let erro = comparar_vec(&c, &[], &c, &[], &["id", "id"]).unwrap_err();
        assert_eq!(erro, ErroDiferenca::ChaveRepetida("id".into()));
    }

    #[test]
    fn coluna_de_chave_repetida_no_resultado_e_ambigua() {
        let c = nomes(&["id", "id"]);
        let erro = comparar_vec(&c, &[], &nomes(&["id"]), &[], &["id"]).unwrap_err();
        assert_eq!(erro, ErroDiferenca::ChaveAmbigua { lado: Lado::Antes, coluna: "id".into() });
    }

    #[test]
    fn colunas_repetidas_fora_da_chave_casam_pela_ocorrencia() {
        let a_c = nomes(&["id", "x", "x"]);
        let b_c = nomes(&["id", "x"]);
        let a = vec![linha(&[Some("1"), Some("a"), Some("b")])];
        let b = vec![linha(&[Some("1"), Some("z")])];
        let d = comparar_vec(&a_c, &a, &b_c, &b, &["id"]).unwrap();
        assert_eq!(d.colunas_comuns, vec![cc("x", 1, 1)]);
        assert_eq!(d.so_antes, nomes(&["x"]));
        assert!(d.so_depois.is_empty());
        assert_eq!(d.linhas, vec![LinhaDiff::Alterada { antes: 0, depois: 0, celulas: vec![0] }]);
        let texto = texto_vec(&a_c, &a, &b_c, &b, &["id"], LIMITE_TEXTO);
        assert!(texto.contains("x: \"a\" → \"z\""));
    }

    #[test]
    fn linha_com_largura_errada_nao_causa_panic() {
        let c = nomes(&["id", "v"]);
        let a = vec![linha(&[Some("1")])];
        let erro = comparar_vec(&c, &a, &c, &[], &["id"]).unwrap_err();
        assert_eq!(erro, ErroDiferenca::Largura { lado: Lado::Antes, linha: 1, esperado: 2, encontrado: 1 });
    }

    #[test]
    fn aceita_as_duas_formas_de_linha_da_grade() {
        let c = nomes(&["id", "nome"]);
        let a: Vec<Box<[Option<Box<str>>]>> = vec![vec![Some(Box::<str>::from("1")), None].into_boxed_slice()];
        let b = vec![linha(&[Some("1"), Some("x")])];
        let antes = Resultado { colunas: &c, linhas: &a, truncado: false };
        let d = comparar(&antes, &res(&c, &b), &nomes(&["id"])).unwrap();
        assert_eq!(d.linhas, vec![LinhaDiff::Alterada { antes: 0, depois: 0, celulas: vec![0] }]);
        let texto = d.exportar_texto(&antes, &res(&c, &b), LIMITE_TEXTO);
        assert!(texto.contains("nome: NULL → \"x\""));
    }

    #[test]
    fn cem_mil_linhas_em_ordem_invertida_sem_quadratico() {
        let n = 100_000;
        let c = nomes(&["id", "v"]);
        let a: Vec<Vec<Option<String>>> = (0..n).map(|i| vec![Some(i.to_string()), Some(format!("v{i}"))]).collect();
        let mut b: Vec<Vec<Option<String>>> = (0..n)
            .rev()
            .filter(|i| i % 1000 != 0)
            .map(|i| {
                let v = if i % 7 == 3 { format!("w{i}") } else { format!("v{i}") };
                vec![Some(i.to_string()), Some(v)]
            })
            .collect();
        b.extend((n..n + 50).map(|i| vec![Some(i.to_string()), Some(format!("v{i}"))]));

        let d = comparar_vec(&c, &a, &c, &b, &["id"]).unwrap();
        let removidas = (0..n).filter(|i| i % 1000 == 0).count();
        let alteradas = (0..n).filter(|i| i % 1000 != 0 && i % 7 == 3).count();
        assert_eq!(d.removidas(), removidas);
        assert_eq!(d.alteradas(), alteradas);
        assert_eq!(d.novas(), 50);
        assert_eq!(d.iguais, n - removidas - alteradas);

        let do_antes: Vec<usize> = d
            .linhas
            .iter()
            .filter_map(|l| match l {
                LinhaDiff::Removida { antes } | LinhaDiff::Alterada { antes, .. } => Some(*antes),
                _ => None,
            })
            .collect();
        assert!(do_antes.windows(2).all(|w| w[0] < w[1]));
        let novas: Vec<usize> = d
            .linhas
            .iter()
            .filter_map(|l| match l {
                LinhaDiff::Nova { depois } => Some(*depois),
                _ => None,
            })
            .collect();
        assert_eq!(novas, (b.len() - 50..b.len()).collect::<Vec<_>>());
        assert!(matches!(d.linhas.last(), Some(LinhaDiff::Nova { .. })));
    }

    #[test]
    fn depois_truncado_nao_prova_remocao() {
        let c = nomes(&["id"]);
        let a = vec![linha(&[Some("1")]), linha(&[Some("2")])];
        let b = vec![linha(&[Some("1")])];
        let depois = Resultado { colunas: &c, linhas: &b, truncado: true };
        let d = comparar(&res(&c, &a), &depois, &nomes(&["id"])).unwrap();
        assert_eq!(d.removidas(), 0);
        assert_eq!(d.linhas, vec![LinhaDiff::Indeterminada { lado: Lado::Antes, indice: 1 }]);
        assert_eq!(d.avisos.len(), 1);
        assert!(d.avisos[0].contains("depois veio truncado"));
    }

    #[test]
    fn antes_truncado_nao_prova_inclusao() {
        let c = nomes(&["id"]);
        let a = vec![linha(&[Some("1")])];
        let b = vec![linha(&[Some("1")]), linha(&[Some("2")])];
        let antes = Resultado { colunas: &c, linhas: &a, truncado: true };
        let d = comparar(&antes, &res(&c, &b), &nomes(&["id"])).unwrap();
        assert_eq!(d.novas(), 0);
        assert_eq!(d.linhas, vec![LinhaDiff::Indeterminada { lado: Lado::Depois, indice: 1 }]);
        assert_eq!(d.avisos.len(), 1);
        assert!(d.avisos[0].contains("antes veio truncado"));
    }

    /// Cenário com uma removida, uma nova, uma alterada e uma igual.
    type Tabela = Vec<Vec<Option<String>>>;

    fn cenario() -> (Vec<String>, Tabela, Tabela) {
        let c = nomes(&["id", "nome"]);
        let a = vec![linha(&[Some("1"), Some("a")]), linha(&[Some("2"), Some("b")]), linha(&[Some("3"), Some("c")])];
        let b = vec![linha(&[Some("1"), Some("a")]), linha(&[Some("2"), Some("B")]), linha(&[Some("4"), Some("d")])];
        (c, a, b)
    }

    #[test]
    fn exporta_contagens_e_celula_com_seta() {
        let (c, a, b) = cenario();
        let texto = texto_vec(&c, &a, &c, &b, &["id"], LIMITE_TEXTO);
        assert!(texto.starts_with("Diferença de resultados · chave: id\n"));
        assert!(texto.contains("Iguais: 1 · alteradas: 1 · removidas: 1 · novas: 1 · indeterminadas: 0"));
        assert!(texto.contains("- alterada: id=\"2\"\n    nome: \"b\" → \"B\""));
        assert!(texto.contains("- removida: id=\"3\""));
        assert!(texto.contains("- nova: id=\"4\""));
        assert!(!texto.contains("couberam"));
        assert!(!texto.contains("cortado"));
    }

    #[test]
    fn exporta_aviso_de_truncamento_antes_das_colunas() {
        let a_c = nomes(&["id", "x"]);
        let b_c = nomes(&["id"]);
        let a = vec![linha(&[Some("1"), Some("a")]), linha(&[Some("2"), Some("b")])];
        let b = vec![linha(&[Some("1")])];
        let antes = Resultado { colunas: &a_c, linhas: &a, truncado: false };
        let depois = Resultado { colunas: &b_c, linhas: &b, truncado: true };
        let d = comparar(&antes, &depois, &nomes(&["id"])).unwrap();
        let texto = d.exportar_texto(&antes, &depois, LIMITE_TEXTO);
        let aviso = texto.find("Aviso: O resultado depois veio truncado").expect("aviso no texto");
        let colunas = texto.find("Colunas só no antes").expect("colunas no texto");
        assert!(aviso < colunas);
    }

    #[test]
    fn exporta_null_texto_vazio_e_texto_null_de_formas_distintas() {
        let c = nomes(&["id", "v"]);
        let a = vec![linha(&[Some("1"), None]), linha(&[Some("2"), Some("")]), linha(&[Some("3"), Some("x")])];
        let b = vec![linha(&[Some("1"), Some("NULL")]), linha(&[Some("2"), None]), linha(&[Some("3"), Some("y")])];
        let texto = texto_vec(&c, &a, &c, &b, &["id"], LIMITE_TEXTO);
        assert!(texto.contains("v: NULL → \"NULL\""));
        assert!(texto.contains("v: \"\" → NULL"));
        assert!(texto.contains("v: \"x\" → \"y\""));
    }

    #[test]
    fn lf_e_crlf_saem_diferentes_no_texto() {
        let c = nomes(&["id", "v"]);
        let a = vec![
            linha(&[Some("1"), Some("a\nb")]),
            linha(&[Some("2"), Some("say \"hi\"")]),
            linha(&[Some("3"), Some("a\\b")]),
        ];
        let b = vec![
            linha(&[Some("1"), Some("a\r\nb")]),
            linha(&[Some("2"), Some("say \"ho\"")]),
            linha(&[Some("3"), Some("a\\c")]),
        ];
        let texto = texto_vec(&c, &a, &c, &b, &["id"], LIMITE_TEXTO);
        assert!(texto.contains(r#"v: "a\nb" → "a\r\nb""#), "{texto}");
        assert!(texto.contains(r#"v: "say \"hi\"" → "say \"ho\"""#), "{texto}");
        assert!(texto.contains(r#"v: "a\\b" → "a\\c""#), "{texto}");
    }

    #[test]
    fn exporta_valor_longo_cortado_perto_da_diferenca() {
        let c = nomes(&["id", "v"]);
        let a_longo = format!("{}A{}", "x".repeat(1000), "y".repeat(1000));
        let b_longo = format!("{}B{}", "x".repeat(1000), "y".repeat(1000));
        let a = vec![linha(&[Some("2"), Some(a_longo.as_str())])];
        let b = vec![linha(&[Some("2"), Some(b_longo.as_str())])];
        let texto = texto_vec(&c, &a, &c, &b, &["id"], LIMITE_TEXTO);
        assert!(texto.contains(&format!("…{}A", "x".repeat(10))));
        assert!(texto.contains(&format!("…{}B", "x".repeat(10))));
        assert!(texto.chars().count() < 1000, "valor longo entrou inteiro no texto");
    }

    #[test]
    fn exportacao_respeita_limite_com_acentos_e_emoji() {
        let c = nomes(&["id", "nome"]);
        let a: Vec<Vec<Option<String>>> =
            (0..50).map(|i| vec![Some(i.to_string()), Some("ação 🎉 ".repeat(5))]).collect();
        let b: Vec<Vec<Option<String>>> =
            (0..50).map(|i| vec![Some(i.to_string()), Some("é ç ✅".to_string())]).collect();
        for limite in [0, 1, 10, 50, 200, 1000, LIMITE_TEXTO] {
            let texto = texto_vec(&c, &a, &c, &b, &["id"], limite);
            assert!(texto.chars().count() <= limite, "limite {limite} estourado");
        }
        // Com 400, o cabeçalho cabe e são as linhas que ficam de fora.
        let cortado = texto_vec(&c, &a, &c, &b, &["id"], 400);
        assert!(cortado.contains("linhas de diferença não couberam no limite de 400 caracteres"));
        assert!(!texto_vec(&c, &a, &c, &b, &["id"], LIMITE_TEXTO).contains("não couberam"));
    }

    #[test]
    fn cabecalho_que_nao_cabe_avisa_o_corte() {
        let (c, a, b) = cenario();
        let texto = texto_vec(&c, &a, &c, &b, &["id"], 30);
        assert!(texto.chars().count() <= 30);
        assert!(texto.starts_with("… resumo cortado"), "{texto}");
    }

    #[test]
    fn nome_de_coluna_com_tab_ou_quebra_nao_quebra_o_formato() {
        let a_c = nomes(&["id\tx", "nome\ny", "so\tantes"]);
        let b_c = nomes(&["id\tx", "nome\ny", "so\tdepois"]);
        let a = vec![linha(&[Some("1"), Some("a"), Some("z")]), linha(&[Some("2"), Some("q"), Some("z")])];
        let b = vec![linha(&[Some("1"), Some("b\tc"), Some("z")])];
        let texto = texto_vec(&a_c, &a, &b_c, &b, &["id\tx"], LIMITE_TEXTO);
        assert!(texto.contains("chave: id\\tx\n"), "{texto}");
        assert!(texto.contains("- alterada: id\\tx=\"1\"\n    nome\\ny: \"a\" → \"b\\tc\"\n"), "{texto}");
        assert!(texto.contains("- removida: id\\tx=\"2\"\n"), "{texto}");
        assert!(texto.contains("Colunas só no antes: so\\tantes\n"), "{texto}");
        assert!(texto.contains("Colunas só no depois: so\\tdepois\n"), "{texto}");
        assert!(texto.lines().all(|l| !l.contains('\t') && !l.contains('\r')), "{texto}");
    }
}
