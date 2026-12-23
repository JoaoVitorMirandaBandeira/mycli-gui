//! Gera o SQL de um rascunho (`alterar` e `criar`) e a lista de mudanças, cada uma com o que perde.
//! Só texto: quem roda é o usuário, depois de revisar. Nada aqui executa nada.
//!
//! Um `ALTER` tem, nesta ordem: chaves estrangeiras soltas, índices soltos, colunas removidas,
//! colunas alteradas, criadas ou movidas (na ordem do rascunho), índices renomeados e criados,
//! opções da tabela e, por último, `RENAME TO`. Uma FK que muda é solta no primeiro `ALTER` e
//! recriada num segundo, que já usa o nome novo da tabela. Coluna que passa de ou para VIRTUAL é
//! solta no primeiro e recriada no segundo, junto com os índices e FKs que dependem dela. Nenhuma
//! posição do primeiro `ALTER` cita coluna que ele solta.
use std::collections::HashSet;

use super::EdicaoError;
use super::algoritmo::Versao;
use super::rascunho::{Alvo, Rascunho, chave_com, chave_origem, indice_com, tem_auto_increment};
use super::sobras::Item;
use super::validar::validar;
use crate::column_filter::ident;
use crate::schema_diff::{
    Atributo, ChaveEstrangeira, Coluna, ColunaIndice, Indice, Padrao, Tabela, chave_charset, chave_nome,
    colunas_movidas, definicao_chave, definicao_coluna, definicao_indice, drop_indice, mudanca_chave, mudanca_coluna,
    mudanca_indice, texto_sql, troca_charset,
};

/// Uma mudança da lista. `operacao` e os campos de contexto são o que o algoritmo precisa saber.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mudanca {
    pub descricao: String,
    /// Aplicar a mudança apaga dados ou converte valores que podem não caber.
    pub perde_dados: bool,
    pub operacao: Operacao,
    /// A tabela original é InnoDB.
    pub motor_innodb: bool,
    /// A tabela tem índice FULLTEXT (no original ou no rascunho).
    pub tabela_fulltext: bool,
}

/// O que cada mudança faz, com os fatos que o algoritmo usa para escolher o nível.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operacao {
    /// `no_fim`: a coluna é a última do rascunho.
    AdicionarColuna {
        no_fim: bool,
        gerada: bool,
        armazenada: bool,
        auto_incremento: bool,
        padrao_expressao: bool,
    },
    /// `indexada`: a coluna está em índice ou em FK no original.
    RemoverColuna {
        indexada: bool,
    },
    RenomearColuna {
        indexada: bool,
    },
    AlterarColuna {
        tipo: Tipo,
        nulidade: Nulidade,
        padrao: bool,
        gerada: bool,
        collation: bool,
        /// AUTO_INCREMENT ligado ou desligado.
        auto_incremento: bool,
        /// Comentário ou outro atributo extra (ON UPDATE…).
        outro: bool,
        posicao: bool,
    },
    AdicionarIndice {
        primario: bool,
        especial: bool,
    },
    RemoverIndice {
        primario: bool,
    },
    AlterarIndice {
        primario: bool,
        especial: bool,
    },
    RenomearIndice,
    AdicionarChave,
    AlterarChave,
    RemoverChave,
    /// `motor_ou_charset`: motor, conjunto de caracteres ou collation da tabela.
    OpcoesTabela {
        motor_ou_charset: bool,
        comentario: bool,
    },
    RenomearTabela,
}

/// Como o tipo da coluna muda.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tipo {
    Igual,
    /// `VARCHAR(n)` → `VARCHAR(m)` com `m > n`, com o efeito no prefixo de comprimento de `prefixo`.
    VarcharAmpliado {
        prefixo: Prefixo,
    },
    Trocado,
}

/// Se a ampliação de um VARCHAR muda o prefixo de comprimento (1 byte até 255 bytes de valor máximo,
/// 2 acima disso). `Desconhecido` quando o conjunto de caracteres da coluna não é conhecido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefixo {
    Igual,
    Muda,
    Desconhecido,
}

/// Sentido da mudança de nulidade da coluna.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nulidade {
    /// A nulidade não muda.
    Igual,
    /// `NULL` → `NOT NULL`: recusa valores nulos e reconstrói a tabela.
    ParaNaoNulo,
    /// `NOT NULL` → `NULL`: passa a aceitar nulos e reconstrói a tabela sem cópia completa.
    ParaNulo,
}

/// SQL gerado e as mudanças que ele faz. `sql` vazio quando o rascunho não muda nada. `instrucoes`
/// são as mesmas instruções, uma por item, para executar sem separar o texto de novo (um COMMENT
/// com linha em branco não pode virar duas instruções).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alteracao {
    pub sql: String,
    pub instrucoes: Vec<String>,
    pub mudancas: Vec<Mudanca>,
    /// Itens (pelo nome original) que o `ALTER` recria: a definição deles é reescrita, e o que o
    /// modelo não lê se perde (ver `sobras::perdas`).
    pub recriados: Vec<Item>,
}

/// Tabela com as opções do rascunho, para `definicao_coluna` comparar conjunto e collation.
fn tabela_do_rascunho(r: &Rascunho) -> Tabela {
    Tabela {
        nome: r.nome.clone(),
        engine: r.engine.clone(),
        charset: r.charset.clone(),
        collation: r.collation.clone(),
        comentario: r.comentario.clone(),
        colunas: Vec::new(),
        indices: Vec::new(),
        indices_nao_comparados: Vec::new(),
        chaves_estrangeiras: Vec::new(),
    }
}

/// Gera o `ALTER` (ou os dois, quando uma FK precisa ser solta e recriada) que leva `original` ao
/// rascunho. Rascunho inválido não gera SQL.
pub fn alterar(original: &Tabela, rascunho: &Rascunho, versao: Versao) -> Result<Alteracao, EdicaoError> {
    let problemas = validar(rascunho);
    if !problemas.is_empty() {
        return Err(EdicaoError::Invalido(problemas));
    }
    let mut g = Gerador::new(original, rascunho, versao);
    g.colunas()?;
    g.indices()?;
    // Opções antes das FKs: a troca de motor ou de conjunto também conta para copiar a tabela.
    g.opcoes();
    g.chaves()?;
    let instrucoes = g.instrucoes();
    if instrucoes.len() > 1 {
        for m in &mut g.mudancas {
            m.descricao.push_str(
                " (aplicada em duas instruções; a segunda pode falhar depois de a primeira já ter sido aplicada)",
            );
        }
    }
    Ok(Alteracao { sql: instrucoes.join("\n\n"), instrucoes, mudancas: g.mudancas, recriados: g.recriados })
}

/// `CREATE TABLE` do rascunho, com índices e FKs na própria definição. Rascunho inválido não gera SQL.
pub fn criar(r: &Rascunho) -> Result<String, EdicaoError> {
    let problemas = validar(r);
    if !problemas.is_empty() {
        return Err(EdicaoError::Invalido(problemas));
    }
    let nova = tabela_do_rascunho(r);
    let mut defs: Vec<String> = r.colunas.iter().map(|c| definicao_coluna(&c.coluna, &nova, &nova)).collect();
    defs.extend(r.indices.iter().map(|ix| definicao_indice(&indice_sql(ix, r))));
    defs.extend(r.chaves.iter().map(|f| definicao_chave(&chave_sql(f, r, &r.nome))));
    let mut opcoes = Vec::new();
    if !r.engine.is_empty() {
        opcoes.push(format!("ENGINE={}", r.engine));
    }
    if !r.charset.is_empty() {
        opcoes.push(format!("DEFAULT CHARSET={}", r.charset));
    }
    if !r.collation.is_empty() {
        opcoes.push(format!("COLLATE={}", r.collation));
    }
    if !r.comentario.is_empty() {
        opcoes.push(format!("COMMENT={}", texto_sql(&r.comentario)));
    }
    let fim = if opcoes.is_empty() { String::new() } else { format!(" {}", opcoes.join(" ")) };
    Ok(format!("CREATE TABLE {} (\n  {}\n){fim};", ident(&r.nome), defs.join(",\n  ")))
}

/// Índice com nomes atuais, como vai para o SQL.
fn indice_sql(ix: &super::rascunho::IndiceRascunho, r: &Rascunho) -> Indice {
    indice_com(ix, |id| r.nome_coluna(id))
}

/// FK com nomes atuais. `tabela_original` é o nome da tabela antes da edição: FK que aponta para
/// ela aponta para o nome novo, porque o `RENAME TO` acontece antes da recriação.
fn chave_sql(f: &super::rascunho::ChaveRascunho, r: &Rascunho, tabela_original: &str) -> ChaveEstrangeira {
    let tabela_ref = if f.tabela_ref == tabela_original { r.nome.as_str() } else { f.tabela_ref.as_str() };
    chave_com(f, |id| r.nome_coluna(id), |a| alvo_nome(r, a), tabela_ref)
}

fn alvo_nome(r: &Rascunho, a: &Alvo) -> String {
    match a {
        Alvo::Propria(id) => r.nome_coluna(*id),
        Alvo::Externa(nome) => nome.clone(),
    }
}

/// Posição da coluna `idx` no rascunho: `FIRST` ou `AFTER` da coluna anterior, pelo nome novo.
fn posicao(r: &Rascunho, idx: usize) -> String {
    if idx == 0 { " FIRST".into() } else { format!(" AFTER {}", ident(&r.colunas[idx - 1].coluna.nome)) }
}

