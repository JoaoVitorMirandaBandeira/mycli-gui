//! Comparação de dois bancos para a tela "Comparar schemas" (#37, parte 2). Regras puras, sem banco
//! nem interface: `comparar` junta a poda das leituras incompletas, o `diff` e o script; `arvore`
//! achata a diferença em linhas (por tipo e por objeto) com filtros; `classificar_script` diz quais
//! linhas do script estão comentadas em bloco `DESTRUTIVO` ou `PENDENTE`.
//!
//! Leitura incompleta: o `information_schema` (e a leitura de definições) deixa de fora o que o
//! usuário não enxerga, e os avisos contam isso em texto. Um objeto de fora de um lado não pode
//! parecer removido do outro, nem gerar `CREATE` ou `DROP` no script. Por isso cada aviso tira do
//! dois lados só o que ele aponta (índice, FK, tabela ou código) antes do `diff`; aviso que não diz
//! o que saiu esconde os removidos. Assim a árvore e o script continuam batendo.
use crate::schema_diff::{
    Atributo, Banco, ChaveEstrangeira, Codigo, Coluna, Delta, Diferencas, Indice, MudancaTabela, Tabela, TipoCodigo,
    diff, script,
};

/// O que um aviso de omissão tira da comparação, lido do texto que `schema_read` escreve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Alvo {
    /// Índice `nome` da tabela `tabela`: só ele sai.
    Indice { tabela: String, nome: String },
    /// Chave estrangeira `nome` da tabela `tabela`: só ela sai.
    ChaveEstrangeira { tabela: String, nome: String },
    /// Tabela inteira (coluna gerada não lida).
    Tabela(String),
    /// View ou rotina com este nome.
    Codigo(String),
    /// Objeto de tipo que o aviso não diz (`Objeto `x` do tipo ...`): tabela e código com este nome.
    Ambos(String),
}

/// Os alvos das omissões de um lado. `desconhecido` quando algum aviso não diz o que saiu: nada é
/// podado por ele, e os removidos do lado somem da comparação.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Poda {
    pub alvos: Vec<Alvo>,
    pub desconhecido: bool,
}

/// Resultado de comparar. `script` altera só o destino, para ficar igual à origem.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparacao {
    pub dif: Diferencas,
    pub script: String,
    /// Descrição do que a leitura deixou de fora (índice, FK, tabela, view ou rotina), tirado dos
    /// dois lados antes da comparação.
    pub omitidos: Vec<String>,
    /// Sem nome para podar: os removidos foram escondidos de vez.
    pub sem_removidos: bool,
    /// Avisos das duas leituras, com o lado na frente.
    pub avisos: Vec<String>,
}

impl Comparacao {
    /// Bancos iguais no que foi lido: não há o que alterar.
    pub fn iguais(&self) -> bool {
        self.dif.vazia() && self.script.is_empty()
    }

    /// Houve leitura incompleta de algum lado (há nomes podados ou removidos escondidos).
    pub fn incompleta(&self) -> bool {
        !self.omitidos.is_empty() || self.sem_removidos
    }

    /// Quantos objetos (tabelas, views e rotinas) foram criados, removidos e alterados.
    pub fn contagem(&self) -> [usize; 3] {
        let mut total = [0usize; 3];
        let mudancas = self
            .dif
            .tabelas
            .iter()
            .map(|d| match d {
                Delta::Criado(_) => Mudanca::Criado,
                Delta::Removido { .. } => Mudanca::Removido,
                Delta::Alterado { .. } => Mudanca::Alterado,
            })
            .chain(self.dif.codigo.iter().map(|d| match d {
                Delta::Criado(_) => Mudanca::Criado,
                Delta::Removido { .. } => Mudanca::Removido,
                Delta::Alterado { .. } => Mudanca::Alterado,
            }));
        for m in mudancas {
            total[match m {
                Mudanca::Criado => 0,
                Mudanca::Removido => 1,
                Mudanca::Alterado => 2,
            }] += 1;
        }
        total
    }
}

/// Avisos da leitura que não deixam nada de fora: informam recursos que o modelo não representa.
fn informativo(aviso: &str) -> bool {
    aviso.contains("usava DEFINER")
        || aviso.contains("tem partição")
        || aviso.starts_with("A restrição CHECK")
        || aviso.starts_with("O trigger ")
        || aviso.starts_with("O event ")
}

/// Textos entre crases de um aviso (`` `t`.`c` `` dá `t` e `c`).
fn entre_crases(aviso: &str) -> Vec<String> {
    aviso.split('`').enumerate().filter(|(i, s)| i % 2 == 1 && !s.is_empty()).map(|(_, s)| s.to_string()).collect()
}

