//! Diferença entre dois bancos (#37): o que existe só de um lado e o que mudou em cada nível,
//! com o antes e o depois de cada atributo. `origem` é o estado desejado; `destino` é o que o
//! script alteraria. Nada aqui fala com o servidor.
use std::collections::{HashMap, HashSet};

use super::model::{Banco, ChaveEstrangeira, Codigo, Coluna, ColunaGerada, Indice, Padrao, Tabela};
use super::normalize::{
    chave_acao, chave_charset, chave_definicao, chave_expressao, chave_extra, chave_nome, chave_padrao, chave_tipo,
};

/// Um atributo que mudou: `antes` é do destino e `depois` da origem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atributo {
    pub nome: &'static str,
    pub antes: String,
    pub depois: String,
    /// Aplicar a mudança perde dados (ou não há como provar que não perde).
    pub destrutivo: bool,
}

/// Mudança de um item. `Criado` existe só na origem; `Removido` só no destino; `Alterado` nos dois.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delta<T, M = Vec<Atributo>> {
    Criado(T),
    /// `destrutivo` quando remover o item apaga dados: tabela e coluna, e view ou rotina, cuja
    /// definição sai do banco.
    Removido {
        item: T,
        destrutivo: bool,
    },
    Alterado {
        antes: T,
        depois: T,
        mudancas: M,
    },
}

/// Quem pode carregar uma mudança perigosa.
pub trait Destrutivel {
    fn destrutivo(&self) -> bool;
}

impl Destrutivel for Vec<Atributo> {
    fn destrutivo(&self) -> bool {
        self.iter().any(|a| a.destrutivo)
    }
}

impl<T, M: Destrutivel> Delta<T, M> {
    pub fn destrutivo(&self) -> bool {
        match self {
            Delta::Criado(_) => false,
            Delta::Removido { destrutivo, .. } => *destrutivo,
            Delta::Alterado { mudancas, .. } => mudancas.destrutivo(),
        }
    }
}

/// Mudanças de uma tabela que existe nos dois lados: atributos da tabela e de cada filho.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MudancaTabela {
    pub atributos: Vec<Atributo>,
    pub colunas: Vec<Delta<Coluna>>,
    pub indices: Vec<Delta<Indice>>,
    pub chaves: Vec<Delta<ChaveEstrangeira>>,
}

impl MudancaTabela {
    fn vazia(&self) -> bool {
        self.atributos.is_empty() && self.colunas.is_empty() && self.indices.is_empty() && self.chaves.is_empty()
    }
}

impl Destrutivel for MudancaTabela {
    fn destrutivo(&self) -> bool {
        self.atributos.destrutivo()
            || self.colunas.iter().any(Delta::destrutivo)
            || self.indices.iter().any(Delta::destrutivo)
            || self.chaves.iter().any(Delta::destrutivo)
    }
}

/// Resultado de `diff`. `avisos` apontam possíveis renomeações, que o diff não adivinha.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diferencas {
    pub tabelas: Vec<Delta<Tabela, MudancaTabela>>,
    pub codigo: Vec<Delta<Codigo>>,
    pub avisos: Vec<String>,
}

impl Diferencas {
    /// Sem nenhuma diferença de tabela ou de código.
    pub fn vazia(&self) -> bool {
        self.tabelas.is_empty() && self.codigo.is_empty()
    }
}

/// Compara `origem` (desejado) com `destino` (atual). Tabelas são pareadas pelo nome exato, pois
/// `Users` e `users` podem coexistir no Linux. Colunas, índices e FKs ignoram a caixa do nome.
pub fn diff(origem: &Banco, destino: &Banco) -> Diferencas {
    let mut origem_por_nome: HashMap<&str, &Tabela> = HashMap::with_capacity(origem.tabelas.len());
    for o in &origem.tabelas {
        origem_por_nome.entry(o.nome.as_str()).or_insert(o);
    }
    let mut destino_por_nome: HashMap<&str, &Tabela> = HashMap::with_capacity(destino.tabelas.len());
    for d in &destino.tabelas {
        destino_por_nome.entry(d.nome.as_str()).or_insert(d);
    }

    let mut mudancas: HashMap<String, MudancaTabela> = HashMap::new();
    for d in &destino.tabelas {
        if let Some(o) = origem_por_nome.get(d.nome.as_str()) {
            mudancas.insert(d.nome.clone(), mudanca_tabela(d, o));
        }
    }
    recriar_chaves(origem, destino, &mut mudancas);

    let mut tabelas = Vec::new();
    for o in &origem.tabelas {
        match destino_por_nome.get(o.nome.as_str()) {
            None => tabelas.push(Delta::Criado(o.clone())),
            Some(d) => {
                if let Some(m) = mudancas.remove(&d.nome).filter(|m| !m.vazia()) {
                    tabelas.push(Delta::Alterado { antes: (*d).clone(), depois: o.clone(), mudancas: m });
                }
            }
        }
    }
    for d in &destino.tabelas {
        if !origem_por_nome.contains_key(d.nome.as_str()) {
            tabelas.push(Delta::Removido { item: d.clone(), destrutivo: true });
        }
    }

    let codigo = deltas(
        &origem.codigo,
        &destino.codigo,
        |c| format!("{}:{}", c.tipo.palavra(), chave_nome(&c.nome)),
        true,
        |d, o| {
            (chave_definicao(&d.definicao) != chave_definicao(&o.definicao)).then(|| {
                vec![Atributo {
                    nome: "definição",
                    antes: d.definicao.clone(),
                    depois: o.definicao.clone(),
                    destrutivo: false,
                }]
            })
        },
    );

    let mut avisos_indices = Vec::new();
    let mut vistos: HashSet<(String, String)> = HashSet::new();
    for t in origem.tabelas.iter().chain(destino.tabelas.iter()) {
        for nome in &t.indices_nao_comparados {
            if vistos.insert((t.nome.clone(), chave_nome(nome))) {
                avisos_indices.push(format!(
                    "O índice `{nome}` da tabela `{}` é invisível ou ignorado em um dos bancos e não foi comparado nos dois.",
                    t.nome
                ));
            }
        }
    }
    let mut dif = Diferencas { tabelas, codigo, avisos: Vec::new() };
    dif.avisos = avisos_indices;
    dif.avisos.extend(avisos(&dif));
    dif
}

/// Mudanças genéricas por nome. Saem `Criado` (só na origem), `Removido` (só no destino) e
/// `Alterado` quando `mudou` devolve atributos. Mantém a ordem da origem e depois a do destino.
fn deltas<T: Clone, M>(
    origem: &[T],
    destino: &[T],
    chave: impl Fn(&T) -> String,
    removido_destrutivo: bool,
    mudou: impl Fn(&T, &T) -> Option<M>,
) -> Vec<Delta<T, M>> {
    let chaves_origem: Vec<String> = origem.iter().map(&chave).collect();
    let chaves_destino: Vec<String> = destino.iter().map(&chave).collect();
    let mut por_chave: HashMap<&str, &T> = HashMap::with_capacity(destino.len());
    for (d, k) in destino.iter().zip(&chaves_destino) {
        por_chave.entry(k.as_str()).or_insert(d);
    }
    let mut presentes_origem: HashSet<&str> = HashSet::with_capacity(origem.len());
    for k in &chaves_origem {
        presentes_origem.insert(k.as_str());
    }
    let mut out = Vec::new();
    for (o, k) in origem.iter().zip(&chaves_origem) {
        match por_chave.get(k.as_str()) {
            None => out.push(Delta::Criado(o.clone())),
            Some(d) => {
                if let Some(m) = mudou(d, o) {
                    out.push(Delta::Alterado { antes: (*d).clone(), depois: o.clone(), mudancas: m });
                }
            }
        }
    }
    for (d, k) in destino.iter().zip(&chaves_destino) {
        if !presentes_origem.contains(k.as_str()) {
            out.push(Delta::Removido { item: d.clone(), destrutivo: removido_destrutivo });
        }
    }
    out
}