/// Posição para o primeiro `ALTER`: volta até a coluna anterior que não é recriada (essa ainda é
/// solta ali), ou `FIRST`. A segunda instrução põe a coluna recriada no lugar dela.
fn posicao_segura(r: &Rascunho, idx: usize, recriadas: &HashSet<usize>) -> String {
    match (0..idx).rev().find(|&i| !recriadas.contains(&r.colunas[i].id)) {
        Some(i) => format!(" AFTER {}", ident(&r.colunas[i].coluna.nome)),
        None => " FIRST".into(),
    }
}

fn alter(tabela: &str, clausulas: &[String]) -> String {
    format!("ALTER TABLE {}\n  {};", ident(tabela), clausulas.join(",\n  "))
}

/// Estado de geração de uma coluna: comum, VIRTUAL ou STORED.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Geracao {
    Comum,
    Virtual,
    Armazenada,
}

fn geracao(c: &Coluna) -> Geracao {
    match &c.gerada {
        None => Geracao::Comum,
        Some(g) if g.armazenada => Geracao::Armazenada,
        Some(_) => Geracao::Virtual,
    }
}

/// Troca que envolve VIRTUAL (VIRTUAL↔STORED ou VIRTUAL↔comum): o servidor não a faz com MODIFY,
/// então a coluna é solta e recriada. STORED↔comum e VIRTUAL→VIRTUAL com outra expressão vão por MODIFY.
fn recria_virtual(antiga: &Coluna, nova: &Coluna) -> bool {
    let (a, b) = (geracao(antiga), geracao(nova));
    a != b && (a == Geracao::Virtual || b == Geracao::Virtual)
}

/// Sustenta: o índice começa pelas colunas da FK (mesma ordem, prefixo).
fn sustenta(indice: &[ColunaIndice], colunas: &[String]) -> bool {
    colunas.len() <= indice.len() && colunas.iter().zip(indice).all(|(c, i)| chave_nome(c) == chave_nome(&i.nome))
}

/// `VARCHAR(antes)` → `VARCHAR(depois)` no conjunto de `bytes` por caractere (pior caso). O prefixo
/// de comprimento é de 1 byte até 255 bytes de valor máximo e de 2 acima disso: a ampliação muda o
/// prefixo só quando o máximo passa de 255 bytes. `None` se não é um aumento de VARCHAR;
/// `Desconhecido` se `bytes` é `None` (conjunto que o editor não conhece).
fn prefixo_varchar(antes: &str, depois: &str, bytes: Option<u64>) -> Option<Prefixo> {
    let tamanho = |t: &str| -> Option<u64> {
        let t = t.trim().to_ascii_lowercase();
        let dentro = t.strip_prefix("varchar(")?.split(')').next()?;
        dentro.trim().parse().ok()
    };
    let (a, d) = (tamanho(antes)?, tamanho(depois)?);
    if d <= a {
        return None;
    }
    let Some(b) = bytes else { return Some(Prefixo::Desconhecido) };
    Some(if a * b <= 255 && d * b > 255 { Prefixo::Muda } else { Prefixo::Igual })
}

/// Bytes por caractere, pelo pior caso, do conjunto `charset` (sem a collation). `None` quando o
/// conjunto não está na lista: aí o editor não sabe o tamanho em bytes.
pub(super) fn bytes_por_caractere(charset: &str) -> Option<u64> {
    match charset.to_ascii_lowercase().as_str() {
        "latin1" | "ascii" | "binary" => Some(1),
        "ucs2" | "gbk" | "big5" | "sjis" | "cp932" | "euckr" => Some(2),
        "utf8" | "utf8mb3" | "ujis" | "eucjpms" => Some(3),
        "utf8mb4" | "utf16" | "utf16le" | "utf32" | "gb18030" => Some(4),
        _ => None,
    }
}

/// Mudança que comprovadamente não faz o servidor copiar a tabela (ver `algoritmo`). Se uma coluna
/// de FK é renomeada num `ALTER` que tem qualquer mudança fora desta lista, a FK é recriada: o
/// servidor recusa renomear coluna de FK quando o `ALTER` copia a tabela.
fn nao_copia(op: &Operacao) -> bool {
    match op {
        Operacao::RenomearColuna { .. }
        | Operacao::RemoverColuna { .. }
        | Operacao::RenomearIndice
        | Operacao::RemoverChave
        | Operacao::RenomearTabela => true,
        Operacao::AdicionarColuna { gerada, armazenada, auto_incremento, padrao_expressao, .. } => {
            !(*gerada && *armazenada) && !*auto_incremento && !*padrao_expressao
        }
        Operacao::AlterarColuna { tipo, gerada, collation, auto_incremento, .. } => {
            matches!(tipo, Tipo::Igual | Tipo::VarcharAmpliado { prefixo: Prefixo::Igual })
                && !*gerada
                && !*collation
                && !*auto_incremento
        }
        Operacao::AdicionarIndice { primario, especial } | Operacao::AlterarIndice { primario, especial } => {
            !*primario && !*especial
        }
        Operacao::RemoverIndice { primario } => !*primario,
        Operacao::OpcoesTabela { motor_ou_charset, .. } => !*motor_ou_charset,
        Operacao::AdicionarChave | Operacao::AlterarChave => false,
    }
}

fn especial(tipo: &str) -> bool {
    matches!(tipo.to_ascii_uppercase().as_str(), "FULLTEXT" | "SPATIAL")
}

/// Tipo de índice que vale na comparação: vazio é `BTREE`.
fn tipo_indice_efetivo(tipo: &str) -> &str {
    if tipo.is_empty() { "BTREE" } else { tipo }
}

/// Índice com o tipo efetivo, para comparar com o original.
fn indice_efetivo(ix: &Indice) -> Indice {
    Indice { tipo: tipo_indice_efetivo(&ix.tipo).into(), ..ix.clone() }
}

fn em_indice_ou_chave(orig: &Tabela, nome: &str) -> bool {
    let chave = chave_nome(nome);
    orig.indices.iter().any(|ix| ix.colunas.iter().any(|c| chave_nome(&c.nome) == chave))
        || orig.chaves_estrangeiras.iter().any(|f| f.colunas.iter().any(|c| chave_nome(c) == chave))
}

fn descreve(nome: &str, attrs: &[Atributo], movida: bool) -> String {
    let mut partes: Vec<String> = attrs.iter().map(|a| format!("{}: {} → {}", a.nome, a.antes, a.depois)).collect();
    if movida {
        partes.push("muda de posição".into());
    }
    format!("altera a coluna `{nome}`: {}", partes.join("; "))
}

/// Estado da geração: as cláusulas de cada parte do `ALTER` e as mudanças.
struct Gerador<'a> {
    orig: &'a Tabela,
    r: &'a Rascunho,
    versao: Versao,
    fulltext: bool,
    mudancas: Vec<Mudanca>,
    /// Colunas originais (minúsculas) que são recriadas: VIRTUAL que muda de forma.
    recriadas: HashSet<String>,
    /// `id`s do rascunho das colunas recriadas.
    recriadas_ids: HashSet<usize>,
    /// Colunas originais (minúsculas) cujo tipo, collation, geração ou nulidade (NULL→NOT NULL) mudam.
    mexidas: HashSet<String>,
    /// Itens que o `ALTER` recria (definição reescrita, ou solta e criada de novo).
    recriados: Vec<Item>,
    /// Índices originais (minúsculos) que saem ou mudam de definição.
    indices_mudados: HashSet<String>,
    solta_fk: Vec<String>,
    solta_indice: Vec<String>,
    solta_coluna: Vec<String>,
    altera_coluna: Vec<String>,
    renomeia_indice: Vec<String>,
    cria_indice: Vec<String>,
    cria_chave: Vec<String>,
    /// Cláusulas da segunda instrução: colunas e índices recriados.
    recria_depois: Vec<String>,
    opcoes: Vec<String>,
    renomeia_tabela: Option<String>,
}