/// O alvo de um aviso de omissão, lido do texto que `schema_read` escreve. `None` quando o aviso
/// não diz o que ficou de fora (então não há como podar só aquilo).
fn alvo(aviso: &str) -> Option<Alvo> {
    let nomes = entre_crases(aviso);
    let primeiro = nomes.first()?.clone();
    if aviso.starts_with("O índice `") && nomes.len() >= 2 {
        return Some(Alvo::Indice { nome: nomes[0].clone(), tabela: nomes[1].clone() });
    }
    if aviso.starts_with("A chave estrangeira `") && nomes.len() >= 2 {
        return Some(Alvo::ChaveEstrangeira { nome: nomes[0].clone(), tabela: nomes[1].clone() });
    }
    if aviso.starts_with("A expressão da coluna gerada `") {
        return Some(Alvo::Tabela(primeiro));
    }
    if aviso.starts_with("Objeto `") {
        return Some(Alvo::Ambos(primeiro));
    }
    let codigo = ["view", "procedure", "função"]
        .iter()
        .any(|t| aviso.starts_with(&format!("A {t} `")) || aviso.contains(&format!("da {t} `")));
    codigo.then_some(Alvo::Codigo(primeiro))
}

/// Os alvos das omissões que um lado deixou, pelos avisos da leitura.
pub fn omitidos(avisos: &[String]) -> Poda {
    let mut poda = Poda::default();
    for aviso in avisos.iter().filter(|a| !informativo(a)) {
        match alvo(aviso) {
            Some(a) => poda.alvos.push(a),
            None => poda.desconhecido = true,
        }
    }
    poda
}

/// Tira do banco, nos dois lados, o que os alvos apontam (sem diferenciar caixa). Índice e FK saem
/// só da tabela citada; tabela e código saem pelo nome.
fn podar(banco: &mut Banco, alvos: &[Alvo]) {
    let igual = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    banco.tabelas.retain(|t| {
        !alvos.iter().any(|a| match a {
            Alvo::Tabela(n) | Alvo::Ambos(n) => igual(n, &t.nome),
            _ => false,
        })
    });
    banco.codigo.retain(|c| {
        !alvos.iter().any(|a| match a {
            Alvo::Codigo(n) | Alvo::Ambos(n) => igual(n, &c.nome),
            _ => false,
        })
    });
    for tabela in &mut banco.tabelas {
        let nome_tabela = tabela.nome.clone();
        tabela.indices.retain(|ix| {
            !alvos.iter().any(
                |a| matches!(a, Alvo::Indice { tabela: t, nome } if igual(t, &nome_tabela) && igual(nome, &ix.nome)),
            )
        });
        tabela.chaves_estrangeiras.retain(|fk| {
            !alvos.iter().any(|a| {
                matches!(a, Alvo::ChaveEstrangeira { tabela: t, nome } if igual(t, &nome_tabela) && igual(nome, &fk.nome))
            })
        });
    }
}

/// Descrição de um alvo para a tela (o que ficou de fora da comparação).
fn descricao(alvo: &Alvo) -> String {
    match alvo {
        Alvo::Indice { tabela, nome } => format!("índice `{nome}` da tabela `{tabela}`"),
        Alvo::ChaveEstrangeira { tabela, nome } => format!("chave estrangeira `{nome}` da tabela `{tabela}`"),
        Alvo::Tabela(nome) => format!("tabela `{nome}`"),
        Alvo::Codigo(nome) => format!("view ou rotina `{nome}`"),
        Alvo::Ambos(nome) => format!("objeto `{nome}`"),
    }
}

/// Sem os removidos: quando não dá para podar pelo nome, o que sumiu de um lado não é prova de
/// que deve sair do outro.
fn sem_removidos(dif: &mut Diferencas) {
    dif.tabelas.retain(|d| !matches!(d, Delta::Removido { .. }));
    dif.codigo.retain(|d| !matches!(d, Delta::Removido { .. }));
}

/// Compara a origem (o desejado) com o destino (o atual). `avisos_*` são as leituras de cada lado.
pub fn comparar(
    mut origem: Banco,
    avisos_origem: &[String],
    mut destino: Banco,
    avisos_destino: &[String],
) -> Comparacao {
    let (po, pd) = (omitidos(avisos_origem), omitidos(avisos_destino));
    let alvos: Vec<Alvo> = po.alvos.iter().chain(pd.alvos.iter()).cloned().collect();
    let sem_nome = po.desconhecido || pd.desconhecido;
    podar(&mut origem, &alvos);
    podar(&mut destino, &alvos);
    let mut dif = diff(&origem, &destino);
    if sem_nome {
        sem_removidos(&mut dif);
    }
    let script = script(&dif);
    let avisos = avisos_origem
        .iter()
        .map(|a| format!("Origem: {a}"))
        .chain(avisos_destino.iter().map(|a| format!("Destino: {a}")))
        .collect();
    let mut omitidos: Vec<String> = alvos.iter().map(descricao).collect();
    omitidos.sort();
    omitidos.dedup();
    Comparacao { dif, script, omitidos, sem_removidos: sem_nome, avisos }
}