/// Acrescenta `texto` a `m` quando o valor muda. Sem mudança, não faz nada.
fn campo(m: &mut Vec<Atributo>, nome: &'static str, antes: String, depois: String, mudou: bool, destrutivo: bool) {
    if mudou {
        m.push(Atributo { nome, antes, depois, destrutivo });
    }
}

fn mudanca_tabela(d: &Tabela, o: &Tabela) -> MudancaTabela {
    let mut atributos = Vec::new();
    campo(
        &mut atributos,
        "engine",
        d.engine.clone(),
        o.engine.clone(),
        !d.engine.eq_ignore_ascii_case(&o.engine),
        false,
    );
    campo(
        &mut atributos,
        "charset",
        d.charset.clone(),
        o.charset.clone(),
        chave_charset(&d.charset) != chave_charset(&o.charset),
        false,
    );
    campo(
        &mut atributos,
        "collation",
        d.collation.clone(),
        o.collation.clone(),
        chave_charset(&d.collation) != chave_charset(&o.collation),
        false,
    );
    campo(
        &mut atributos,
        "comentário",
        d.comentario.clone(),
        o.comentario.clone(),
        d.comentario != o.comentario,
        false,
    );
    let ignorados: HashSet<String> =
        o.indices_nao_comparados.iter().chain(&d.indices_nao_comparados).map(|n| chave_nome(n)).collect();
    let indices_o: Vec<Indice> =
        o.indices.iter().filter(|i| !ignorados.contains(&chave_nome(&i.nome))).cloned().collect();
    let indices_d: Vec<Indice> =
        d.indices.iter().filter(|i| !ignorados.contains(&chave_nome(&i.nome))).cloned().collect();
    let movidas = colunas_movidas(&o.colunas, &d.colunas);
    let mut mudanca = MudancaTabela {
        atributos,
        colunas: deltas(
            &o.colunas,
            &d.colunas,
            |c| chave_nome(&c.nome),
            true,
            |dc, oc| {
                let mut m =
                    mudanca_coluna(&coluna_com_collation(dc, d), &coluna_com_collation(oc, o)).unwrap_or_default();
                if movidas.contains(&chave_nome(&oc.nome)) {
                    m.push(Atributo {
                        nome: "posição",
                        antes: anterior(&d.colunas, &dc.nome),
                        depois: anterior(&o.colunas, &oc.nome),
                        destrutivo: false,
                    });
                }
                (!m.is_empty()).then_some(m)
            },
        ),
        indices: deltas(&indices_o, &indices_d, |i| chave_nome(&i.nome), false, mudanca_indice),
        chaves: deltas(&o.chaves_estrangeiras, &d.chaves_estrangeiras, |f| chave_nome(&f.nome), false, mudanca_chave),
    };
    let conversao = mudanca.colunas.iter().any(|c| {
        matches!(c, Delta::Alterado { mudancas, .. } if mudancas.iter().any(|a| a.nome == "collation" && a.destrutivo))
    });
    for a in &mut mudanca.atributos {
        if matches!(a.nome, "charset" | "collation") {
            a.destrutivo = conversao;
        }
    }
    mudanca
}

/// Coluna textual sem collation explícita herda a da tabela, inclusive ao comparar defaults.
pub(super) fn coluna_com_collation(c: &Coluna, t: &Tabela) -> Coluna {
    let mut c = c.clone();
    let tipo = c.tipo.split(['(', ' ']).next().unwrap_or_default().to_ascii_lowercase();
    if c.collation.is_none()
        && !t.collation.is_empty()
        && matches!(
            tipo.as_str(),
            "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
        )
    {
        c.collation = Some(t.collation.clone());
    }
    c
}

/// Coluna que vem antes de `nome` na tabela, ou `(início)`.
fn anterior(colunas: &[Coluna], nome: &str) -> String {
    let chave = chave_nome(nome);
    match colunas.iter().position(|c| chave_nome(&c.nome) == chave) {
        Some(i) if i > 0 => colunas[i - 1].nome.clone(),
        _ => "(início)".into(),
    }
}

/// Colunas da origem fora da maior sequência crescente de posições no destino, entre as que as
/// duas têm em comum. Só essas mudaram de lugar: criar ou tirar outra coluna não move nenhuma.
pub(crate) fn colunas_movidas(origem: &[Coluna], destino: &[Coluna]) -> HashSet<String> {
    let posicao: HashMap<String, usize> = destino.iter().enumerate().map(|(i, c)| (chave_nome(&c.nome), i)).collect();
    let comuns: Vec<(String, usize)> = origem
        .iter()
        .filter_map(|c| {
            let chave = chave_nome(&c.nome);
            posicao.get(&chave).map(|&p| (chave, p))
        })
        .collect();
    let n = comuns.len();
    let mut tamanho = vec![1usize; n];
    let mut antecessor: Vec<Option<usize>> = vec![None; n];

    // Maior sequência crescente de posições em O(n log n). A árvore guarda, para cada prefixo
    // de posições, o maior tamanho e o menor índice que o alcança, como a busca anterior.
    fn melhor(a: Option<(usize, usize)>, b: Option<(usize, usize)>) -> Option<(usize, usize)> {
        match (a, b) {
            (None, outro) | (outro, None) => outro,
            (Some((la, ia)), Some((lb, ib))) => {
                if lb > la || (lb == la && ib < ia) {
                    Some((lb, ib))
                } else {
                    Some((la, ia))
                }
            }
        }
    }
    let mut arvore: Vec<Option<(usize, usize)>> = vec![None; destino.len() + 1];
    for (i, item) in comuns.iter().enumerate() {
        let pos = item.1;
        let mut consulta = pos;
        let mut melhor_antes = None;
        while consulta > 0 {
            melhor_antes = melhor(melhor_antes, arvore[consulta]);
            consulta -= consulta & consulta.wrapping_neg();
        }
        if let Some((len_antes, j)) = melhor_antes {
            tamanho[i] = len_antes + 1;
            antecessor[i] = Some(j);
        }
        let mut atualizar = pos + 1;
        while atualizar < arvore.len() {
            arvore[atualizar] = melhor(arvore[atualizar], Some((tamanho[i], i)));
            atualizar += atualizar & atualizar.wrapping_neg();
        }
    }

    let mut fixas = HashSet::new();
    let mut maior = 0;
    let mut cursor = None;
    for (i, &t) in tamanho.iter().enumerate() {
        if t >= maior {
            maior = t;
            cursor = Some(i);
        }
    }
    while let Some(i) = cursor {
        fixas.insert(i);
        cursor = antecessor[i];
    }
    comuns.iter().enumerate().filter(|(i, _)| !fixas.contains(i)).map(|(_, (chave, _))| chave.clone()).collect()
}