impl<'a> Gerador<'a> {
    fn new(orig: &'a Tabela, r: &'a Rascunho, versao: Versao) -> Gerador<'a> {
        let fulltext = orig.indices.iter().any(|ix| ix.tipo.eq_ignore_ascii_case("FULLTEXT"))
            || r.indices.iter().any(|ix| ix.tipo.eq_ignore_ascii_case("FULLTEXT"));
        Gerador {
            orig,
            r,
            versao,
            fulltext,
            mudancas: Vec::new(),
            recriadas: HashSet::new(),
            recriadas_ids: HashSet::new(),
            mexidas: HashSet::new(),
            recriados: Vec::new(),
            indices_mudados: HashSet::new(),
            solta_fk: Vec::new(),
            solta_indice: Vec::new(),
            solta_coluna: Vec::new(),
            altera_coluna: Vec::new(),
            renomeia_indice: Vec::new(),
            cria_indice: Vec::new(),
            cria_chave: Vec::new(),
            recria_depois: Vec::new(),
            opcoes: Vec::new(),
            renomeia_tabela: None,
        }
    }

    fn muda(&mut self, descricao: String, perde_dados: bool, operacao: Operacao) {
        let motor_innodb = self.orig.engine.eq_ignore_ascii_case("InnoDB");
        self.mudancas.push(Mudanca { descricao, perde_dados, operacao, motor_innodb, tabela_fulltext: self.fulltext });
    }

    fn recriada(&self, id: usize) -> bool {
        self.recriadas.contains(&chave_nome(&chave_origem(self.r, id)))
    }

    fn mexida(&self, id: usize) -> bool {
        self.mexidas.contains(&chave_nome(&chave_origem(self.r, id)))
    }

    fn colunas(&mut self) -> Result<(), EdicaoError> {
        let (orig, r) = (self.orig, self.r);
        let nova = tabela_do_rascunho(r);
        // Colunas originais sem correspondente no rascunho saem.
        for c in &orig.colunas {
            if !r.colunas.iter().any(|d| d.origem.as_deref() == Some(c.nome.as_str())) {
                let indexada = em_indice_ou_chave(orig, &c.nome);
                self.solta_coluna.push(format!("DROP COLUMN {}", ident(&c.nome)));
                self.muda(
                    format!("remove a coluna `{}` e os dados nela", c.nome),
                    true,
                    Operacao::RemoverColuna { indexada },
                );
            }
        }
        // Colunas que trocam de forma VIRTUAL: decididas antes do laço, para as posições respeitarem
        // quais colunas o primeiro `ALTER` solta.
        for c in &r.colunas {
            let Some(o) = c.origem.as_deref() else { continue };
            let Some(antiga) = orig.colunas.iter().find(|x| x.nome == o) else { continue };
            if recria_virtual(antiga, &c.coluna) {
                self.recriadas.insert(chave_nome(o));
                self.recriadas_ids.insert(c.id);
            }
        }
        // Colunas do rascunho com a ordem nova, pelo nome original, para ver quais mudaram de lugar.
        let mapeadas: Vec<Coluna> = r
            .colunas
            .iter()
            .filter_map(|c| c.origem.as_ref().map(|o| Coluna { nome: o.clone(), ..c.coluna.clone() }))
            .collect();
        let movidas = colunas_movidas(&orig.colunas, &mapeadas);
        // Conjunto que a tabela terá: o do rascunho se só ele mudou; senão, a collation do rascunho.
        let charset_mudou = !r.charset.is_empty() && chave_charset(&r.charset) != chave_charset(&orig.charset);
        let collation_mudou = !r.collation.is_empty() && chave_charset(&r.collation) != chave_charset(&orig.collation);
        let alvo_tabela = if charset_mudou && !collation_mudou { r.charset.as_str() } else { r.collation.as_str() };

        for (idx, c) in r.colunas.iter().enumerate() {
            let Some(o) = c.origem.as_deref() else {
                let pos = posicao_segura(r, idx, &self.recriadas_ids);
                self.coluna_nova(idx, &pos);
                continue;
            };
            let antiga = orig
                .colunas
                .iter()
                .find(|x| x.nome == o)
                .ok_or_else(|| EdicaoError::OrigemDesconhecida(o.to_string()))?;
            let attrs = mudanca_coluna(antiga, &c.coluna).unwrap_or_default();
            let renomeada = c.coluna.nome != o;
            let movida = movidas.contains(&chave_nome(o));
            if attrs.is_empty() && !renomeada && !movida {
                continue;
            }
            let tem = |nome: &str| attrs.iter().any(|a| a.nome == nome);
            let auto_incremento = tem_auto_increment(&antiga.extra) != tem_auto_increment(&c.coluna.extra);
            // Collation que some (None) herda o padrão da tabela no novo `ALTER`. Se só o conjunto
            // de caracteres mudou, o padrão novo é o desse conjunto; senão, é a collation do rascunho.
            let collation_perde = match (&antiga.collation, &c.coluna.collation) {
                (Some(a), Some(b)) => troca_charset(Some(a), Some(b)),
                (Some(a), None) => alvo_tabela.is_empty() || troca_charset(Some(a), Some(alvo_tabela)),
                _ => false,
            };
            let perde = attrs.iter().any(|a| a.destrutivo) || collation_perde;
            if tem("tipo") || tem("collation") || tem("expressão gerada") || (antiga.nulo && !c.coluna.nulo) {
                self.mexidas.insert(chave_nome(o));
            }
            let tipo = if tem("tipo") {
                // conjunto da coluna: o da collation antiga; sem collation, o padrão da tabela
                let conjunto =
                    antiga.collation.as_deref().map_or(orig.charset.as_str(), |c| c.split('_').next().unwrap_or(""));
                match prefixo_varchar(&antiga.tipo, &c.coluna.tipo, bytes_por_caractere(conjunto)) {
                    Some(prefixo) => Tipo::VarcharAmpliado { prefixo },
                    None => Tipo::Trocado,
                }
            } else {
                Tipo::Igual
            };
            let nulidade = if !tem("nulo") {
                Nulidade::Igual
            } else if c.coluna.nulo {
                Nulidade::ParaNulo
            } else {
                Nulidade::ParaNaoNulo
            };
            let operacao = Operacao::AlterarColuna {
                tipo,
                nulidade,
                padrao: tem("padrão"),
                gerada: tem("expressão gerada"),
                collation: tem("collation"),
                auto_incremento,
                outro: tem("comentário") || (tem("extra") && !auto_incremento),
                posicao: movida,
            };
            let indexada = em_indice_ou_chave(orig, o);

            if self.recriadas_ids.contains(&c.id) {
                // DROP + ADD: a coluna volta na segunda instrução, na posição do rascunho.
                self.recriados.push(Item::Coluna(o.to_string()));
                self.solta_coluna.push(format!("DROP COLUMN {}", ident(o)));
                self.recria_depois.push(format!(
                    "ADD COLUMN {}{}",
                    definicao_coluna(&c.coluna, &nova, orig),
                    posicao(r, idx)
                ));
                if renomeada {
                    let operacao = Operacao::RenomearColuna { indexada };
                    self.muda(format!("renomeia a coluna `{o}` para `{}`", c.coluna.nome), false, operacao);
                }
                // Sempre há DROP COLUMN aqui, então os dados da coluna saem.
                self.muda(descreve(&c.coluna.nome, &attrs, movida), true, operacao);
                continue;
            }

            if renomeada {
                let operacao = Operacao::RenomearColuna { indexada };
                self.muda(format!("renomeia a coluna `{o}` para `{}`", c.coluna.nome), false, operacao);
            }
            if !attrs.is_empty() || movida {
                self.muda(descreve(&c.coluna.nome, &attrs, movida), perde, operacao);
            }
            let def = definicao_coluna(&c.coluna, &nova, orig);
            let pos_sql = if movida { posicao_segura(r, idx, &self.recriadas_ids) } else { String::new() };
            if renomeada && attrs.is_empty() && !movida && self.versao.suporta_rename_coluna() {
                self.altera_coluna.push(format!("RENAME COLUMN {} TO {}", ident(o), ident(&c.coluna.nome)));
            } else if renomeada {
                self.recriados.push(Item::Coluna(o.to_string()));
                self.altera_coluna.push(format!("CHANGE COLUMN {} {}{}", ident(o), def, pos_sql));
            } else {
                self.recriados.push(Item::Coluna(o.to_string()));
                self.altera_coluna.push(format!("MODIFY COLUMN {}{}", def, pos_sql));
            }
        }
        Ok(())
    }

    fn coluna_nova(&mut self, idx: usize, pos: &str) {
        let r = self.r;
        let c = &r.colunas[idx];
        let gerada = c.coluna.gerada.as_ref();
        let operacao = Operacao::AdicionarColuna {
            no_fim: idx + 1 == r.colunas.len(),
            gerada: gerada.is_some(),
            armazenada: gerada.is_some_and(|g| g.armazenada),
            auto_incremento: tem_auto_increment(&c.coluna.extra),
            padrao_expressao: matches!(c.coluna.padrao, Some(Padrao::Expressao(_))),
        };
        let nova = tabela_do_rascunho(r);
        self.muda(format!("adiciona a coluna `{}` ({})", c.coluna.nome, c.coluna.tipo), false, operacao);
        self.altera_coluna.push(format!("ADD COLUMN {}{}", definicao_coluna(&c.coluna, &nova, self.orig), pos));
    }

    fn indices(&mut self) -> Result<(), EdicaoError> {
        let (orig, r) = (self.orig, self.r);
        for ix in &orig.indices {
            if !r.indices.iter().any(|d| d.origem.as_deref() == Some(ix.nome.as_str())) {
                self.indices_mudados.insert(chave_nome(&ix.nome));
                self.solta_indice.push(drop_indice(ix));
                let operacao = Operacao::RemoverIndice { primario: ix.nome == "PRIMARY" };
                self.muda(format!("remove o índice `{}`", ix.nome), false, operacao);
            }
        }
        for d in &r.indices {
            let sql = indice_sql(d, r);
            let toca = d.colunas.iter().any(|c| self.recriada(c.coluna));
            let definicao = format!("ADD {}", definicao_indice(&sql));
            match d.origem.as_deref() {
                None => {
                    let primario = d.nome == "PRIMARY";
                    self.destino_indice(toca, definicao);
                    let operacao = Operacao::AdicionarIndice { primario, especial: especial(&d.tipo) };
                    self.muda(format!("adiciona o índice `{}`", d.nome), false, operacao);
                }
                Some(o) => {
                    let antigo = orig
                        .indices
                        .iter()
                        .find(|x| x.nome == o)
                        .ok_or_else(|| EdicaoError::OrigemDesconhecida(o.to_string()))?;
                    let attrs = mudanca_indice(
                        &indice_efetivo(antigo),
                        &indice_efetivo(&indice_com(d, |id| chave_origem(r, id))),
                    );
                    let renomeado = d.nome != antigo.nome;
                    let primario = antigo.nome == "PRIMARY" || d.nome == "PRIMARY";
                    let toca = toca || antigo.colunas.iter().any(|c| self.recriadas.contains(&chave_nome(&c.nome)));
                    // Renomear chave primária não é RENAME INDEX: vira DROP + ADD.
                    let renomeia_pk = renomeado && primario;
                    if attrs.is_none() && !toca && !renomeia_pk {
                        if renomeado && self.versao.suporta_rename_index() {
                            self.renomeia_indice.push(format!(
                                "RENAME INDEX {} TO {}",
                                ident(&antigo.nome),
                                ident(&d.nome)
                            ));
                            let operacao = Operacao::RenomearIndice;
                            self.muda(
                                format!("renomeia o índice `{}` para `{}`", antigo.nome, d.nome),
                                false,
                                operacao,
                            );
                        } else if renomeado {
                            // MariaDB anterior ao 10.5.2 não tem RENAME INDEX: solta e cria de novo.
                            self.indices_mudados.insert(chave_nome(&antigo.nome));
                            self.recriados.push(Item::Indice(antigo.nome.clone()));
                            self.solta_indice.push(drop_indice(antigo));
                            self.cria_indice.push(definicao);
                            let operacao = Operacao::RenomearIndice;
                            self.muda(
                                format!("renomeia o índice `{}` para `{}`", antigo.nome, d.nome),
                                false,
                                operacao,
                            );
                        }
                        continue;
                    }
                    // Mudou de definição (ou depende de coluna recriada): solta e cria de novo.
                    self.indices_mudados.insert(chave_nome(&antigo.nome));
                    self.recriados.push(Item::Indice(antigo.nome.clone()));
                    self.solta_indice.push(drop_indice(antigo));
                    self.destino_indice(toca, definicao);
                    let especial_ = especial(&d.tipo) || especial(&antigo.tipo);
                    let operacao = Operacao::AlterarIndice { primario, especial: especial_ };
                    self.muda(format!("altera o índice `{}`", d.nome), false, operacao);
                }
            }
        }
        Ok(())
    }

    fn destino_indice(&mut self, depois: bool, clausula: String) {
        if depois {
            self.recria_depois.push(clausula);
        } else {
            self.cria_indice.push(clausula);
        }
    }

    fn chaves(&mut self) -> Result<(), EdicaoError> {
        let (orig, r) = (self.orig, self.r);
        for o in &orig.chaves_estrangeiras {
            if !r.chaves.iter().any(|d| d.origem.as_deref() == Some(o.nome.as_str())) {
                self.solta_fk.push(format!("DROP FOREIGN KEY {}", ident(&o.nome)));
                self.muda(format!("remove a chave estrangeira `{}`", o.nome), false, Operacao::RemoverChave);
            }
        }
        // Primeira passada: quais FKs mudam por si. A de coluna renomeada depende do resto do ALTER.
        let mut recria_por_si: Vec<bool> = Vec::new();
        let mut renomeia_coluna: Vec<bool> = Vec::new();
        for d in &r.chaves {
            let Some(o) = d.origem.as_deref() else {
                recria_por_si.push(true);
                renomeia_coluna.push(false);
                continue;
            };
            let antiga = orig
                .chaves_estrangeiras
                .iter()
                .find(|x| x.nome == o)
                .ok_or_else(|| EdicaoError::OrigemDesconhecida(o.to_string()))?;
            // Comparada com as colunas pelo nome original, para renomear não contar como mudança.
            let em_origem = chave_com(
                d,
                |id| chave_origem(r, id),
                |a| match a {
                    Alvo::Propria(id) => chave_origem(r, *id),
                    Alvo::Externa(nome) => nome.clone(),
                },
                &d.tabela_ref,
            );
            let mudou = mudanca_chave(antiga, &em_origem).is_some();
            let renomeada = d.nome != antiga.nome;
            let mexe_coluna = antiga.colunas.iter().any(|n| self.mexidas.contains(&chave_nome(n)))
                || d.colunas_ref.iter().any(|a| matches!(a, Alvo::Propria(id) if self.mexida(*id)));
            // Índice que sustenta a FK (do lado de cá ou, na FK para a própria tabela, do lado do pai) mudou.
            let apoio = orig.indices.iter().any(|ix| {
                self.indices_mudados.contains(&chave_nome(&ix.nome))
                    && (sustenta(&ix.colunas, &antiga.colunas)
                        || (antiga.tabela_ref == orig.nome && sustenta(&ix.colunas, &antiga.colunas_ref)))
            });
            let recriada = antiga.colunas.iter().any(|n| self.recriadas.contains(&chave_nome(n)))
                || d.colunas.iter().any(|&id| self.recriada(id))
                || d.colunas_ref.iter().any(|a| matches!(a, Alvo::Propria(id) if self.recriada(*id)));
            let renomeou =
                |id: usize| r.coluna(id).is_some_and(|c| c.origem.as_deref().is_some_and(|x| x != c.coluna.nome));
            let renomeou_coluna = d.colunas.iter().any(|&id| renomeou(id))
                || d.colunas_ref.iter().any(|a| matches!(a, Alvo::Propria(id) if renomeou(*id)));
            recria_por_si.push(mudou || renomeada || mexe_coluna || apoio || recriada);
            renomeia_coluna.push(renomeou_coluna);
        }
        // Qualquer mudança que copie a tabela, ou uma FK nova ou recriada, faz o ALTER copiar.
        let copia_no_alter = self.mudancas.iter().any(|m| !nao_copia(&m.operacao)) || recria_por_si.iter().any(|&b| b);
        // Segunda passada: na ordem do rascunho, cria as mudanças.
        for (idx, d) in r.chaves.iter().enumerate() {
            let recria = recria_por_si[idx] || (renomeia_coluna[idx] && copia_no_alter);
            if !recria {
                continue;
            }
            let clausula = format!("ADD {}", definicao_chave(&chave_sql(d, r, &orig.nome)));
            match d.origem.as_deref() {
                None => {
                    self.cria_chave.push(clausula);
                    self.muda(format!("adiciona a chave estrangeira `{}`", d.nome), false, Operacao::AdicionarChave);
                }
                Some(o) => {
                    self.recriados.push(Item::Chave(o.to_string()));
                    self.solta_fk.push(format!("DROP FOREIGN KEY {}", ident(o)));
                    self.cria_chave.push(clausula);
                    self.muda(format!("troca a chave estrangeira `{o}`"), false, Operacao::AlterarChave);
                }
            }
        }
        Ok(())
    }

    fn opcoes(&mut self) {
        let (orig, r) = (self.orig, self.r);
        let motor = !r.engine.is_empty() && !r.engine.eq_ignore_ascii_case(&orig.engine);
        let charset = !r.charset.is_empty() && chave_charset(&r.charset) != chave_charset(&orig.charset);
        let collation = !r.collation.is_empty() && chave_charset(&r.collation) != chave_charset(&orig.collation);
        let comentario = r.comentario != orig.comentario;
        let mut trocas = Vec::new();
        if motor {
            self.opcoes.push(format!("ENGINE={}", r.engine));
            trocas.push(format!("motor {} → {}", orig.engine, r.engine));
        }
        if charset {
            self.opcoes.push(format!("DEFAULT CHARSET={}", r.charset));
            trocas.push(format!("conjunto {} → {}", orig.charset, r.charset));
        }
        if collation {
            self.opcoes.push(format!("COLLATE={}", r.collation));
            trocas.push(format!("collation {} → {}", orig.collation, r.collation));
        }
        if comentario {
            self.opcoes.push(format!("COMMENT={}", texto_sql(&r.comentario)));
            trocas.push("comentário da tabela".into());
        }
        if !trocas.is_empty() {
            let operacao = Operacao::OpcoesTabela { motor_ou_charset: motor || charset || collation, comentario };
            self.muda(format!("altera as opções da tabela: {}", trocas.join("; ")), false, operacao);
        }
        if r.nome != orig.nome {
            self.renomeia_tabela = Some(format!("RENAME TO {}", ident(&r.nome)));
            self.muda(format!("renomeia a tabela `{}` para `{}`", orig.nome, r.nome), false, Operacao::RenomearTabela);
        }
    }

    /// As cláusulas em duas instruções. A segunda existe quando há FK solta e FK nova (ou coluna
    /// e índice recriados), ou quando há `RENAME TO` e FK nova: a FK nova cita o nome novo da
    /// tabela, que só existe depois do `RENAME`.
    fn instrucoes(&self) -> Vec<String> {
        let mut primeira: Vec<String> = Vec::new();
        primeira.extend(self.solta_fk.iter().cloned());
        primeira.extend(self.solta_indice.iter().cloned());
        primeira.extend(self.solta_coluna.iter().cloned());
        primeira.extend(self.altera_coluna.iter().cloned());
        primeira.extend(self.renomeia_indice.iter().cloned());
        primeira.extend(self.cria_indice.iter().cloned());
        let separa = !self.solta_fk.is_empty()
            || !self.recria_depois.is_empty()
            || (self.renomeia_tabela.is_some() && !self.cria_chave.is_empty());
        if !separa {
            primeira.extend(self.cria_chave.iter().cloned());
        }
        primeira.extend(self.opcoes.iter().cloned());
        if let Some(renomeia) = &self.renomeia_tabela {
            primeira.push(renomeia.clone());
        }
        let mut segunda: Vec<String> = self.recria_depois.clone();
        if separa {
            segunda.extend(self.cria_chave.iter().cloned());
        }
        let mut partes = Vec::new();
        if !primeira.is_empty() {
            partes.push(alter(&self.orig.nome, &primeira));
        }
        if !segunda.is_empty() {
            partes.push(alter(&self.r.nome, &segunda));
        }
        partes
    }
}