/// Seção da árvore: uma por tipo de objeto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Secao {
    Tabelas,
    Views,
    Rotinas,
}

impl Secao {
    pub fn rotulo(self) -> &'static str {
        match self {
            Secao::Tabelas => "Tabelas",
            Secao::Views => "Views",
            Secao::Rotinas => "Rotinas",
        }
    }
}

/// Como o objeto muda de um lado para o outro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mudanca {
    Criado,
    Removido,
    Alterado,
}

impl Mudanca {
    pub fn rotulo(self) -> &'static str {
        match self {
            Mudanca::Criado => "criado",
            Mudanca::Removido => "removido",
            Mudanca::Alterado => "alterado",
        }
    }
}

/// Filtro da árvore: parte do nome (sem diferenciar caixa) e um tipo de mudança, se houver.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filtro {
    pub texto: String,
    pub mudanca: Option<Mudanca>,
}

impl Filtro {
    fn casa(&self, nome: &str, mudanca: Mudanca) -> bool {
        let texto = self.texto.trim().to_lowercase();
        (texto.is_empty() || nome.to_lowercase().contains(&texto)) && self.mudanca.is_none_or(|m| m == mudanca)
    }
}

/// Um atributo, coluna, índice ou FK de um objeto. `campo` é `None` para o objeto criado ou
/// removido inteiro; senão, o antes e o depois daquele atributo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detalhe {
    pub item: String,
    pub mudanca: Mudanca,
    pub destrutivo: bool,
    pub campo: Option<Campo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Campo {
    pub nome: String,
    pub antes: String,
    pub depois: String,
}

/// Linha da árvore achatada (para uma lista virtualizada).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Linha {
    Secao { secao: Secao, total: usize },
    Objeto { secao: Secao, nome: String, mudanca: Mudanca, destrutivo: bool },
    Detalhe(Detalhe),
}

trait Nomeado {
    fn nome(&self) -> &str;
}

impl Nomeado for Coluna {
    fn nome(&self) -> &str {
        &self.nome
    }
}

impl Nomeado for Indice {
    fn nome(&self) -> &str {
        &self.nome
    }
}

impl Nomeado for ChaveEstrangeira {
    fn nome(&self) -> &str {
        &self.nome
    }
}

impl Nomeado for Tabela {
    fn nome(&self) -> &str {
        &self.nome
    }
}

impl Nomeado for Codigo {
    fn nome(&self) -> &str {
        &self.nome
    }
}

fn campo(a: &Atributo) -> Campo {
    Campo { nome: a.nome.to_string(), antes: a.antes.clone(), depois: a.depois.clone() }
}

/// Detalhes de um filho (coluna, índice ou FK) de uma tabela alterada.
fn detalhes_filho<T: Nomeado>(rotulo: &str, delta: &Delta<T>, saida: &mut Vec<Detalhe>) {
    match delta {
        Delta::Criado(t) => saida.push(Detalhe {
            item: format!("{rotulo} `{}`", t.nome()),
            mudanca: Mudanca::Criado,
            destrutivo: false,
            campo: None,
        }),
        Delta::Removido { item, destrutivo } => saida.push(Detalhe {
            item: format!("{rotulo} `{}`", item.nome()),
            mudanca: Mudanca::Removido,
            destrutivo: *destrutivo,
            campo: None,
        }),
        Delta::Alterado { depois, mudancas, .. } => {
            for a in mudancas {
                saida.push(Detalhe {
                    item: format!("{rotulo} `{}`", depois.nome()),
                    mudanca: Mudanca::Alterado,
                    destrutivo: a.destrutivo,
                    campo: Some(campo(a)),
                });
            }
        }
    }
}