fn exibe_padrao(padrao: Option<&Padrao>) -> String {
    match padrao {
        None => "sem padrão".into(),
        Some(Padrao::Texto(texto)) => format!("'{}'", texto.replace('\'', "''")),
        Some(Padrao::Expressao(expressao)) => expressao.clone(),
    }
}

/// Família do conjunto de caracteres de uma collation: `utf8mb4_general_ci` → `utf8mb4`.
fn familia_charset(collation: &str) -> String {
    chave_charset(collation).split('_').next().unwrap_or_default().to_string()
}

/// Troca de conjunto de caracteres converte os dados, então é destrutiva; a exceção é
/// utf8mb3 → utf8mb4, que só amplia. Trocar só a collation dentro do mesmo conjunto não mexe nos
/// dados.
pub(crate) fn troca_charset(antes: Option<&str>, depois: Option<&str>) -> bool {
    match (antes, depois) {
        (Some(a), Some(d)) => {
            let (fa, fd) = (familia_charset(a), familia_charset(d));
            fa != fd && !(fa == "utf8mb3" && fd == "utf8mb4")
        }
        _ => false,
    }
}

fn chave_gerada(g: Option<&ColunaGerada>) -> String {
    g.map_or_else(String::new, |g| format!("{}|{}", g.armazenada, chave_expressao(&g.expressao)))
}

fn exibe_gerada(g: Option<&ColunaGerada>) -> String {
    g.map_or_else(String::new, |g| format!("{} ({})", if g.armazenada { "STORED" } else { "VIRTUAL" }, g.expressao))
}

fn sim_nao(valor: bool) -> String {
    (if valor { "sim" } else { "não" }).into()
}

/// Mudança de coluna. Tipo que pode perder valor, `NOT NULL` em coluna que aceitava `NULL` e
/// troca entre gerada/comum ou VIRTUAL/STORED são destrutivos.
pub(crate) fn mudanca_coluna(antes: &Coluna, depois: &Coluna) -> Option<Vec<Atributo>> {
    let mut m = Vec::new();
    campo(
        &mut m,
        "tipo",
        antes.tipo.clone(),
        depois.tipo.clone(),
        chave_tipo(&antes.tipo) != chave_tipo(&depois.tipo),
        estreita(&antes.tipo, &depois.tipo),
    );
    campo(
        &mut m,
        "nulo",
        sim_nao(antes.nulo),
        sim_nao(depois.nulo),
        antes.nulo != depois.nulo,
        antes.nulo && !depois.nulo,
    );
    campo(
        &mut m,
        "padrão",
        exibe_padrao(antes.padrao.as_ref()),
        exibe_padrao(depois.padrao.as_ref()),
        chave_padrao(antes.padrao.as_ref()) != chave_padrao(depois.padrao.as_ref()),
        false,
    );
    campo(
        &mut m,
        "extra",
        antes.extra.clone(),
        depois.extra.clone(),
        chave_extra(&antes.extra) != chave_extra(&depois.extra),
        false,
    );
    campo(
        &mut m,
        "comentário",
        antes.comentario.clone(),
        depois.comentario.clone(),
        antes.comentario != depois.comentario,
        false,
    );
    campo(
        &mut m,
        "collation",
        antes.collation.clone().unwrap_or_default(),
        depois.collation.clone().unwrap_or_default(),
        antes.collation.as_deref().map(chave_charset) != depois.collation.as_deref().map(chave_charset),
        troca_charset(antes.collation.as_deref(), depois.collation.as_deref()),
    );
    // MODIFY não converte VIRTUAL↔STORED nem gerada↔comum: isso é DROP + ADD, por isso destrutivo.
    let recria = antes.gerada.is_some() != depois.gerada.is_some()
        || antes.gerada.as_ref().zip(depois.gerada.as_ref()).is_some_and(|(a, d)| a.armazenada != d.armazenada);
    campo(
        &mut m,
        "expressão gerada",
        exibe_gerada(antes.gerada.as_ref()),
        exibe_gerada(depois.gerada.as_ref()),
        chave_gerada(antes.gerada.as_ref()) != chave_gerada(depois.gerada.as_ref()),
        recria,
    );
    (!m.is_empty()).then_some(m)
}