#[cfg(test)]
mod tests {
    use super::super::algoritmo::{Nivel, Versao, algoritmo};
    use super::super::rascunho::{ChaveRascunho, ColunaIndiceRascunho, ColunaRascunho, IndiceRascunho};
    use super::*;
    use crate::schema_diff::ColunaGerada;
    use crate::schema_diff::testes::{chave, coluna, indice, tabela};

    fn base() -> Tabela {
        let mut t = tabela("t", vec![coluna("id", "int"), coluna("nome", "varchar(80)")]);
        t.colunas[0].nulo = false;
        t.indices = vec![indice("PRIMARY", true, &["id"])];
        t
    }

    fn alteracao(original: &Tabela, r: &Rascunho) -> Alteracao {
        match alterar(original, r, Versao::mysql(8, 4, 0)) {
            Ok(a) => a,
            Err(e) => panic!("{e:?}"),
        }
    }

    fn sql_de(original: &Tabela, r: &Rascunho) -> String {
        alteracao(original, r).sql
    }

    /// Coluna pelo nome original, porque o nome atual muda na edição.
    fn coluna_do<'a>(r: &'a mut Rascunho, origem: &str) -> &'a mut ColunaRascunho {
        r.colunas.iter_mut().find(|c| c.origem.as_deref() == Some(origem)).expect("coluna do teste")
    }

    fn partes(sql: &str) -> Vec<&str> {
        sql.split("\n\n").collect()
    }

    #[test]
    fn rascunho_sem_edicao_gera_sql_vazio() {
        let mut t = tabela("pedidos", vec![coluna("id", "int"), coluna("total", "decimal(10,2)")]);
        t.colunas[0].extra = "auto_increment".into();
        t.colunas[0].nulo = false;
        t.colunas[1].collation = Some("utf8mb4_general_ci".into());
        t.colunas[1].gerada = Some(ColunaGerada { expressao: "`id` * 2".into(), armazenada: true });
        t.colunas[1].extra = "STORED GENERATED on update current_timestamp()".into();
        t.indices = vec![indice("PRIMARY", true, &["id"])];
        t.chaves_estrangeiras = vec![chave("fk_x", &["id"], "outra", &["id"])];
        let a = alterar(&t, &Rascunho::de(&t), Versao::mysql(8, 4, 0)).unwrap();
        assert_eq!(a.sql, "");
        assert!(a.mudancas.is_empty());
    }

    #[test]
    fn rascunho_sem_edicao_aceita_barra_no_meio_de_texto_de_expressao() {
        // `'\\d+'` tem barra, mas não antes da aspa de fechamento: não é ambíguo.
        let mut t = tabela("t", vec![coluna("x", "varchar(20)"), coluna("g", "int")]);
        t.colunas[1].gerada = Some(ColunaGerada { expressao: "regexp_like(`x`,'\\\\d+')".into(), armazenada: false });
        let a = alterar(&t, &Rascunho::de(&t), Versao::mysql(8, 4, 0)).unwrap();
        assert_eq!(a.sql, "");
    }

    #[test]
    fn renomear_e_mudar_o_tipo_da_mesma_coluna_e_copia() {
        let t = base();
        let mut r = Rascunho::de(&t);
        let c = coluna_do(&mut r, "nome");
        c.coluna.nome = "titulo".into();
        c.coluna.tipo = "varchar(200)".into();
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert_eq!(a.sql, "ALTER TABLE `t`\n  CHANGE COLUMN `nome` `titulo` varchar(200) NULL;");
        assert_eq!(a.mudancas.len(), 2);
        assert!(!a.mudancas.iter().any(|m| m.perde_dados));
        assert!(!a.sql.contains("DROP COLUMN"));
    }

    #[test]
    fn trocar_nomes_entre_duas_colunas_usa_dois_rename_no_mesmo_alter() {
        let mut t = base();
        t.colunas.push(coluna("a", "int"));
        t.colunas.push(coluna("b", "int"));
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "a").coluna.nome = "b".into();
        coluna_do(&mut r, "b").coluna.nome = "a".into();
        let sql = sql_de(&t, &r);
        assert!(sql.contains("RENAME COLUMN `a` TO `b`"), "{sql}");
        assert!(sql.contains("RENAME COLUMN `b` TO `a`"), "{sql}");
        assert_eq!(sql.matches("ALTER TABLE").count(), 1, "{sql}");
    }

    #[test]
    fn mover_coluna_vira_modify_after_e_as_outras_ficam() {
        let mut t = tabela("t", vec![coluna("a", "int"), coluna("b", "int"), coluna("c", "int")]);
        t.indices = vec![];
        let mut r = Rascunho::de(&t);
        let pos = r.colunas.iter().position(|c| c.coluna.nome == "c").unwrap();
        let c = r.colunas.remove(pos);
        r.colunas.insert(0, c);
        let sql = sql_de(&t, &r);
        assert_eq!(sql, "ALTER TABLE `t`\n  MODIFY COLUMN `c` int NULL FIRST;");
    }

    #[test]
    fn remover_coluna_usada_em_indice_solta_o_indice_antes_da_coluna() {
        let mut t = base();
        t.colunas.push(coluna("x", "int"));
        t.indices.push(indice("ix_x", false, &["x"]));
        let mut r = Rascunho::de(&t);
        r.colunas.retain(|c| c.coluna.nome != "x");
        r.indices.retain(|ix| ix.nome != "ix_x");
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let p = |trecho: &str| a.sql.find(trecho).unwrap_or_else(|| panic!("falta {trecho} em {}", a.sql));
        assert!(p("DROP INDEX `ix_x`") < p("DROP COLUMN `x`"), "{}", a.sql);
        let removida = a.mudancas.iter().find(|m| m.descricao.contains("`x`")).unwrap();
        assert!(removida.perde_dados);
    }

    #[test]
    fn remover_coluna_ainda_citada_por_indice_e_erro_de_validacao() {
        let mut t = base();
        t.colunas.push(coluna("x", "int"));
        t.indices.push(indice("ix_x", false, &["x"]));
        let mut r = Rascunho::de(&t);
        r.colunas.retain(|c| c.coluna.nome != "x");
        let Err(EdicaoError::Invalido(problemas)) = alterar(&t, &r, Versao::mysql(8, 4, 0)) else {
            panic!("deveria recusar")
        };
        assert!(problemas.iter().any(|p| p.mensagem.contains("não existe mais")), "{problemas:?}");
    }

    #[test]
    fn renomear_coluna_de_indice_nao_mexe_no_indice() {
        let mut t = base();
        t.colunas.push(coluna("x", "int"));
        t.indices.push(indice("ix_x", false, &["x"]));
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "x").coluna.nome = "y".into();
        let sql = sql_de(&t, &r);
        assert_eq!(sql, "ALTER TABLE `t`\n  RENAME COLUMN `x` TO `y`;", "{sql}");
    }

    #[test]
    fn tipo_de_indice_vazio_equivale_a_btree() {
        let mut t = base();
        t.colunas.push(coluna("x", "int"));
        t.indices.push(indice("ix_x", false, &["x"]));
        let mut r = Rascunho::de(&t);
        r.indices.iter_mut().find(|ix| ix.nome == "ix_x").unwrap().tipo.clear();
        assert_eq!(sql_de(&t, &r), "");

        t.indices.iter_mut().find(|ix| ix.nome == "ix_x").unwrap().tipo.clear();
        let mut r = Rascunho::de(&t);
        r.indices.iter_mut().find(|ix| ix.nome == "ix_x").unwrap().tipo = "BTREE".into();
        assert_eq!(sql_de(&t, &r), "");
    }

    #[test]
    fn renomear_coluna_de_fk_com_mudanca_de_tipo_recria_a_fk_em_duas_instrucoes() {
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        t.indices.push(indice("ix_cli", false, &["cli"]));
        t.chaves_estrangeiras = vec![chave("fk_cli", &["cli"], "clientes", &["id"])];
        let mut r = Rascunho::de(&t);
        let c = coluna_do(&mut r, "cli");
        c.coluna.nome = "cliente".into();
        c.coluna.tipo = "bigint".into();
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let p = partes(&a.sql);
        assert_eq!(p.len(), 2, "{}", a.sql);
        assert!(p[0].contains("DROP FOREIGN KEY `fk_cli`"), "{}", a.sql);
        assert!(p[0].contains("CHANGE COLUMN `cli` `cliente` bigint"), "{}", a.sql);
        assert!(p[1].contains("ADD CONSTRAINT `fk_cli` FOREIGN KEY (`cliente`)"), "{}", a.sql);
        assert!(!p[1].contains("DROP"), "{}", a.sql);
    }

    #[test]
    fn renomear_so_coluna_de_fk_nao_recria_a_fk() {
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        t.chaves_estrangeiras = vec![chave("fk_cli", &["cli"], "clientes", &["id"])];
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "cli").coluna.nome = "cliente".into();
        let sql = sql_de(&t, &r);
        assert_eq!(sql, "ALTER TABLE `t`\n  RENAME COLUMN `cli` TO `cliente`;", "{sql}");
    }

    #[test]
    fn renomear_coluna_de_fk_junto_com_troca_de_conjunto_recria_a_fk() {
        // Troca de conjunto copia a tabela (MyISAM ignoraria a FK em silêncio, então não serve).
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        t.chaves_estrangeiras = vec![chave("fk_cli", &["cli"], "clientes", &["id"])];
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "cli").coluna.nome = "cliente".into();
        r.charset = "latin1".into();
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let p = partes(&a.sql);
        assert_eq!(p.len(), 2, "{}", a.sql);
        assert!(p[0].contains("DROP FOREIGN KEY `fk_cli`"), "{}", a.sql);
        assert!(p[1].contains("ADD CONSTRAINT `fk_cli`"), "{}", a.sql);
    }

    #[test]
    fn renomear_coluna_de_fk_junto_com_fk_nova_recria_a_antiga() {
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        t.chaves_estrangeiras = vec![chave("fk_cli", &["cli"], "clientes", &["id"])];
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "cli").coluna.nome = "cliente".into();
        let x = r.adicionar_coluna(coluna("x", "int"));
        r.chaves.push(ChaveRascunho {
            origem: None,
            nome: "fk_x".into(),
            colunas: vec![x],
            tabela_ref: "clientes".into(),
            colunas_ref: vec![Alvo::Externa("id".into())],
            on_delete: String::new(),
            on_update: String::new(),
        });
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let p = partes(&a.sql);
        assert_eq!(p.len(), 2, "{}", a.sql);
        assert!(p[0].contains("DROP FOREIGN KEY `fk_cli`"), "{}", a.sql);
        assert!(p[1].contains("ADD CONSTRAINT `fk_cli`"), "{}", a.sql);
        assert!(p[1].contains("ADD CONSTRAINT `fk_x`"), "{}", a.sql);
    }

    #[test]
    fn fk_para_a_propria_tabela_recria_quando_a_pk_muda() {
        // Pai e filho são a mesma tabela: a FK depende do índice PRIMARY, que sai.
        let mut t = base();
        t.colunas.push(coluna("pai_id", "int"));
        t.chaves_estrangeiras = vec![chave("fk_pai", &["pai_id"], "t", &["id"])];
        let mut r = Rascunho::de(&t);
        let novo = r.adicionar_coluna(coluna("codigo", "int"));
        r.colunas.last_mut().unwrap().coluna.nulo = false;
        r.indices[0].colunas = vec![ColunaIndiceRascunho { coluna: novo, prefixo: None, desc: false }];
        // Sem índice em `id`, a FK recriada não teria onde apontar: o índice único entra no 1º ALTER.
        let id = r.colunas.iter().find(|c| c.origem.as_deref() == Some("id")).unwrap().id;
        r.indices.push(IndiceRascunho {
            origem: None,
            nome: "uq_id".into(),
            unico: true,
            tipo: String::new(),
            colunas: vec![ColunaIndiceRascunho { coluna: id, prefixo: None, desc: false }],
        });
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let p = partes(&a.sql);
        assert_eq!(p.len(), 2, "{}", a.sql);
        assert!(p[0].contains("DROP FOREIGN KEY `fk_pai`"), "{}", a.sql);
        assert!(p[0].contains("ADD UNIQUE INDEX `uq_id` (`id`)"), "{}", a.sql);
        assert!(p[1].contains("ADD CONSTRAINT `fk_pai` FOREIGN KEY (`pai_id`) REFERENCES `t` (`id`)"), "{}", a.sql);
    }

    #[test]
    fn fk_nova_para_a_propria_tabela_com_rename_to_cita_o_nome_novo_na_segunda_instrucao() {
        let mut t = base();
        t.colunas.push(coluna("pai_id", "int"));
        let mut r = Rascunho::de(&t);
        r.nome = "pedidos".into();
        let id = r.colunas.iter().find(|c| c.origem.as_deref() == Some("id")).unwrap().id;
        r.chaves.push(ChaveRascunho {
            origem: None,
            nome: "fk_pai".into(),
            colunas: vec![r.colunas.iter().find(|c| c.origem.as_deref() == Some("pai_id")).unwrap().id],
            tabela_ref: "t".into(),
            colunas_ref: vec![Alvo::Propria(id)],
            on_delete: String::new(),
            on_update: String::new(),
        });
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let p = partes(&a.sql);
        assert_eq!(p.len(), 2, "{}", a.sql);
        assert!(p[0].contains("RENAME TO `pedidos`") && !p[0].contains("ADD CONSTRAINT"), "{}", a.sql);
        assert!(p[1].starts_with("ALTER TABLE `pedidos`"), "{}", a.sql);
        assert!(p[1].contains("REFERENCES `pedidos` (`id`)"), "{}", a.sql);
    }

    #[test]
    fn virtual_para_stored_nao_cita_a_coluna_recriada_no_primeiro_alter() {
        let mut t = base();
        t.colunas.push(coluna("g", "int"));
        t.colunas[2].gerada = Some(ColunaGerada { expressao: "`id` + 1".into(), armazenada: false });
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "g").coluna.gerada = Some(ColunaGerada { expressao: "`id` + 1".into(), armazenada: true });
        r.adicionar_coluna(coluna("n", "int"));
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let p = partes(&a.sql);
        assert_eq!(p.len(), 2, "{}", a.sql);
        assert!(!p[0].contains("AFTER `g`"), "{}", a.sql);
        assert!(p[0].contains("ADD COLUMN `n` int NULL AFTER `nome`"), "{}", a.sql);
        assert!(p[1].contains("ADD COLUMN `g` int AS (`id` + 1) STORED AFTER `nome`"), "{}", a.sql);
    }

    #[test]
    fn troca_de_a_para_b_com_indice_em_cada_uma_nao_mexe_nos_indices() {
        let mut t = base();
        t.colunas.push(coluna("a", "int"));
        t.colunas.push(coluna("b", "int"));
        t.indices.push(indice("ix_a", false, &["a"]));
        t.indices.push(indice("ix_b", false, &["b"]));
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "a").coluna.nome = "b".into();
        coluna_do(&mut r, "b").coluna.nome = "a".into();
        let sql = sql_de(&t, &r);
        assert!(!sql.contains("INDEX"), "{sql}");
        assert_eq!(sql.matches("RENAME COLUMN").count(), 2, "{sql}");
    }

    #[test]
    fn remover_a_e_criar_outra_a_nao_religa_o_indice() {
        let mut t = base();
        t.colunas.push(coluna("a", "int"));
        t.indices.push(indice("ix_a", false, &["a"]));
        let mut r = Rascunho::de(&t);
        r.colunas.retain(|c| c.coluna.nome != "a");
        let nova = r.adicionar_coluna(coluna("a", "int"));
        r.indices[1].colunas[0].coluna = nova;
        let sql = sql_de(&t, &r);
        assert!(sql.contains("DROP INDEX `ix_a`"), "{sql}");
        assert!(sql.contains("ADD INDEX `ix_a` (`a`)"), "{sql}");
        assert!(sql.contains("DROP COLUMN `a`"), "{sql}");
    }

    #[test]
    fn trocar_a_chave_primaria_solta_e_cria_no_mesmo_alter() {
        let t = base();
        let mut r = Rascunho::de(&t);
        let novo = r.adicionar_coluna(coluna("codigo", "int"));
        r.colunas.last_mut().unwrap().coluna.nulo = false;
        r.indices[0].colunas = vec![ColunaIndiceRascunho { coluna: novo, prefixo: None, desc: false }];
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(a.sql.contains("DROP PRIMARY KEY,"), "{}", a.sql);
        assert!(a.sql.contains("ADD PRIMARY KEY (`codigo`)"), "{}", a.sql);
        assert_eq!(a.sql.matches("ALTER TABLE").count(), 1, "{}", a.sql);
        assert!(a.mudancas.iter().any(|m| m.operacao == Operacao::AlterarIndice { primario: true, especial: false }));
    }

    #[test]
    fn pk_renomeada_vira_drop_e_add_sem_rename_index() {
        let t = base();
        let mut r = Rascunho::de(&t);
        r.indices[0].nome = "pk_antiga".into();
        let sql = sql_de(&t, &r);
        assert!(!sql.contains("RENAME INDEX"), "{sql}");
        assert!(sql.contains("DROP PRIMARY KEY,"), "{sql}");
        assert!(sql.contains("ADD UNIQUE INDEX `pk_antiga` (`id`)"), "{sql}");
    }

    #[test]
    fn indice_unico_virando_primary_vira_drop_e_add_sem_rename_index() {
        let mut t = base();
        t.indices = vec![indice("uq", true, &["nome"])];
        let mut r = Rascunho::de(&t);
        r.indices[0].nome = "PRIMARY".into();
        let sql = sql_de(&t, &r);
        assert!(!sql.contains("RENAME INDEX"), "{sql}");
        assert!(sql.contains("DROP INDEX `uq`,"), "{sql}");
        assert!(sql.contains("ADD PRIMARY KEY (`nome`)"), "{sql}");
    }

    #[test]
    fn coluna_gerada_stored_muda_expressao_com_modify_e_virtual_recria_em_duas_instrucoes() {
        let mut t = base();
        t.colunas.push(coluna("g", "int"));
        t.colunas[2].gerada = Some(ColunaGerada { expressao: "`id` + 1".into(), armazenada: true });
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "g").coluna.gerada = Some(ColunaGerada { expressao: "`id` + 2".into(), armazenada: true });
        let sql = sql_de(&t, &r);
        assert_eq!(sql, "ALTER TABLE `t`\n  MODIFY COLUMN `g` int AS (`id` + 2) STORED;", "{sql}");

        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "g").coluna.gerada = Some(ColunaGerada { expressao: "`id` + 1".into(), armazenada: false });
        let sql = sql_de(&t, &r);
        let p = partes(&sql);
        assert_eq!(p.len(), 2, "{sql}");
        assert!(p[0].contains("DROP COLUMN `g`"), "{sql}");
        assert!(p[1].contains("ADD COLUMN `g` int AS (`id` + 1) VIRTUAL"), "{sql}");
    }

    #[test]
    fn virtual_com_outra_expressao_vai_por_modify() {
        let mut t = base();
        t.colunas.push(coluna("g", "int"));
        t.colunas[2].gerada = Some(ColunaGerada { expressao: "`id` + 1".into(), armazenada: false });
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "g").coluna.gerada = Some(ColunaGerada { expressao: "`id` + 2".into(), armazenada: false });
        let sql = sql_de(&t, &r);
        assert_eq!(sql, "ALTER TABLE `t`\n  MODIFY COLUMN `g` int AS (`id` + 2) VIRTUAL;", "{sql}");
    }

    #[test]
    fn not_null_para_null_so_faz_o_modify_sem_recriar_a_fk() {
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        t.colunas[2].nulo = false;
        t.chaves_estrangeiras = vec![chave("fk_cli", &["cli"], "clientes", &["id"])];
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "cli").coluna.nulo = true;
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert_eq!(a.sql, "ALTER TABLE `t`\n  MODIFY COLUMN `cli` int NULL;", "{}", a.sql);
        assert!(
            a.mudancas
                .iter()
                .any(|m| matches!(m.operacao, Operacao::AlterarColuna { nulidade: Nulidade::ParaNulo, .. })),
            "{:?}",
            a.mudancas
        );
    }

    #[test]
    fn nome_com_crase_e_escapado() {
        let mut t = tabela("pe`dido", vec![coluna("cli`e", "int")]);
        t.indices = vec![];
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "cli`e").coluna.tipo = "bigint".into();
        let sql = sql_de(&t, &r);
        assert_eq!(sql, "ALTER TABLE `pe``dido`\n  MODIFY COLUMN `cli``e` bigint NULL;", "{sql}");
    }

    #[test]
    fn comentario_com_aspas_e_barra_invertida_e_escapado() {
        let mut t = base();
        t.colunas[1].comentario = "it's \\ ok".into();
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.tipo = "varchar(90)".into();
        let sql = sql_de(&t, &r);
        assert!(sql.contains("COMMENT 'it''s \\\\ ok'"), "{sql}");
    }

    #[test]
    fn mexer_no_tipo_preserva_collation_on_update_e_comentario() {
        let mut t = base();
        t.colunas[1].collation = Some("utf8mb4_bin".into());
        t.colunas[1].extra = "on update current_timestamp()".into();
        t.colunas[1].comentario = "nome do cliente".into();
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.tipo = "varchar(120)".into();
        let sql = sql_de(&t, &r);
        assert_eq!(
            sql,
            "ALTER TABLE `t`\n  MODIFY COLUMN `nome` varchar(120) COLLATE utf8mb4_bin NULL on update current_timestamp() COMMENT 'nome do cliente';",
            "{sql}"
        );
    }

    #[test]
    fn encolher_tipo_e_not_null_sao_perda_de_dados() {
        let mut t = base();
        t.colunas[1].nulo = true;
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.tipo = "varchar(40)".into();
        coluna_do(&mut r, "nome").coluna.nulo = false;
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let m = &a.mudancas[0];
        assert!(m.perde_dados, "{m:?}");
        assert!(m.descricao.contains("tipo"), "{}", m.descricao);
        assert!(m.descricao.contains("nulo"), "{}", m.descricao);
        assert!(
            matches!(m.operacao, Operacao::AlterarColuna { nulidade: Nulidade::ParaNaoNulo, .. }),
            "{:?}",
            m.operacao
        );
    }

    #[test]
    fn collation_que_some_para_padrao_de_outro_conjunto_perde_dados() {
        let mut t = base();
        t.colunas[1].collation = Some("utf8mb4_general_ci".into());
        let mut r = Rascunho::de(&t);
        r.collation = "latin1_swedish_ci".into();
        coluna_do(&mut r, "nome").coluna.collation = None;
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(a.mudancas.iter().any(|m| m.perde_dados && m.descricao.contains("nome")), "{:?}", a.mudancas);
    }

    #[test]
    fn ligar_auto_increment_e_copia_a_tabela() {
        let t = base();
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "id").coluna.extra = "auto_increment".into();
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert_eq!(a.sql, "ALTER TABLE `t`\n  MODIFY COLUMN `id` int NOT NULL auto_increment;", "{}", a.sql);
        assert_eq!(algoritmo(&a.mudancas, Versao::mysql(8, 4, 0)).nivel, Nivel::CopiaTabela);
    }

    #[test]
    fn renomear_tabela_junto_com_troca_de_fk_usa_o_nome_novo_na_segunda_instrucao() {
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        t.chaves_estrangeiras = vec![chave("fk_cli", &["cli"], "clientes", &["id"])];
        let mut r = Rascunho::de(&t);
        r.nome = "pedidos".into();
        coluna_do(&mut r, "cli").coluna.tipo = "bigint".into();
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        let p = partes(&a.sql);
        assert_eq!(p.len(), 2, "{}", a.sql);
        assert!(p[0].contains("RENAME TO `pedidos`"), "{}", a.sql);
        assert!(p[1].starts_with("ALTER TABLE `pedidos`"), "{}", a.sql);
        assert!(p[1].contains("ADD CONSTRAINT `fk_cli`"), "{}", a.sql);
    }

    #[test]
    fn fk_nova_sem_troca_fica_no_mesmo_alter() {
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        let mut r = Rascunho::de(&t);
        let id = r.colunas.last().unwrap().id;
        r.chaves.push(ChaveRascunho {
            origem: None,
            nome: "fk_novo".into(),
            colunas: vec![id],
            tabela_ref: "clientes".into(),
            colunas_ref: vec![Alvo::Externa("id".into())],
            on_delete: "CASCADE".into(),
            on_update: String::new(),
        });
        let sql = sql_de(&t, &r);
        assert_eq!(
            sql,
            "ALTER TABLE `t`\n  ADD CONSTRAINT `fk_novo` FOREIGN KEY (`cli`) REFERENCES `clientes` (`id`) ON DELETE CASCADE;",
            "{sql}"
        );
    }

    #[test]
    fn criar_gera_create_com_indices_e_fk_inline() {
        let mut r = Rascunho::nova("pedidos");
        r.engine = "InnoDB".into();
        r.charset = "utf8mb4".into();
        r.collation = "utf8mb4_general_ci".into();
        r.comentario = "vendas".into();
        let id = r.adicionar_coluna(coluna("id", "int"));
        r.colunas[0].coluna.extra = "auto_increment".into();
        r.colunas[0].coluna.nulo = false;
        let cli = r.adicionar_coluna(coluna("cliente`id", "int"));
        r.indices.push(IndiceRascunho {
            origem: None,
            nome: "PRIMARY".into(),
            unico: true,
            tipo: String::new(),
            colunas: vec![ColunaIndiceRascunho { coluna: id, prefixo: None, desc: false }],
        });
        r.chaves.push(ChaveRascunho {
            origem: None,
            nome: "fk_cli".into(),
            colunas: vec![cli],
            tabela_ref: "clientes".into(),
            colunas_ref: vec![Alvo::Externa("id".into())],
            on_delete: "RESTRICT".into(),
            on_update: String::new(),
        });
        let sql = criar(&r).unwrap();
        assert!(
            sql.starts_with("CREATE TABLE `pedidos` (\n  `id` int NOT NULL auto_increment,\n  `cliente``id` int NULL"),
            "{sql}"
        );
        assert!(sql.contains("PRIMARY KEY (`id`)"), "{sql}");
        assert!(
            sql.contains(
                "CONSTRAINT `fk_cli` FOREIGN KEY (`cliente``id`) REFERENCES `clientes` (`id`) ON DELETE RESTRICT"
            ),
            "{sql}"
        );
        assert!(
            sql.ends_with(") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci COMMENT='vendas';"),
            "{sql}"
        );
    }

    #[test]
    fn criar_recusa_rascunho_invalido() {
        let mut r = Rascunho::nova("t");
        r.adicionar_coluna(coluna("a", "int, DROP COLUMN b"));
        let Err(EdicaoError::Invalido(problemas)) = criar(&r) else { panic!("deveria recusar") };
        assert!(problemas.iter().any(|p| p.mensagem.contains("vírgula")), "{problemas:?}");
    }

    #[test]
    fn varchar_so_entra_no_lugar_quando_o_prefixo_nao_muda() {
        // latin1 (1 byte por caractere): o prefixo muda só quando o máximo passa de 255 bytes
        let latin1 = bytes_por_caractere("latin1");
        assert_eq!(prefixo_varchar("varchar(80)", "varchar(90)", latin1), Some(Prefixo::Igual));
        assert_eq!(prefixo_varchar("varchar(255)", "varchar(256)", latin1), Some(Prefixo::Muda));
        // utf8mb4 (4 bytes): 63 → 64 passa de 255 bytes; 64 → 70 já estava acima
        let utf8 = bytes_por_caractere("utf8mb4");
        assert_eq!(prefixo_varchar("varchar(63)", "varchar(64)", utf8), Some(Prefixo::Muda));
        assert_eq!(prefixo_varchar("varchar(64)", "varchar(70)", utf8), Some(Prefixo::Igual));
        // conjunto que o editor não conhece: não se sabe
        assert_eq!(
            prefixo_varchar("varchar(80)", "varchar(90)", bytes_por_caractere("cp1252")),
            Some(Prefixo::Desconhecido)
        );
        assert_eq!(prefixo_varchar("varchar(80)", "varchar(40)", latin1), None);
        assert_eq!(prefixo_varchar("int", "varchar(40)", latin1), None);
    }

    #[test]
    fn gerada_padrao_e_comentario_viram_as_flags_certas_da_operacao() {
        let t = base();
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.gerada =
            Some(ColunaGerada { expressao: "upper(`id`)".into(), armazenada: true });
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(
            a.mudancas
                .iter()
                .any(|m| m.perde_dados && matches!(m.operacao, Operacao::AlterarColuna { gerada: true, .. })),
            "{:?}",
            a.mudancas
        );

        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.padrao = Some(Padrao::Texto("vazio".into()));
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(
            a.mudancas.iter().any(|m| matches!(m.operacao, Operacao::AlterarColuna { padrao: true, outro: false, .. })),
            "{:?}",
            a.mudancas
        );

        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.comentario = "novo".into();
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(
            a.mudancas.iter().any(|m| matches!(m.operacao, Operacao::AlterarColuna { outro: true, padrao: false, .. })),
            "{:?}",
            a.mudancas
        );
        assert_eq!(algoritmo(&a.mudancas, Versao::mysql(8, 4, 0)).nivel, Nivel::NoLugar);
    }

    #[test]
    fn comentario_de_coluna_binaria_com_padrao_hex_mantem_o_literal() {
        // `0x0A` lido do servidor é o literal: trocar só o comentário não pode regravá-lo como texto.
        let mut t = tabela("t", vec![coluna("id", "int"), coluna("bin", "varbinary(4)")]);
        t.colunas[1].padrao = Some(Padrao::Expressao("0x0A".into()));
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "bin").coluna.comentario = "novo".into();
        let sql = sql_de(&t, &r);
        assert_eq!(
            sql, "ALTER TABLE `t`\n  MODIFY COLUMN `bin` varbinary(4) NULL DEFAULT 0x0A COMMENT 'novo';",
            "{sql}"
        );
    }

    #[test]
    fn virtual_para_comum_e_comum_para_stored_perdem_dados() {
        // VIRTUAL→comum: DROP + ADD. Comum→STORED: MODIFY que recalcula e sobrescreve os valores.
        let mut t = base();
        t.colunas.push(coluna("g", "int"));
        t.colunas[2].gerada = Some(ColunaGerada { expressao: "`id` + 1".into(), armazenada: false });
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "g").coluna.gerada = None;
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(a.sql.contains("DROP COLUMN `g`"), "{}", a.sql);
        assert!(a.mudancas.iter().any(|m| m.perde_dados && m.descricao.contains("`g`")), "{:?}", a.mudancas);

        let mut t = base();
        t.colunas.push(coluna("g", "int"));
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "g").coluna.gerada = Some(ColunaGerada { expressao: "`id` + 1".into(), armazenada: true });
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(a.sql.contains("MODIFY COLUMN `g` int AS (`id` + 1) STORED"), "{}", a.sql);
        assert!(a.mudancas.iter().any(|m| m.perde_dados && m.descricao.contains("`g`")), "{:?}", a.mudancas);
    }

    #[test]
    fn troca_so_de_conjunto_com_coluna_sem_collation_perde_dados() {
        // A coluna volta à collation padrão, que agora é a do latin1: o texto converte.
        let mut t = base();
        t.charset = "utf8mb4".into();
        t.collation = "utf8mb4_general_ci".into();
        t.colunas[1].collation = Some("utf8mb4_general_ci".into());
        let mut r = Rascunho::de(&t);
        r.charset = "latin1".into();
        coluna_do(&mut r, "nome").coluna.collation = None;
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(a.sql.contains("DEFAULT CHARSET=latin1"), "{}", a.sql);
        assert!(a.mudancas.iter().any(|m| m.perde_dados && m.descricao.contains("nome")), "{:?}", a.mudancas);
    }

    #[test]
    fn algoritmo_do_alter_de_renomear_e_trocar_tipo_fica_em_copia() {
        // latin1: 80 → 300 passa de 255 bytes e muda o prefixo de tamanho
        let mut t = base();
        t.charset = "latin1".into();
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.nome = "titulo".into();
        coluna_do(&mut r, "nome").coluna.tipo = "varchar(300)".into();
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert_eq!(algoritmo(&a.mudancas, Versao::mysql(8, 4, 0)).nivel, Nivel::CopiaTabela);
    }

    #[test]
    fn recriados_listam_so_o_que_o_alter_reescreve() {
        let mut t = base();
        t.indices.push(indice("ix_nome", false, &["nome"]));
        // adicionar coluna não recria nada
        let mut r = Rascunho::de(&t);
        r.adicionar_coluna(coluna("extra", "int"));
        assert!(alteracao(&t, &r).recriados.is_empty());
        // renomear sem outra mudança é RENAME COLUMN: a definição não é reescrita
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.nome = "titulo".into();
        assert!(alteracao(&t, &r).recriados.is_empty());
        // mudar o tipo recria a coluna
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "nome").coluna.tipo = "varchar(90)".into();
        assert_eq!(alteracao(&t, &r).recriados, vec![Item::Coluna("nome".into())]);
        // mudar UNIQUE do índice recria o índice, não a coluna
        let mut r = Rascunho::de(&t);
        r.indices[1].unico = true;
        assert_eq!(alteracao(&t, &r).recriados, vec![Item::Indice("ix_nome".into())]);
    }

    #[test]
    fn ampliar_varchar_so_copia_quando_o_prefixo_muda_no_conjunto_da_coluna() {
        let v = Versao::mysql(8, 4, 0);
        let nivel_de = |charset: &str, de: &str, para: &str| {
            let mut t = base();
            t.charset = charset.into();
            t.colunas[1].tipo = de.into();
            let mut r = Rascunho::de(&t);
            coluna_do(&mut r, "nome").coluna.tipo = para.into();
            algoritmo(&alteracao(&t, &r).mudancas, v).nivel
        };
        // latin1 (1 byte): 80 → 90 fica em 1 byte de prefixo; 255 → 256 passa
        assert_eq!(nivel_de("latin1", "varchar(80)", "varchar(90)"), Nivel::NoLugar);
        assert_eq!(nivel_de("latin1", "varchar(255)", "varchar(256)"), Nivel::CopiaTabela);
        // utf8mb4 (4 bytes): 63 → 64 passa de 255 bytes; 64 → 70 já estava acima
        assert_eq!(nivel_de("utf8mb4", "varchar(63)", "varchar(64)"), Nivel::CopiaTabela);
        assert_eq!(nivel_de("utf8mb4", "varchar(64)", "varchar(70)"), Nivel::NoLugar);
        // conjunto que o editor não conhece: pode copiar, sem afirmar que copia
        assert_eq!(nivel_de("cp1252", "varchar(80)", "varchar(90)"), Nivel::PodeCopiar);
    }

    #[test]
    fn versoes_antigas_usam_change_column_e_drop_add_index_quando_falta_rename() {
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        t.indices.push(indice("ix_cli", false, &["cli"]));
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "cli").coluna.nome = "cliente".into();
        r.indices.iter_mut().find(|ix| ix.nome == "ix_cli").unwrap().nome = "ix_cliente".into();

        let mysql57 = match alterar(&t, &r, Versao::mysql(5, 7, 44)) {
            Ok(a) => a,
            Err(e) => panic!("{e:?}"),
        };
        assert!(mysql57.sql.contains("CHANGE COLUMN `cli` `cliente` int NULL"), "{}", mysql57.sql);
        assert!(mysql57.sql.contains("RENAME INDEX `ix_cli` TO `ix_cliente`"), "{}", mysql57.sql);
        assert!(!mysql57.sql.contains("RENAME COLUMN"), "{}", mysql57.sql);

        let maria104 = match alterar(&t, &r, Versao::mariadb(10, 4, 0)) {
            Ok(a) => a,
            Err(e) => panic!("{e:?}"),
        };
        assert!(maria104.sql.contains("CHANGE COLUMN `cli` `cliente` int NULL"), "{}", maria104.sql);
        assert!(maria104.sql.contains("DROP INDEX `ix_cli`"), "{}", maria104.sql);
        assert!(maria104.sql.contains("ADD INDEX `ix_cliente` (`cliente`)"), "{}", maria104.sql);
        assert!(!maria104.sql.contains("RENAME INDEX"), "{}", maria104.sql);
        assert!(!maria104.sql.contains("RENAME COLUMN"), "{}", maria104.sql);

        let maria1052 = match alterar(&t, &r, Versao::mariadb(10, 5, 2)) {
            Ok(a) => a,
            Err(e) => panic!("{e:?}"),
        };
        assert!(maria1052.sql.contains("RENAME COLUMN `cli` TO `cliente`"), "{}", maria1052.sql);
        assert!(maria1052.sql.contains("RENAME INDEX `ix_cli` TO `ix_cliente`"), "{}", maria1052.sql);
    }

    #[test]
    fn descricao_avisa_quando_o_sql_sai_em_duas_instrucoes() {
        let mut t = base();
        t.colunas.push(coluna("cli", "int"));
        t.indices.push(indice("ix_cli", false, &["cli"]));
        t.chaves_estrangeiras = vec![chave("fk_cli", &["cli"], "clientes", &["id"])];
        let mut r = Rascunho::de(&t);
        coluna_do(&mut r, "cli").coluna.tipo = "bigint".into();
        let a = alterar(&t, &r, Versao::mysql(8, 4, 0)).unwrap();
        assert_eq!(partes(&a.sql).len(), 2, "{}", a.sql);
        assert!(
            a.mudancas
                .iter()
                .all(|m| m.descricao.contains("duas instruções") && m.descricao.contains("segunda pode falhar")),
            "{:?}",
            a.mudancas
        );

        let mut r = Rascunho::de(&base());
        coluna_do(&mut r, "nome").coluna.comentario = "novo".into();
        let b = alterar(&base(), &r, Versao::mysql(8, 4, 0)).unwrap();
        assert!(!b.sql.contains("\n\n"), "{}", b.sql);
        assert!(!b.mudancas.iter().any(|m| m.descricao.contains("duas instruções")), "{:?}", b.mudancas);
    }
}