/// Detalhes de um objeto alterado (view ou rotina): a definição antes e depois.
fn detalhes_codigo(delta: &Delta<Codigo>) -> Vec<Detalhe> {
    match delta {
        Delta::Alterado { depois, mudancas, .. } => mudancas
            .iter()
            .map(|a| Detalhe {
                item: depois.nome.clone(),
                mudanca: Mudanca::Alterado,
                destrutivo: a.destrutivo,
                campo: Some(campo(a)),
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn detalhes_tabela(m: &MudancaTabela, nome: &str) -> Vec<Detalhe> {
    let mut out = Vec::new();
    for a in &m.atributos {
        out.push(Detalhe {
            item: format!("tabela `{nome}`"),
            mudanca: Mudanca::Alterado,
            destrutivo: a.destrutivo,
            campo: Some(campo(a)),
        });
    }
    for d in &m.colunas {
        detalhes_filho("coluna", d, &mut out);
    }
    for d in &m.indices {
        detalhes_filho("índice", d, &mut out);
    }
    for d in &m.chaves {
        detalhes_filho("chave estrangeira", d, &mut out);
    }
    out
}

/// Achata a diferença em linhas: seção, objeto e, para quem mudou, os detalhes. Só entram os
/// objetos que passam no filtro; a seção sai quando nenhum objeto dela passa.
pub fn arvore(comparacao: &Comparacao, filtro: &Filtro) -> Vec<Linha> {
    let dif = &comparacao.dif;
    let mut tabelas: Vec<(String, Mudanca, bool, Vec<Detalhe>)> = Vec::new();
    for d in &dif.tabelas {
        let (nome, mudanca, detalhes) = match d {
            Delta::Criado(t) => (t.nome.clone(), Mudanca::Criado, Vec::new()),
            Delta::Removido { item, .. } => (item.nome.clone(), Mudanca::Removido, Vec::new()),
            Delta::Alterado { antes, mudancas, .. } => {
                (antes.nome.clone(), Mudanca::Alterado, detalhes_tabela(mudancas, &antes.nome))
            }
        };
        tabelas.push((nome, mudanca, d.destrutivo(), detalhes));
    }
    let mut views: Vec<(String, Mudanca, bool, Vec<Detalhe>)> = Vec::new();
    let mut rotinas: Vec<(String, Mudanca, bool, Vec<Detalhe>)> = Vec::new();
    for d in &dif.codigo {
        let (tipo, nome, mudanca) = match d {
            Delta::Criado(c) => (c.tipo, c.nome.clone(), Mudanca::Criado),
            Delta::Removido { item, .. } => (item.tipo, item.nome.clone(), Mudanca::Removido),
            Delta::Alterado { antes, .. } => (antes.tipo, antes.nome.clone(), Mudanca::Alterado),
        };
        let entrada = (nome, mudanca, d.destrutivo(), detalhes_codigo(d));
        match tipo {
            TipoCodigo::View => views.push(entrada),
            TipoCodigo::Procedure | TipoCodigo::Function => rotinas.push(entrada),
        }
    }

    let mut linhas = Vec::new();
    for (secao, objetos) in [(Secao::Tabelas, tabelas), (Secao::Views, views), (Secao::Rotinas, rotinas)] {
        let visiveis: Vec<_> = objetos.into_iter().filter(|(nome, m, _, _)| filtro.casa(nome, *m)).collect();
        if visiveis.is_empty() {
            continue;
        }
        linhas.push(Linha::Secao { secao, total: visiveis.len() });
        for (nome, mudanca, destrutivo, detalhes) in visiveis {
            linhas.push(Linha::Objeto { secao, nome, mudanca, destrutivo });
            linhas.extend(detalhes.into_iter().map(Linha::Detalhe));
        }
    }
    linhas
}

/// Classe de uma linha do script: o que roda, o que está comentado, e os blocos que perdem dados
/// ou dependem deles (comentados de propósito).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Classe {
    Ativo,
    Comentario,
    Destrutivo,
    Pendente,
}

/// Classifica cada linha do script (ver `schema_diff::script`). Um bloco começa em `-- DESTRUTIVO:`
/// ou `-- PENDENTE:` e segue nas linhas `--` seguintes; uma linha em branco ou sem `--` o encerra.
/// Um bloco `DESTRUTIVO` continua `DESTRUTIVO` mesmo com a linha `PENDENTE` do cabeçalho.
pub fn classificar_script(script: &str) -> Vec<(Classe, String)> {
    let mut bloco: Option<Classe> = None;
    let mut saida = Vec::new();
    for linha in script.lines() {
        if let Some(resto) = linha.strip_prefix("-- ") {
            if resto.starts_with("DESTRUTIVO:") {
                bloco = Some(Classe::Destrutivo);
            } else if resto.starts_with("PENDENTE:") && bloco.is_none() {
                bloco = Some(Classe::Pendente);
            }
            let classe = bloco.unwrap_or(Classe::Comentario);
            saida.push((classe, linha.to_string()));
        } else if linha.starts_with("--") {
            let classe = bloco.unwrap_or(Classe::Comentario);
            saida.push((classe, linha.to_string()));
        } else {
            bloco = None;
            let classe = if linha.trim().is_empty() { Classe::Comentario } else { Classe::Ativo };
            saida.push((classe, linha.to_string()));
        }
    }
    saida
}

/// Quantas linhas do script estão em cada classe (para o resumo da tela).
pub fn contar(classes: &[(Classe, String)], classe: Classe) -> usize {
    classes.iter().filter(|(c, _)| *c == classe).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coluna(nome: &str, tipo: &str) -> Coluna {
        Coluna {
            nome: nome.into(),
            tipo: tipo.into(),
            nulo: true,
            padrao: None,
            extra: String::new(),
            comentario: String::new(),
            collation: None,
            gerada: None,
        }
    }

    fn tabela(nome: &str, colunas: Vec<Coluna>) -> Tabela {
        Tabela {
            nome: nome.into(),
            engine: "InnoDB".into(),
            charset: "utf8mb4".into(),
            collation: "utf8mb4_general_ci".into(),
            comentario: String::new(),
            colunas,
            indices: vec![],
            indices_nao_comparados: vec![],
            chaves_estrangeiras: vec![],
        }
    }

    fn indice(nome: &str, coluna: &str) -> Indice {
        Indice {
            nome: nome.into(),
            unico: false,
            tipo: "BTREE".into(),
            colunas: vec![crate::schema_diff::ColunaIndice { nome: coluna.into(), prefixo: None, desc: false }],
        }
    }

    fn view(nome: &str, definicao: &str) -> Codigo {
        Codigo { tipo: TipoCodigo::View, nome: nome.into(), definicao: definicao.into() }
    }

    fn banco(tabelas: Vec<Tabela>, codigo: Vec<Codigo>) -> Banco {
        Banco { tabelas, codigo }
    }

    fn sem_avisos() -> Vec<String> {
        Vec::new()
    }

    #[test]
    fn omitidos_tira_nomes_entre_crases_e_ignora_os_informativos() {
        let avisos = vec![
            "A tabela `t` tem partição, recurso que o modelo não representa.".to_string(),
            "O trigger `trg` da tabela `t` não é representado no modelo.".to_string(),
            "A restrição CHECK `ck` da tabela `t` não é representada no modelo.".to_string(),
            "O event `ev` não é representado no modelo.".to_string(),
            "A definição da view `v` usava DEFINER; o DEFINER foi removido.".to_string(),
            "O índice `ix` da tabela `pedidos` usa expressão, que não é representada no modelo: índice ignorado."
                .to_string(),
            "Sem permissão para ver a definição da procedure `p`: objeto ignorado.".to_string(),
        ];
        let poda = omitidos(&avisos);
        assert_eq!(
            poda.alvos,
            [Alvo::Indice { tabela: "pedidos".into(), nome: "ix".into() }, Alvo::Codigo("p".into()),]
        );
        assert!(!poda.desconhecido);
        assert!(omitidos(&["aviso sem crase: objeto ignorado.".to_string()]).desconhecido);
    }

    #[test]
    fn textos_reais_de_aviso_do_schema_read_viram_o_alvo_certo() {
        // os textos são os de `mygui-db/src/schema_read.rs`; se um mudar, este teste acusa
        let casos: [(&str, Option<Alvo>); 10] = [
            (
                "O índice `ix` da tabela `t` usa expressão, que não é representada no modelo: índice ignorado.",
                Some(Alvo::Indice { nome: "ix".into(), tabela: "t".into() }),
            ),
            (
                "O índice `ix` da tabela `t` é invisível, que não é representado no modelo: índice ignorado.",
                Some(Alvo::Indice { nome: "ix".into(), tabela: "t".into() }),
            ),
            (
                "A chave estrangeira `fk` da tabela `t` aponta para outro (banco `outro`) e não é representada no modelo.",
                Some(Alvo::ChaveEstrangeira { nome: "fk".into(), tabela: "t".into() }),
            ),
            (
                "A chave estrangeira `fk` da tabela `t` não tem tabela referenciada e foi ignorada.",
                Some(Alvo::ChaveEstrangeira { nome: "fk".into(), tabela: "t".into() }),
            ),
            (
                "A chave estrangeira `fk` da tabela `t` tem metadados incompletos e foi ignorada.",
                Some(Alvo::ChaveEstrangeira { nome: "fk".into(), tabela: "t".into() }),
            ),
            (
                "A expressão da coluna gerada `t`.`c` não pôde ser lida: atributo gerado ignorado.",
                Some(Alvo::Tabela("t".into())),
            ),
            ("Objeto `x` do tipo `EVENTO` não é representado no modelo.", Some(Alvo::Ambos("x".into()))),
            ("A view `v` sumiu entre a listagem e o SHOW CREATE: objeto ignorado.", Some(Alvo::Codigo("v".into()))),
            ("Não foi possível ler a definição da função `f`: objeto ignorado.", Some(Alvo::Codigo("f".into()))),
            ("Algo que não diz o que saiu.", None),
        ];
        for (aviso, esperado) in casos {
            assert_eq!(alvo(aviso), esperado, "{aviso}");
        }
    }

    #[test]
    fn coluna_gerada_tira_a_tabela_e_nunca_um_objeto_chamado_como_a_coluna() {
        let avisos =
            vec!["A expressão da coluna gerada `t`.`c` não pôde ser lida: atributo gerado ignorado.".to_string()];
        assert_eq!(omitidos(&avisos).alvos, [Alvo::Tabela("t".into())]);
        let origem =
            banco(vec![tabela("t", vec![coluna("id", "int")]), tabela("c", vec![coluna("id", "int")])], vec![]);
        let destino = banco(vec![tabela("t", vec![coluna("id", "int")]), tabela("c", vec![])], vec![]);
        let c = comparar(origem, &avisos, destino, &sem_avisos());
        // `c` é tabela de verdade e continua na comparação; só `t` saiu
        assert!(
            c.dif.tabelas.iter().any(|d| matches!(d, Delta::Alterado { antes, .. } if antes.nome == "c")),
            "{:?}",
            c.dif
        );
        assert!(!c.dif.tabelas.iter().any(|d| matches!(d, Delta::Alterado { antes, .. } if antes.nome == "t")));
    }

    #[test]
    fn view_que_sumiu_de_um_lado_nao_gera_drop_nem_removido() {
        // a origem não conseguiu ler a view `v`: ela existe no destino, mas não some de propósito
        let origem = banco(vec![], vec![]);
        let destino = banco(vec![], vec![view("v", "CREATE VIEW `v` AS SELECT 1")]);
        let avisos = vec!["Sem permissão para ver a definição da view `v`: objeto ignorado.".to_string()];
        let c = comparar(origem, &avisos, destino, &sem_avisos());
        assert!(c.dif.codigo.is_empty(), "{:?}", c.dif);
        assert!(!c.script.contains("DROP VIEW"), "{}", c.script);
        assert_eq!(c.omitidos, ["view ou rotina `v`"]);
        assert!(c.incompleta());
    }

    #[test]
    fn view_omitida_nao_tira_tabela_de_mesmo_nome() {
        let origem = banco(vec![tabela("v", vec![coluna("id", "int")])], vec![]);
        let destino = banco(vec![tabela("v", vec![coluna("id", "int"), coluna("x", "int")])], vec![]);
        let avisos = vec!["A view `v` sumiu entre a listagem e o SHOW CREATE: objeto ignorado.".to_string()];
        let c = comparar(origem, &avisos, destino, &sem_avisos());
        assert_eq!(c.dif.tabelas.len(), 1, "{:?}", c.dif);
    }

    #[test]
    fn indice_omitido_nao_esconde_coluna_alterada_na_mesma_tabela() {
        let origem = banco(vec![tabela("pedidos", vec![coluna("id", "int")])], vec![]);
        let mut no_destino = tabela("pedidos", vec![coluna("id", "int"), coluna("extra", "int")]);
        no_destino.indices.push(indice("ix_novo", "id"));
        let destino = banco(vec![no_destino], vec![]);
        let avisos = vec![
            "O índice `ix_novo` da tabela `pedidos` usa expressão, que não é representada no modelo: índice ignorado."
                .to_string(),
        ];
        let c = comparar(origem, &avisos, destino, &sem_avisos());
        // o cabeçalho do script cita "DROP INDEX" em texto; o que importa é o índice não aparecer
        assert!(!c.script.contains("ix_novo"), "{}", c.script);
        assert!(c.script.contains("DROP COLUMN `extra`"), "{}", c.script);
        assert_eq!(c.omitidos, ["índice `ix_novo` da tabela `pedidos`"]);
    }

    #[test]
    fn indice_omitido_da_origem_some_so_do_indice_nos_dois_lados() {
        let mut no_destino = tabela("pedidos", vec![coluna("id", "int")]);
        no_destino.indices.push(indice("ix_novo", "id"));
        let origem = banco(vec![tabela("pedidos", vec![coluna("id", "int")])], vec![]);
        let destino = banco(vec![no_destino], vec![]);
        let avisos = vec![
            "O índice `ix_novo` da tabela `pedidos` usa expressão, que não é representada no modelo: índice ignorado."
                .to_string(),
        ];
        let c = comparar(origem, &avisos, destino, &sem_avisos());
        assert!(c.dif.tabelas.is_empty(), "{:?}", c.dif);
        assert!(!c.script.contains("ix_novo"), "{}", c.script);
        assert!(c.incompleta());
    }

    #[test]
    fn aviso_desconhecido_esconde_os_removidos_sem_apagar_o_resto() {
        let origem = banco(vec![tabela("a", vec![coluna("id", "int")])], vec![]);
        let destino =
            banco(vec![tabela("a", vec![coluna("id", "int")]), tabela("sumiu", vec![coluna("id", "int")])], vec![]);
        let avisos = vec!["Algo ficou de fora sem nome: objeto ignorado.".to_string()];
        let c = comparar(origem, &avisos, destino, &sem_avisos());
        assert!(c.sem_removidos);
        assert!(!c.script.contains("DROP TABLE"), "{}", c.script);
        assert!(c.dif.tabelas.iter().all(|d| !matches!(d, Delta::Removido { .. })));
    }

    #[test]
    fn aviso_desconhecido_com_crase_ainda_esconde_os_removidos() {
        // o aviso cita um nome entre crases, mas não diz o tipo nem o que saiu: não dá para podar
        let origem = banco(vec![tabela("a", vec![coluna("id", "int")])], vec![]);
        let destino = banco(vec![tabela("a", vec![coluna("id", "int")]), tabela("sumiu", vec![])], vec![]);
        let avisos = vec!["Algo do `servidor` ficou de fora.".to_string()];
        let c = comparar(origem, &avisos, destino, &sem_avisos());
        assert!(c.sem_removidos);
        assert!(!c.script.contains("DROP TABLE"), "{}", c.script);
    }

    #[test]
    fn avisos_informativos_nao_podam_nada() {
        let origem = banco(vec![tabela("t", vec![coluna("id", "int")])], vec![]);
        let destino = banco(vec![tabela("t", vec![coluna("id", "int"), coluna("extra", "int")])], vec![]);
        let avisos = vec!["A tabela `t` tem partição, recurso que o modelo não representa.".to_string()];
        let c = comparar(origem, &avisos, destino, &sem_avisos());
        assert!(!c.incompleta());
        assert_eq!(c.dif.tabelas.len(), 1);
        assert!(c.script.contains("DROP COLUMN `extra`"), "{}", c.script);
    }

    #[test]
    fn script_altera_so_o_destino_e_trocar_os_lados_inverte_criar_e_remover() {
        let a = banco(vec![tabela("so_a", vec![coluna("id", "int")])], vec![]);
        let b = banco(vec![tabela("so_b", vec![coluna("id", "int")])], vec![]);
        let direto = comparar(a.clone(), &[], b.clone(), &[]);
        let trocado = comparar(b, &[], a, &[]);
        assert!(direto.script.contains("CREATE TABLE `so_a`"), "{}", direto.script);
        // a remoção de `so_b` (que só o destino tem) sai comentada, em bloco DESTRUTIVO
        assert!(direto.script.contains("-- DESTRUTIVO:"), "{}", direto.script);
        assert!(direto.script.contains("DROP TABLE `so_b`"), "{}", direto.script);
        assert!(!direto.script.lines().any(|l| l.starts_with("DROP TABLE")), "{}", direto.script);
        assert!(trocado.script.contains("CREATE TABLE `so_b`"), "{}", trocado.script);
        assert_ne!(direto.script, trocado.script);
    }

    #[test]
    fn contagem_soma_tabelas_e_codigo_por_mudanca() {
        let c = comparacao_com_tabelas();
        // criadas: `novas` e a view `v_clientes`; removida: `velha`; alterada: `clientes`
        assert_eq!(c.contagem(), [2, 1, 1]);
    }

    #[test]
    fn bancos_iguais_nao_tem_script_nem_diferenca() {
        let t = tabela("t", vec![coluna("id", "int")]);
        let c = comparar(banco(vec![t.clone()], vec![]), &[], banco(vec![t], vec![]), &[]);
        assert!(c.iguais());
        assert!(c.dif.vazia());
        assert!(!c.incompleta());
    }

    fn comparacao_com_tabelas() -> Comparacao {
        let origem = banco(
            vec![
                tabela("clientes", vec![coluna("id", "int"), coluna("nome", "varchar(80)")]),
                tabela("novas", vec![coluna("id", "int")]),
            ],
            vec![view("v_clientes", "CREATE VIEW `v_clientes` AS SELECT 1")],
        );
        let mut antiga = tabela("clientes", vec![coluna("id", "int"), coluna("nome", "varchar(40)")]);
        antiga.comentario = "antigo".into();
        let destino = banco(vec![antiga, tabela("velha", vec![coluna("id", "int")])], vec![]);
        comparar(origem, &[], destino, &[])
    }

    #[test]
    fn arvore_mostra_tipo_mudanca_e_antes_depois_de_cada_atributo() {
        let c = comparacao_com_tabelas();
        let linhas = arvore(&c, &Filtro::default());
        assert!(linhas.contains(&Linha::Secao { secao: Secao::Tabelas, total: 3 }), "{linhas:?}");
        assert!(linhas.contains(&Linha::Secao { secao: Secao::Views, total: 1 }));
        assert!(linhas.contains(&Linha::Objeto {
            secao: Secao::Tabelas,
            nome: "velha".into(),
            mudanca: Mudanca::Removido,
            destrutivo: true,
        }));
        let coluna_nome = linhas
            .iter()
            .find_map(|l| match l {
                Linha::Detalhe(Detalhe { item, campo: Some(c), .. }) if item == "coluna `nome`" => Some(c.clone()),
                _ => None,
            })
            .expect("coluna nome alterada");
        assert_eq!(coluna_nome.antes, "varchar(40)");
        assert_eq!(coluna_nome.depois, "varchar(80)");
        let tabela_cmt = linhas.iter().any(|l| {
            matches!(l, Linha::Detalhe(Detalhe { item, campo: Some(c), .. })
                if item == "tabela `clientes`" && c.nome == "comentário" && c.antes == "antigo")
        });
        assert!(tabela_cmt, "{linhas:?}");
    }

    #[test]
    fn filtro_por_nome_e_por_tipo_de_mudanca() {
        let c = comparacao_com_tabelas();
        let so_nome = Filtro { texto: "CLI".into(), mudanca: None };
        let nomes: Vec<String> = arvore(&c, &so_nome)
            .into_iter()
            .filter_map(|l| match l {
                Linha::Objeto { nome, .. } => Some(nome),
                _ => None,
            })
            .collect();
        assert_eq!(nomes, ["clientes", "v_clientes"]);

        let so_criados = Filtro { texto: String::new(), mudanca: Some(Mudanca::Criado) };
        let criados: Vec<String> = arvore(&c, &so_criados)
            .into_iter()
            .filter_map(|l| match l {
                Linha::Objeto { nome, mudanca, .. } => {
                    assert_eq!(mudanca, Mudanca::Criado);
                    Some(nome)
                }
                _ => None,
            })
            .collect();
        assert_eq!(criados, ["novas", "v_clientes"]);
        assert!(
            !arvore(&c, &Filtro { texto: "zzz".into(), mudanca: None })
                .iter()
                .any(|l| matches!(l, Linha::Objeto { .. }))
        );
    }

    #[test]
    fn milhares_de_diferencas_viram_linhas_sem_estourar() {
        // a diferença vem montada direto: passar por `comparar` gastaria o tempo do script
        let mut dif = Diferencas::default();
        for i in 0..3000 {
            dif.tabelas.push(Delta::Criado(tabela(&format!("t{i}"), vec![coluna("id", "int")])));
            dif.tabelas.push(Delta::Removido { item: tabela(&format!("u{i}"), vec![]), destrutivo: true });
        }
        let c = Comparacao { dif, ..Default::default() };
        let linhas = arvore(&c, &Filtro::default());
        let objetos = linhas.iter().filter(|l| matches!(l, Linha::Objeto { .. })).count();
        assert_eq!(objetos, 6000);
        let so_removidos = Filtro { texto: String::new(), mudanca: Some(Mudanca::Removido) };
        assert_eq!(arvore(&c, &so_removidos).iter().filter(|l| matches!(l, Linha::Objeto { .. })).count(), 3000);
    }

    #[test]
    fn classifica_blocos_destrutivos_e_pendentes_do_script() {
        let script = "-- Revise antes de executar: nada foi executado.\n\
                      ALTER TABLE `a` ADD COLUMN `x` int;\n\
                      \n\
                      -- DESTRUTIVO: remove a coluna `t`.`b` e os dados nela\n\
                      -- ALTER TABLE `t`\n\
                      --   DROP COLUMN `b`;\n\
                      -- PENDENTE: depende de alteração comentada\n\
                      -- ALTER TABLE `t`\n\
                      --   ADD INDEX `ix` (`x`);\n\
                      ALTER TABLE `c` ADD COLUMN `y` int;";
        let classes: Vec<Classe> = classificar_script(script).into_iter().map(|(c, _)| c).collect();
        assert_eq!(
            classes,
            [
                Classe::Comentario,
                Classe::Ativo,
                Classe::Comentario,
                Classe::Destrutivo,
                Classe::Destrutivo,
                Classe::Destrutivo,
                Classe::Destrutivo,
                Classe::Destrutivo,
                Classe::Destrutivo,
                Classe::Ativo,
            ]
        );
    }

    #[test]
    fn pendente_sozinho_e_classificado_e_nao_contamina_o_que_vem_depois() {
        let script = "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `t`\n-- ADD INDEX\nALTER TABLE `u`;";
        let classes = classificar_script(script);
        assert_eq!(contar(&classes, Classe::Pendente), 3);
        assert_eq!(classes.last().map(|(c, _)| *c), Some(Classe::Ativo));
    }
}