fn colunas_do_indice(i: &Indice) -> String {
    i.colunas
        .iter()
        .map(|c| {
            let prefixo = c.prefixo.map_or_else(String::new, |p| format!("({p})"));
            let ordem = if c.desc { " DESC" } else { "" };
            format!("{}{prefixo}{ordem}", c.nome)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn chave_colunas_indice(i: &Indice) -> String {
    i.colunas
        .iter()
        .map(|c| format!("{}/{:?}/{}", chave_nome(&c.nome), c.prefixo, c.desc))
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn mudanca_indice(antes: &Indice, depois: &Indice) -> Option<Vec<Atributo>> {
    let mut m = Vec::new();
    campo(&mut m, "único", sim_nao(antes.unico), sim_nao(depois.unico), antes.unico != depois.unico, false);
    campo(
        &mut m,
        "tipo do índice",
        antes.tipo.clone(),
        depois.tipo.clone(),
        !antes.tipo.eq_ignore_ascii_case(&depois.tipo),
        false,
    );
    campo(
        &mut m,
        "colunas",
        colunas_do_indice(antes),
        colunas_do_indice(depois),
        chave_colunas_indice(antes) != chave_colunas_indice(depois),
        false,
    );
    (!m.is_empty()).then_some(m)
}

fn colunas_da_chave(colunas: &[String]) -> String {
    colunas.iter().map(|c| chave_nome(c)).collect::<Vec<_>>().join(",")
}

pub(crate) fn mudanca_chave(antes: &ChaveEstrangeira, depois: &ChaveEstrangeira) -> Option<Vec<Atributo>> {
    let mut m = Vec::new();
    campo(
        &mut m,
        "colunas",
        antes.colunas.join(", "),
        depois.colunas.join(", "),
        colunas_da_chave(&antes.colunas) != colunas_da_chave(&depois.colunas),
        false,
    );
    campo(
        &mut m,
        "tabela referenciada",
        antes.tabela_ref.clone(),
        depois.tabela_ref.clone(),
        antes.tabela_ref != depois.tabela_ref,
        false,
    );
    campo(
        &mut m,
        "colunas referenciadas",
        antes.colunas_ref.join(", "),
        depois.colunas_ref.join(", "),
        colunas_da_chave(&antes.colunas_ref) != colunas_da_chave(&depois.colunas_ref),
        false,
    );
    campo(
        &mut m,
        "ON DELETE",
        antes.on_delete.clone(),
        depois.on_delete.clone(),
        chave_acao(&antes.on_delete) != chave_acao(&depois.on_delete),
        false,
    );
    campo(
        &mut m,
        "ON UPDATE",
        antes.on_update.clone(),
        depois.on_update.clone(),
        chave_acao(&antes.on_update) != chave_acao(&depois.on_update),
        false,
    );
    (!m.is_empty()).then_some(m)
}

/// Uma FK que não mudou, mas cujo suporte mudou, precisa ser solta e criada de novo: a coluna
/// dela ou a coluna referenciada foi alterada, ou o índice que a sustenta saiu ou mudou.
/// Vale para FK de tabela alterada e para FK de tabela intacta que aponta para uma tabela alterada.
fn recriar_chaves(origem: &Banco, destino: &Banco, mudancas: &mut HashMap<String, MudancaTabela>) {
    // Por tabela: colunas que saem ou mudam, e colunas dos índices que saem ou mudam (do destino).
    let mut mexidas: HashMap<String, (Vec<String>, Vec<Vec<String>>)> = HashMap::new();
    for d in &destino.tabelas {
        let Some(m) = mudancas.get(&d.nome) else { continue };
        let mut colunas = Vec::new();
        for c in &m.colunas {
            match c {
                Delta::Removido { item, .. } => colunas.push(chave_nome(&item.nome)),
                Delta::Alterado { antes, .. } => colunas.push(chave_nome(&antes.nome)),
                Delta::Criado(_) => {}
            }
        }
        let mut indices = Vec::new();
        for i in &m.indices {
            let antigo = match i {
                Delta::Removido { item, .. } => Some(item),
                Delta::Alterado { antes, .. } => Some(antes),
                Delta::Criado(_) => None,
            };
            if let Some(antigo) = antigo {
                indices.push(antigo.colunas.iter().map(|c| chave_nome(&c.nome)).collect());
            }
        }
        mexidas.insert(d.nome.clone(), (colunas, indices));
    }

    let mut origem_por_nome: HashMap<&str, &Tabela> = HashMap::with_capacity(origem.tabelas.len());
    for o in &origem.tabelas {
        origem_por_nome.entry(o.nome.as_str()).or_insert(o);
    }

    let mut pendentes: Vec<(String, Delta<ChaveEstrangeira>)> = Vec::new();
    for d in &destino.tabelas {
        let chave = d.nome.as_str();
        let Some(m) = mudancas.get(chave) else { continue };
        let Some(o) = origem_por_nome.get(chave) else { continue };
        let mut tratadas: HashSet<String> = HashSet::new();
        for c in &m.chaves {
            match c {
                Delta::Removido { item, .. } => {
                    tratadas.insert(chave_nome(&item.nome));
                }
                Delta::Alterado { antes, .. } => {
                    tratadas.insert(chave_nome(&antes.nome));
                }
                Delta::Criado(_) => {}
            }
        }
        let mut fks_origem: HashMap<String, &ChaveEstrangeira> = HashMap::with_capacity(o.chaves_estrangeiras.len());
        for f in &o.chaves_estrangeiras {
            fks_origem.entry(chave_nome(&f.nome)).or_insert(f);
        }
        for fk_antiga in &d.chaves_estrangeiras {
            let nome_fk = chave_nome(&fk_antiga.nome);
            if tratadas.contains(&nome_fk) {
                continue;
            }
            let Some(fk_nova) = fks_origem.get(&nome_fk) else { continue };
            let ref_chave = fk_antiga.tabela_ref.as_str();
            let (cols_local, idx_local): (&[String], &[Vec<String>]) =
                mexidas.get(chave).map_or((&[], &[]), |(c, i)| (c.as_slice(), i.as_slice()));
            let (cols_ref, idx_ref): (&[String], &[Vec<String>]) =
                mexidas.get(ref_chave).map_or((&[], &[]), |(c, i)| (c.as_slice(), i.as_slice()));
            let fk_cols: Vec<String> = fk_antiga.colunas.iter().map(|c| chave_nome(c)).collect();
            let fk_refs: Vec<String> = fk_antiga.colunas_ref.iter().map(|c| chave_nome(c)).collect();
            let sustenta = |indices: &[Vec<String>], cols: &[String]| {
                indices.iter().any(|ic| ic.len() >= cols.len() && ic[..cols.len()] == *cols)
            };
            let precisa = fk_cols.iter().any(|c| cols_local.contains(c))
                || fk_refs.iter().any(|c| cols_ref.contains(c))
                || sustenta(idx_local, &fk_cols)
                || (mudancas.contains_key(ref_chave) && sustenta(idx_ref, &fk_refs));
            if precisa {
                pendentes.push((
                    d.nome.clone(),
                    Delta::Alterado {
                        antes: fk_antiga.clone(),
                        depois: (*fk_nova).clone(),
                        mudancas: vec![Atributo {
                            nome: "recriada",
                            antes: String::new(),
                            depois: "coluna ou índice de apoio alterado".into(),
                            destrutivo: false,
                        }],
                    },
                ));
            }
        }
    }
    for (tabela, fk) in pendentes {
        if let Some(m) = mudancas.get_mut(&tabela) {
            m.chaves.push(fk);
        }
    }
}

/// Chave dos atributos de uma coluna que `mudanca_coluna` compara (o nome não entra).
fn assinatura_coluna(c: &Coluna) -> String {
    let collation = c.collation.as_deref().map(|s| format!("s:{}", chave_charset(s))).unwrap_or_default();
    format!(
        "{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}",
        chave_tipo(&c.tipo),
        c.nulo,
        chave_padrao(c.padrao.as_ref()),
        chave_extra(&c.extra),
        c.comentario,
        collation,
        chave_gerada(c.gerada.as_ref()),
    )
}

/// Chave dos atributos de uma tabela que `mudanca_tabela(...).vazia()` compara, sem o nome e sem
/// índices (o filtro de índices ignorados usa a união dos dois lados e é conferido no par).
fn assinatura_tabela(t: &Tabela) -> String {
    let mut s = String::new();
    s.push_str(&t.engine.to_ascii_lowercase());
    s.push('\x1e');
    s.push_str(&chave_charset(&t.charset));
    s.push('\x1e');
    s.push_str(&chave_charset(&t.collation));
    s.push('\x1e');
    s.push_str(&t.comentario);
    s.push('\x1f');
    for c in &t.colunas {
        s.push_str(&chave_nome(&c.nome));
        s.push('=');
        s.push_str(&assinatura_coluna(&coluna_com_collation(c, t)));
        s.push('\x1e');
    }
    s.push('\x1f');
    let mut chaves: Vec<String> = t
        .chaves_estrangeiras
        .iter()
        .map(|f| {
            format!(
                "{}\x1d{}\x1d{}\x1d{}\x1d{}\x1d{}",
                chave_nome(&f.nome),
                colunas_da_chave(&f.colunas),
                f.tabela_ref,
                colunas_da_chave(&f.colunas_ref),
                chave_acao(&f.on_delete),
                chave_acao(&f.on_update),
            )
        })
        .collect();
    chaves.sort();
    s.push_str(&chaves.join("\x1e"));
    s
}

/// Avisos de possível renomeação: um item removido e outro criado, iguais salvo o nome. O diff
/// trata como remover + criar, então a remoção pode perder dados.
fn avisos(dif: &Diferencas) -> Vec<String> {
    let mut out = Vec::new();
    let removidas: Vec<&Tabela> = dif
        .tabelas
        .iter()
        .filter_map(|t| match t {
            Delta::Removido { item, .. } => Some(item),
            _ => None,
        })
        .collect();
    let criadas: Vec<&Tabela> = dif
        .tabelas
        .iter()
        .filter_map(|t| match t {
            Delta::Criado(item) => Some(item),
            _ => None,
        })
        .collect();
    let mut criadas_por_assinatura: HashMap<String, Vec<&Tabela>> = HashMap::with_capacity(criadas.len());
    for c in &criadas {
        criadas_por_assinatura.entry(assinatura_tabela(c)).or_default().push(*c);
    }
    for r in &removidas {
        let Some(candidatas) = criadas_por_assinatura.get(&assinatura_tabela(r)) else { continue };
        for c in candidatas {
            // `mudanca_tabela` não usa o nome da tabela: comparar sem clonar a removida.
            if mudanca_tabela(r, c).vazia() {
                out.push(format!(
                    "a tabela `{}` pode ser a tabela `{}` renomeada: o diff a trata como remover + criar",
                    r.nome, c.nome
                ));
            }
        }
    }
    for t in &dif.tabelas {
        let Delta::Alterado { depois, mudancas, .. } = t else { continue };
        let removidas: Vec<&Coluna> = mudancas
            .colunas
            .iter()
            .filter_map(|c| match c {
                Delta::Removido { item, .. } => Some(item),
                _ => None,
            })
            .collect();
        let mut removidas_por_assinatura: HashMap<String, Vec<&Coluna>> = HashMap::with_capacity(removidas.len());
        for r in &removidas {
            removidas_por_assinatura.entry(assinatura_coluna(r)).or_default().push(*r);
        }
        for c in mudancas.colunas.iter().filter_map(|c| match c {
            Delta::Criado(item) => Some(item),
            _ => None,
        }) {
            let Some(candidatas) = removidas_por_assinatura.get(&assinatura_coluna(c)) else { continue };
            for r in candidatas {
                // `mudanca_coluna` não usa o nome da coluna: comparar sem clonar a removida.
                if mudanca_coluna(r, c).is_none() {
                    out.push(format!(
                        "na tabela `{}`, a coluna `{}` pode ser a coluna `{}` renomeada: o diff a trata como remover + criar",
                        depois.nome, r.nome, c.nome
                    ));
                }
            }
        }
    }
    out
}

/// `true` quando `depois` pode não guardar todos os valores de `antes`. É `false` só quando dá
/// para provar a ampliação: inteiro com faixa contida, texto ou binário com tamanho maior ou
/// igual, decimal com mais casas e mais dígitos inteiros, float para double, enum/set com os
/// valores antigos, e mesmo tipo com argumentos iguais ou maiores (`datetime(3)` → `datetime(6)`).
/// Tipo de outra família é destrutivo.
pub fn estreita(antes: &str, depois: &str) -> bool {
    let (a, d) = (Tipo::de(antes), Tipo::de(depois));
    if a.base == d.base && a.args == d.args && a.sem_sinal == d.sem_sinal && a.valores == d.valores {
        return false;
    }
    if let (Some((min_a, max_a)), Some((min_d, max_d))) = (faixa_inteira(&a), faixa_inteira(&d)) {
        return !(min_d <= min_a && max_a <= max_d);
    }
    if let (Some(ma), Some(md)) = (medida_texto(&a), medida_texto(&d)) {
        // Qualquer texto que vira char perde os espaços do fim; qualquer binário que vira binary
        // ganha zeros de preenchimento.
        if (d.base == "char" && a.base != "char") || (d.base == "binary" && a.base != "binary") {
            return true;
        }
        // binary(n) → binary(m) com tamanho diferente muda o valor pelo mesmo motivo.
        if a.base == "binary" && d.base == "binary" {
            return !(cabe(ma, md) && cabe(md, ma));
        }
        return !cabe(ma, md);
    }
    let decimal = is_decimal(&a.base) && is_decimal(&d.base);
    let flutuante = rank_float(&a.base).is_some() && rank_float(&d.base).is_some();
    if decimal || flutuante {
        // unsigned → signed perde a faixa positiva; signed → unsigned perde os negativos
        if !a.sem_sinal && d.sem_sinal {
            return true;
        }
        if let (Some(ra), Some(rd)) = (rank_float(&a.base), rank_float(&d.base))
            && rd < ra
        {
            return true;
        }
        return match (casas(&a), casas(&d)) {
            (Some((p_a, s_a)), Some((p_d, s_d))) => s_d < s_a || (p_d - s_d) < (p_a - s_a),
            // float sem `(M,D)` tem a precisão cheia; passar a ter `(M,D)` arredonda os valores
            (None, Some(_)) => true,
            _ => false,
        };
    }
    if (a.base == "enum" || a.base == "set") && a.base == d.base {
        return a.valores.iter().any(|v| !d.valores.contains(v));
    }
    if a.base == d.base {
        let n = a.args.len().max(d.args.len());
        return (0..n).any(|i| d.args.get(i).copied().unwrap_or(0) < a.args.get(i).copied().unwrap_or(0));
    }
    true
}

/// Tipo lido em partes: base, argumentos numéricos, `unsigned` e valores de `enum`/`set`.
struct Tipo {
    base: String,
    args: Vec<u64>,
    sem_sinal: bool,
    valores: Vec<String>,
}

impl Tipo {
    fn de(tipo: &str) -> Tipo {
        let limpo = tipo.trim();
        let minusculo = limpo.to_ascii_lowercase();
        let fim = minusculo.find(|c: char| c == '(' || c.is_whitespace()).unwrap_or(minusculo.len());
        let base = minusculo[..fim].to_string();
        let mut args = Vec::new();
        let mut valores = Vec::new();
        if let Some(depois_do_parentese) = limpo[fim..].trim_start().strip_prefix('(') {
            if base == "enum" || base == "set" {
                valores = valores_enum(depois_do_parentese);
            } else {
                let dentro = depois_do_parentese.split(')').next().unwrap_or("");
                args = dentro.split(',').filter_map(|p| p.trim().parse().ok()).collect();
            }
        }
        Tipo { base, args, sem_sinal: minusculo.split_whitespace().any(|p| p == "unsigned"), valores }
    }
}

/// Valores de `enum(...)` e `set(...)`, a partir do texto depois do `(`. Vírgula e `)` dentro de
/// aspas fazem parte do valor; `''` dentro de aspas é uma aspa.
fn valores_enum(texto: &str) -> Vec<String> {
    let mut valores = Vec::new();
    let mut atual = String::new();
    let mut aspas = false;
    let mut chars = texto.chars().peekable();
    while let Some(c) = chars.next() {
        match (aspas, c) {
            (false, ')') => break,
            (false, ',') => valores.push(std::mem::take(&mut atual)),
            (false, '\'') => aspas = true,
            (true, '\'') => {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    atual.push('\'');
                } else {
                    aspas = false;
                }
            }
            (true, outro) => atual.push(outro),
            (false, outro) if !outro.is_whitespace() => atual.push(outro),
            (false, _) => {}
        }
    }
    valores.push(atual);
    valores
}

/// Casas e dígitos inteiros de um decimal ou de um float com `(M,D)`: `(precisão, escala)`.
fn casas(t: &Tipo) -> Option<(i64, i64)> {
    if is_decimal(&t.base) {
        let p = t.args.first().copied().unwrap_or(10);
        let s = t.args.get(1).copied().unwrap_or(0);
        return Some((p as i64, s as i64));
    }
    match t.args.as_slice() {
        [p, s] if rank_float(&t.base).is_some() => Some((*p as i64, *s as i64)),
        _ => None,
    }
}

/// Faixa de valores do inteiro: `(mínimo, máximo)`.
fn faixa_inteira(t: &Tipo) -> Option<(i128, i128)> {
    let bits: u32 = match t.base.as_str() {
        "tinyint" => 8,
        "smallint" => 16,
        "mediumint" => 24,
        "int" | "integer" => 32,
        "bigint" => 64,
        _ => return None,
    };
    Some(if t.sem_sinal { (0, (1i128 << bits) - 1) } else { (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1) })
}

/// Tamanho de um tipo de texto ou binário. Caracteres (`varchar(n)`) e bytes (`TEXT`, `BLOB`,
/// `BINARY`) são medidas diferentes.
#[derive(Clone, Copy)]
enum Medida {
    Caracteres(u64),
    BytesTexto(u64),
    BytesBinario(u64),
}

fn medida_texto(t: &Tipo) -> Option<Medida> {
    let n = t.args.first().copied().unwrap_or(1);
    match t.base.as_str() {
        "char" | "varchar" => Some(Medida::Caracteres(n)),
        "binary" | "varbinary" => Some(Medida::BytesBinario(n)),
        "tinytext" => Some(Medida::BytesTexto(255)),
        "text" => Some(Medida::BytesTexto(65_535)),
        "mediumtext" => Some(Medida::BytesTexto(16_777_215)),
        "longtext" => Some(Medida::BytesTexto(4_294_967_295)),
        "tinyblob" => Some(Medida::BytesBinario(255)),
        "blob" => Some(Medida::BytesBinario(65_535)),
        "mediumblob" => Some(Medida::BytesBinario(16_777_215)),
        "longblob" => Some(Medida::BytesBinario(4_294_967_295)),
        _ => None,
    }
}

/// Tudo que `a` guarda cabe em `d`? Pior caso: 4 bytes por caractere (utf8mb4), e um texto de
/// L bytes tem no máximo L caracteres. Texto e binário não se convertem sem perda.
fn cabe(a: Medida, d: Medida) -> bool {
    match (a, d) {
        (Medida::Caracteres(n), Medida::Caracteres(m)) => m >= n,
        (Medida::Caracteres(n), Medida::BytesTexto(l)) => 4 * n <= l,
        (Medida::BytesTexto(l), Medida::Caracteres(m)) => m >= l,
        (Medida::BytesTexto(l1), Medida::BytesTexto(l2)) => l2 >= l1,
        (Medida::BytesBinario(n), Medida::BytesBinario(m)) => m >= n,
        _ => false,
    }
}

fn is_decimal(base: &str) -> bool {
    matches!(base, "decimal" | "numeric" | "dec" | "fixed")
}

fn rank_float(base: &str) -> Option<u8> {
    match base {
        "float" => Some(1),
        "double" | "real" => Some(2),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::TipoCodigo;
    use super::super::model::testes::{chave, coluna, indice, tabela};
    use super::*;

    fn banco(tabelas: Vec<Tabela>) -> Banco {
        Banco { tabelas, codigo: vec![] }
    }

    #[test]
    fn ampliacoes_seguras_nao_sao_destrutivas() {
        for (antes, depois) in [
            ("tinyint", "int"),
            ("int(11)", "bigint"),
            ("int unsigned", "bigint"),
            ("int(11)", "int(4)"),
            ("varchar(40)", "varchar(80)"),
            ("char(10)", "varchar(10)"),
            ("varchar(80)", "text"),
            ("decimal(8,2)", "decimal(10,2)"),
            ("float", "double"),
            ("enum('a')", "enum('a','b')"),
            ("enum('x,y','z')", "enum('x,y','z','w')"),
            ("varchar(255)", "text"),
            ("decimal(10,2)", "decimal(12,2)"),
            ("float(5,2)", "float(7,4)"),
            ("datetime", "datetime(3)"),
            ("datetime(3)", "datetime(6)"),
            ("json", "json"),
        ] {
            assert!(!estreita(antes, depois), "{antes} -> {depois}");
        }
    }

    #[test]
    fn encolhimentos_sao_destrutivos() {
        for (antes, depois) in [
            ("int(11)", "tinyint(1)"),
            ("int", "int unsigned"),
            ("int unsigned", "int"),
            ("bigint", "int"),
            ("varchar(80)", "varchar(40)"),
            ("text", "varchar(80)"),
            ("decimal(10,2)", "decimal(8,2)"),
            ("decimal(10,2)", "decimal(10,1)"),
            ("double", "float"),
            ("enum('a','b')", "enum('a')"),
            ("datetime(6)", "datetime(3)"),
            ("varchar(10)", "blob"),
            ("varchar(10)", "int"),
            ("date", "datetime"),
            ("float(7,4)", "float(5,2)"),
            ("decimal(10,2)", "decimal(10,2) unsigned"),
            ("varchar(255)", "tinytext"),
            ("varchar(80)", "tinytext"),
            ("enum('a)','b')", "enum('a)')"),
            ("set('a,b','c')", "set('a,b')"),
            ("char(10)", "binary(10)"),
            ("float", "float(5,2)"),
            ("varchar(10)", "char(10)"),
            ("varchar(10)", "char(20)"),
            ("binary(10)", "binary(20)"),
            ("binary(20)", "binary(10)"),
            ("varbinary(10)", "binary(10)"),
            ("tinytext", "char(255)"),
            ("tinyblob", "binary(255)"),
        ] {
            assert!(estreita(antes, depois), "{antes} -> {depois}");
        }
    }

    #[test]
    fn ampliacoes_de_texto_binario_e_float_sem_perda() {
        for (antes, depois) in [
            ("float(5,2)", "float"),
            ("binary(10)", "varbinary(10)"),
            ("char(10)", "varchar(10)"),
            ("binary(10)", "binary(10)"),
            ("binary", "binary(1)"),
        ] {
            assert!(!estreita(antes, depois), "{antes} -> {depois}");
        }
    }

    #[test]
    fn diff_de_bancos_iguais_e_vazio() {
        let b = banco(vec![tabela("clientes", vec![coluna("id", "int(10) unsigned")])]);
        let d = diff(&b, &b);
        assert!(d.vazia());
        assert!(d.avisos.is_empty());
    }

    #[test]
    fn apresentacao_diferente_nao_conta() {
        let mut origem = tabela("clientes", vec![coluna("id", "int"), coluna("nome", "varchar(80)")]);
        origem.charset = "utf8mb3".into();
        origem.collation = "utf8mb3_general_ci".into();
        origem.colunas[1].collation = Some("utf8mb3_general_ci".into());
        let mut destino = tabela("clientes", vec![coluna("id", "int(11)"), coluna("nome", "varchar(80)")]);
        destino.charset = "utf8".into();
        destino.collation = "utf8_general_ci".into();
        destino.colunas[1].collation = Some("utf8_general_ci".into());
        destino.colunas[0].padrao = Some(Padrao::Expressao("current_timestamp()".into()));
        origem.colunas[0].padrao = Some(Padrao::Expressao("CURRENT_TIMESTAMP".into()));
        destino.colunas[0].extra = "DEFAULT_GENERATED".into();
        assert!(diff(&banco(vec![origem]), &banco(vec![destino])).vazia());
    }

    #[test]
    fn padrao_do_mariadb_igual_ao_texto_do_mysql() {
        let mut origem = tabela("t", vec![coluna("s", "varchar(10)")]);
        origem.colunas[0].padrao = Some(Padrao::Texto("abc".into()));
        let mut destino = tabela("t", vec![coluna("s", "varchar(10)")]);
        destino.colunas[0].padrao = Padrao::do_servidor(Some("'abc'"), "", "varchar(80)", true);
        assert!(diff(&banco(vec![origem]), &banco(vec![destino])).vazia());
    }

    #[test]
    fn criadas_removidas_e_alteradas_com_antes_e_depois() {
        let origem = banco(vec![
            tabela("nova", vec![coluna("id", "int")]),
            tabela("igual", vec![coluna("id", "int")]),
            tabela("mudada", vec![coluna("id", "bigint"), coluna("extra", "int")]),
        ]);
        let destino = banco(vec![
            tabela("igual", vec![coluna("id", "int(11)")]),
            tabela("mudada", vec![coluna("id", "int(11)")]),
            tabela("velha", vec![coluna("id", "int")]),
        ]);
        let d = diff(&origem, &destino);
        assert!(matches!(&d.tabelas[0], Delta::Criado(t) if t.nome == "nova"));
        match &d.tabelas[1] {
            Delta::Alterado { antes, depois, mudancas } => {
                assert_eq!(antes.nome, "mudada");
                assert_eq!(depois.nome, "mudada");
                assert_eq!(mudancas.colunas.len(), 2);
                match &mudancas.colunas[0] {
                    Delta::Alterado { mudancas, .. } => {
                        assert_eq!(mudancas.len(), 1);
                        assert_eq!(mudancas[0].nome, "tipo");
                        assert_eq!((mudancas[0].antes.as_str(), mudancas[0].depois.as_str()), ("int(11)", "bigint"));
                        assert!(!mudancas[0].destrutivo);
                    }
                    outro => panic!("{outro:?}"),
                }
                assert!(matches!(&mudancas.colunas[1], Delta::Criado(c) if c.nome == "extra"));
                assert!(!mudancas.destrutivo());
            }
            outro => panic!("{outro:?}"),
        }
        assert!(matches!(&d.tabelas[2], Delta::Removido { item, destrutivo: true } if item.nome == "velha"));
    }

    #[test]
    fn troca_de_conjunto_de_caracteres_e_destrutiva_salvo_ampliacao() {
        let com = |collation: &str| {
            let mut c = coluna("nome", "varchar(80)");
            c.collation = Some(collation.into());
            c
        };
        let altera = |antes: &Coluna, depois: &Coluna| mudanca_coluna(antes, depois).unwrap_or_default();
        let destrutiva = |antes: &str, depois: &str| {
            altera(&com(antes), &com(depois)).iter().any(|a| a.nome == "collation" && a.destrutivo)
        };
        assert!(destrutiva("utf8mb4_general_ci", "latin1_swedish_ci"));
        assert!(
            destrutiva("utf8mb4_general_ci", "utf8_general_ci"),
            "utf8mb4 → utf8mb3 perde os caracteres de 4 bytes"
        );
        assert!(!destrutiva("utf8mb3_general_ci", "utf8mb4_general_ci"));
        assert!(!destrutiva("utf8mb4_general_ci", "utf8mb4_unicode_ci"));
    }

    #[test]
    fn nome_de_coluna_sem_diferenca_de_caixa() {
        let origem = banco(vec![tabela("t", vec![coluna("ID", "int")])]);
        let destino = banco(vec![tabela("t", vec![coluna("id", "int")])]);
        assert!(diff(&origem, &destino).vazia());
    }

    #[test]
    fn remover_coluna_e_not_null_sao_destrutivos() {
        let mut origem = tabela("t", vec![coluna("a", "int")]);
        origem.colunas[0].nulo = false;
        let destino = tabela("t", vec![coluna("a", "int"), coluna("b", "int")]);
        let d = diff(&banco(vec![origem]), &banco(vec![destino]));
        let Delta::Alterado { mudancas, .. } = &d.tabelas[0] else { panic!("{d:?}") };
        assert!(mudancas.destrutivo());
        assert!(
            matches!(&mudancas.colunas[0], Delta::Alterado { mudancas, .. } if mudancas[0].nome == "nulo" && mudancas[0].destrutivo)
        );
        assert!(matches!(&mudancas.colunas[1], Delta::Removido { destrutivo: true, .. }));
    }

    #[test]
    fn gerada_virtual_para_stored_e_destrutivo_mas_troca_de_expressao_nao() {
        let mut origem = tabela("t", vec![coluna("a", "int"), coluna("g", "int")]);
        let mut destino = origem.clone();
        origem.colunas[1].gerada = Some(ColunaGerada { expressao: "`a` + 1".into(), armazenada: true });
        destino.colunas[1].gerada = Some(ColunaGerada { expressao: "`a` + 1".into(), armazenada: false });
        let d = diff(&banco(vec![origem.clone()]), &banco(vec![destino.clone()]));
        let Delta::Alterado { mudancas, .. } = &d.tabelas[0] else { panic!() };
        assert!(mudancas.colunas[0].destrutivo());
        destino.colunas[1].gerada = Some(ColunaGerada { expressao: "`a` + 2".into(), armazenada: true });
        let d = diff(&banco(vec![origem]), &banco(vec![destino]));
        let Delta::Alterado { mudancas, .. } = &d.tabelas[0] else { panic!() };
        assert!(!mudancas.destrutivo());
    }

    #[test]
    fn indice_e_fk_sao_comparados_pelo_nome() {
        let mut origem = tabela("pedidos", vec![coluna("id", "int"), coluna("cliente_id", "int")]);
        origem.indices = vec![indice("idx_cli", true, &["cliente_id"])];
        origem.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let mut destino = tabela("pedidos", vec![coluna("id", "int"), coluna("cliente_id", "int")]);
        destino.indices = vec![indice("idx_cli", false, &["cliente_id"])];
        let d = diff(&banco(vec![origem]), &banco(vec![destino]));
        let Delta::Alterado { mudancas, .. } = &d.tabelas[0] else { panic!() };
        assert!(matches!(&mudancas.indices[0], Delta::Alterado { mudancas, .. } if mudancas[0].nome == "único"));
        assert!(matches!(&mudancas.chaves[0], Delta::Criado(f) if f.nome == "fk_cli"));
        assert!(!mudancas.destrutivo());
    }

    #[test]
    fn indice_nao_comparado_ignora_os_dois_lados_e_avisa() {
        let mut origem = tabela("t", vec![coluna("id", "int"), coluna("a", "int")]);
        origem.indices_nao_comparados = vec!["ix_inv".into()];
        let destino = tabela("t", vec![coluna("id", "int"), coluna("a", "int")]);
        let d = diff(&banco(vec![origem]), &banco(vec![destino]));
        assert!(d.vazia(), "{d:?}");
        assert!(d.avisos.iter().any(|a| a.contains("ix_inv") && a.contains("invisível")), "{:?}", d.avisos);

        let mut origem = tabela("t", vec![coluna("id", "int"), coluna("a", "int")]);
        origem.indices = vec![indice("ix_inv", false, &["a"])];
        let mut destino = tabela("t", vec![coluna("id", "int"), coluna("a", "int")]);
        destino.indices_nao_comparados = vec!["IX_INV".into()];
        let d = diff(&banco(vec![origem]), &banco(vec![destino]));
        assert!(d.vazia(), "{d:?}");
        assert!(d.avisos.iter().any(|a| a.to_lowercase().contains("ix_inv")), "{:?}", d.avisos);
    }

    #[test]
    fn fk_inalterada_e_recriada_quando_o_indice_de_apoio_muda() {
        let mut origem = tabela("pedidos", vec![coluna("id", "int"), coluna("cliente_id", "int")]);
        origem.indices = vec![indice("idx_cli", false, &["cliente_id", "id"])];
        origem.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let mut destino = origem.clone();
        destino.indices = vec![indice("idx_cli", false, &["cliente_id"])];
        let mut origem_clientes = tabela("clientes", vec![coluna("id", "int")]);
        origem_clientes.indices = vec![];
        let destino_clientes = origem_clientes.clone();
        let d = diff(&banco(vec![origem, origem_clientes]), &banco(vec![destino, destino_clientes]));
        let Delta::Alterado { mudancas, .. } = &d.tabelas[0] else { panic!("{d:?}") };
        assert!(matches!(&mudancas.chaves[0], Delta::Alterado { mudancas, .. } if mudancas[0].nome == "recriada"));
    }

    #[test]
    fn fk_inalterada_e_recriada_quando_a_coluna_do_pai_muda() {
        let origem_pai = tabela("clientes", vec![coluna("id", "bigint")]);
        let destino_pai = tabela("clientes", vec![coluna("id", "int")]);
        let mut origem_filho = tabela("pedidos", vec![coluna("cliente_id", "bigint")]);
        origem_filho.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let mut destino_filho = tabela("pedidos", vec![coluna("cliente_id", "bigint")]);
        destino_filho.chaves_estrangeiras = origem_filho.chaves_estrangeiras.clone();
        let d = diff(&banco(vec![origem_pai, origem_filho]), &banco(vec![destino_pai, destino_filho]));
        let filho = d.tabelas.iter().find(|t| matches!(t, Delta::Alterado { antes, .. } if antes.nome == "pedidos"));
        let Some(Delta::Alterado { mudancas, .. }) = filho else { panic!("{d:?}") };
        assert!(matches!(&mudancas.chaves[0], Delta::Alterado { .. }));
    }

    #[test]
    fn avisa_possivel_renomeacao_de_coluna_e_de_tabela() {
        let origem = banco(vec![tabela("t", vec![coluna("id", "int"), coluna("nome_novo", "varchar(80)")])]);
        let destino = banco(vec![tabela("t", vec![coluna("id", "int"), coluna("nome_antigo", "varchar(80)")])]);
        let d = diff(&origem, &destino);
        assert_eq!(d.avisos.len(), 1);
        assert!(d.avisos[0].contains("nome_antigo") && d.avisos[0].contains("nome_novo"));

        let origem = banco(vec![tabela("nova", vec![coluna("id", "int")])]);
        let destino = banco(vec![tabela("velha", vec![coluna("id", "int")])]);
        let d = diff(&origem, &destino);
        assert_eq!(d.avisos.len(), 1);
        assert!(matches!(&d.tabelas[1], Delta::Removido { destrutivo: true, .. }));
    }

    #[test]
    fn avisa_renomeacao_mesmo_com_apresentacao_diferente_e_indice_ignorado() {
        let mut origem = tabela("nova", vec![coluna("id", "int"), coluna("valor", "varchar(10)")]);
        origem.engine = "innodb".into();
        origem.charset = "utf8".into();
        origem.collation = "utf8_general_ci".into();
        origem.indices = vec![indice("ix_invisivel", false, &["valor"])];
        origem.indices_nao_comparados = vec!["IX_INVISIVEL".into()];
        let mut destino = tabela("velha", vec![coluna("id", "int(11)"), coluna("valor", "varchar(10)")]);
        destino.engine = "InnoDB".into();
        destino.charset = "utf8mb3".into();
        destino.collation = "utf8mb3_general_ci".into();
        destino.indices = vec![indice("ix_invisivel", true, &["valor"])];
        let d = diff(&banco(vec![origem]), &banco(vec![destino]));
        assert!(
            d.avisos.iter().any(|a| a.contains("`velha`") && a.contains("`nova`") && a.contains("renomeada")),
            "{:?}",
            d.avisos
        );

        let origem = banco(vec![tabela("t", vec![coluna("id", "int"), coluna("valor_novo", "int")])]);
        let destino = banco(vec![tabela("t", vec![coluna("id", "int"), coluna("valor_antigo", "int(11)")])]);
        let d = diff(&origem, &destino);
        assert_eq!(d.avisos.len(), 1, "{:?}", d.avisos);
        assert!(d.avisos[0].contains("`valor_antigo`") && d.avisos[0].contains("`valor_novo`"), "{:?}", d.avisos);
    }

    #[test]
    fn colunas_movidas_empata_pelo_menor_indice_como_antes() {
        let cols = |nomes: &[&str]| -> Vec<Coluna> { nomes.iter().map(|n| coluna(n, "int")).collect() };
        let movidas = colunas_movidas(&cols(&["a", "b", "c"]), &cols(&["b", "a", "c"]));
        assert_eq!(movidas.into_iter().collect::<Vec<_>>(), vec!["b"]);
        let movidas = colunas_movidas(&cols(&["a", "b", "c", "d"]), &cols(&["d", "c", "b", "a"]));
        assert_eq!(movidas.len(), 3);
        assert!(!movidas.contains("d"));
    }

    #[test]
    fn view_e_rotina_so_no_destino_sao_destrutivas() {
        let codigo = |tipo, nome: &str| Codigo { tipo, nome: nome.into(), definicao: format!("CREATE {nome}") };
        let mut destino = banco(vec![]);
        destino.codigo = vec![codigo(TipoCodigo::View, "v"), codigo(TipoCodigo::Procedure, "p")];
        let d = diff(&banco(vec![]), &destino);
        assert_eq!(d.codigo.len(), 2);
        assert!(d.codigo.iter().all(|c| matches!(c, Delta::Removido { destrutivo: true, .. })));
        assert!(d.codigo.iter().all(Delta::destrutivo));
    }
}
