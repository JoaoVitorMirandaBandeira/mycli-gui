//! Rascunho da tabela: o que o editor mostra e o usuário muda. Cada coluna, índice e FK guarda de
//! qual item original veio (`origem`, pelo nome original; `None` quando é novo). Índices e FKs citam
//! colunas pelo `id` da coluna no rascunho, e não pelo nome: renomear não muda a quem o índice
//! aponta, e trocar dois nomes não funde referências.
use crate::schema_diff::{ChaveEstrangeira, Coluna, Indice, Tabela, chave_nome};

/// Tabela em edição. Os campos são públicos para a interface editar; os `id`s novos saem de
/// `adicionar_coluna`, que nunca reaproveita um `id` já usado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rascunho {
    pub nome: String,
    pub engine: String,
    pub charset: String,
    pub collation: String,
    pub comentario: String,
    pub colunas: Vec<ColunaRascunho>,
    pub indices: Vec<IndiceRascunho>,
    pub chaves: Vec<ChaveRascunho>,
    /// Chaves com texto digitado que ainda não resolve, por posição em `chaves`. O texto mora aqui, e
    /// não no `ChaveRascunho`, para que o desfazer, a comparação com a tabela e a aplicação o vejam.
    /// A validação recusa o rascunho enquanto houver algum.
    pub chaves_digitadas: Vec<(usize, TextosChave)>,
    proximo_id: usize,
}

/// Textos de uma chave estrangeira como a pessoa os digita (colunas separadas por vírgula).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextosChave {
    pub nome: String,
    pub locais: String,
    pub tabela_ref: String,
    pub referenciadas: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColunaRascunho {
    pub id: usize,
    /// Nome da coluna original; `None` quando a coluna é nova.
    pub origem: Option<String>,
    pub coluna: Coluna,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndiceRascunho {
    /// Nome do índice original; `None` quando o índice é novo.
    pub origem: Option<String>,
    pub nome: String,
    pub unico: bool,
    /// `BTREE`, `HASH`, `FULLTEXT` ou `SPATIAL`; vazio é `BTREE`.
    pub tipo: String,
    pub colunas: Vec<ColunaIndiceRascunho>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColunaIndiceRascunho {
    /// `id` de uma coluna do rascunho.
    pub coluna: usize,
    pub prefixo: Option<u32>,
    pub desc: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChaveRascunho {
    /// Nome da FK original; `None` quando a FK é nova.
    pub origem: Option<String>,
    pub nome: String,
    /// `id`s das colunas locais.
    pub colunas: Vec<usize>,
    pub tabela_ref: String,
    pub colunas_ref: Vec<Alvo>,
    pub on_delete: String,
    pub on_update: String,
}

/// Coluna referenciada por uma FK. `Propria` quando a FK aponta para a própria tabela (pelo `id`,
/// para acompanhar renomeações); `Externa` quando aponta para outra tabela (pelo nome).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Alvo {
    Propria(usize),
    Externa(String),
}

impl Rascunho {
    /// Rascunho vazio, para criar uma tabela nova.
    pub fn nova(nome: &str) -> Rascunho {
        Rascunho {
            nome: nome.into(),
            engine: String::new(),
            charset: String::new(),
            collation: String::new(),
            comentario: String::new(),
            colunas: Vec::new(),
            indices: Vec::new(),
            chaves: Vec::new(),
            chaves_digitadas: Vec::new(),
            proximo_id: 0,
        }
    }

    /// Rascunho de uma tabela existente, sem edição: cada item aponta para o original.
    pub fn de(t: &Tabela) -> Rascunho {
        let mut r = Rascunho::nova(&t.nome);
        r.engine = t.engine.clone();
        r.charset = t.charset.clone();
        r.collation = t.collation.clone();
        r.comentario = t.comentario.clone();
        for c in &t.colunas {
            let id = r.novo_id();
            r.colunas.push(ColunaRascunho { id, origem: Some(c.nome.clone()), coluna: c.clone() });
        }
        // Nome sem coluna correspondente vira `usize::MAX`: a validação recusa o rascunho.
        let ids: Vec<(String, usize)> = r.colunas.iter().map(|c| (c.coluna.nome.to_lowercase(), c.id)).collect();
        let achar = |nome: &str| {
            let chave = nome.to_lowercase();
            ids.iter().find(|(n, _)| *n == chave).map_or(usize::MAX, |(_, id)| *id)
        };
        for i in &t.indices {
            r.indices.push(IndiceRascunho {
                origem: Some(i.nome.clone()),
                nome: i.nome.clone(),
                unico: i.unico,
                tipo: i.tipo.clone(),
                colunas: i
                    .colunas
                    .iter()
                    .map(|c| ColunaIndiceRascunho { coluna: achar(&c.nome), prefixo: c.prefixo, desc: c.desc })
                    .collect(),
            });
        }
        for f in &t.chaves_estrangeiras {
            let proprias = f.tabela_ref == t.nome;
            r.chaves.push(ChaveRascunho {
                origem: Some(f.nome.clone()),
                nome: f.nome.clone(),
                colunas: f.colunas.iter().map(|c| achar(c)).collect(),
                tabela_ref: f.tabela_ref.clone(),
                colunas_ref: f
                    .colunas_ref
                    .iter()
                    .map(|c| if proprias { Alvo::Propria(achar(c)) } else { Alvo::Externa(c.clone()) })
                    .collect(),
                on_delete: f.on_delete.clone(),
                on_update: f.on_update.clone(),
            });
        }
        r
    }

    /// Coluna nova, sem origem. Devolve o `id` para índices e FKs citarem.
    pub fn adicionar_coluna(&mut self, coluna: Coluna) -> usize {
        let id = self.novo_id();
        self.colunas.push(ColunaRascunho { id, origem: None, coluna });
        id
    }

    /// Coluna do rascunho pelo `id`.
    pub fn coluna(&self, id: usize) -> Option<&ColunaRascunho> {
        self.colunas.iter().find(|c| c.id == id)
    }

    /// Nome atual da coluna `id`, ou vazio quando ela não existe (a validação recusa isso).
    pub fn nome_coluna(&self, id: usize) -> String {
        self.coluna(id).map_or_else(String::new, |c| c.coluna.nome.clone())
    }

    /// Textos da chave `i` como aparecem nos campos: o digitado, se houver, senão o que a chave tem.
    pub fn chave_texto(&self, i: usize) -> Option<TextosChave> {
        if let Some((_, texto)) = self.chaves_digitadas.iter().find(|(k, _)| *k == i) {
            return Some(texto.clone());
        }
        let f = self.chaves.get(i)?;
        let locais = f.colunas.iter().map(|&id| self.nome_coluna(id)).collect::<Vec<_>>().join(", ");
        let referenciadas = f
            .colunas_ref
            .iter()
            .map(|a| match a {
                Alvo::Propria(id) => self.nome_coluna(*id),
                Alvo::Externa(n) => n.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        Some(TextosChave { nome: f.nome.clone(), locais, tabela_ref: f.tabela_ref.clone(), referenciadas })
    }

    /// Define a chave `i` pelos textos. Se não resolve (coluna local que não existe, ou referência a
    /// coluna que a própria tabela não tem), os textos ficam digitados, a chave antiga não muda, e o
    /// motivo volta. Se resolve, a chave muda e o texto digitado some.
    pub fn definir_chave(&mut self, i: usize, texto: TextosChave) -> Result<(), String> {
        if i >= self.chaves.len() {
            return Ok(());
        }
        self.chaves_digitadas.retain(|(k, _)| *k != i);
        match self.resolver_chave(&texto) {
            Ok((colunas, colunas_ref)) => {
                self.gravar_chave(i, texto, colunas, colunas_ref);
                Ok(())
            }
            Err(motivo) => {
                self.chaves_digitadas.push((i, texto));
                Err(motivo)
            }
        }
    }

    /// Resolve os textos de uma chave contra as colunas do rascunho: os ids das locais e os alvos das
    /// referenciadas (própria tabela, pelo id; outra tabela, pelo nome).
    pub(super) fn resolver_chave(&self, texto: &TextosChave) -> Result<(Vec<usize>, Vec<Alvo>), String> {
        let nomes =
            |t: &str| -> Vec<String> { t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect() };
        let achar = |n: &str| self.colunas.iter().find(|c| c.coluna.nome.eq_ignore_ascii_case(n)).map(|c| c.id);
        let mut ids = Vec::new();
        for n in nomes(&texto.locais) {
            match achar(&n) {
                Some(id) => ids.push(id),
                None => return Err(format!("a coluna `{n}` não existe nesta tabela")),
            }
        }
        let proprio = texto.tabela_ref == self.nome;
        let mut refs = Vec::new();
        for n in nomes(&texto.referenciadas) {
            if proprio {
                match achar(&n) {
                    Some(id) => refs.push(Alvo::Propria(id)),
                    None => return Err(format!("a coluna `{n}` não existe nesta tabela")),
                }
            } else {
                refs.push(Alvo::Externa(n));
            }
        }
        Ok((ids, refs))
    }

    /// Grava a chave `i` já resolvida e tira o texto digitado dela.
    fn gravar_chave(&mut self, i: usize, texto: TextosChave, colunas: Vec<usize>, colunas_ref: Vec<Alvo>) {
        self.chaves_digitadas.retain(|(k, _)| *k != i);
        if let Some(f) = self.chaves.get_mut(i) {
            f.nome = texto.nome;
            f.colunas = colunas;
            f.tabela_ref = texto.tabela_ref;
            f.colunas_ref = colunas_ref;
        }
    }

    /// Tenta de novo as chaves com texto digitado: a coluna que faltava pode ter aparecido. As que
    /// resolvem entram no rascunho; as outras continuam digitadas.
    pub fn resolver_pendentes(&mut self) {
        for (i, texto) in self.chaves_digitadas.clone() {
            if let Ok((colunas, colunas_ref)) = self.resolver_chave(&texto) {
                self.gravar_chave(i, texto, colunas, colunas_ref);
            }
        }
    }

    /// Tira as chaves que `sair` aponta (pela posição e pela chave). Os textos digitados seguem a sua
    /// chave: o da chave tirada sai junto, e os das outras mudam de posição.
    pub fn retirar_chaves(&mut self, sair: impl Fn(usize, &ChaveRascunho) -> bool) {
        let mut novas: Vec<Option<usize>> = Vec::with_capacity(self.chaves.len());
        let mut prox = 0;
        for (k, f) in self.chaves.iter().enumerate() {
            if sair(k, f) {
                novas.push(None);
            } else {
                novas.push(Some(prox));
                prox += 1;
            }
        }
        let antigas = std::mem::take(&mut self.chaves);
        self.chaves = antigas.into_iter().zip(&novas).filter_map(|(f, n)| n.map(|_| f)).collect();
        let digitadas = std::mem::take(&mut self.chaves_digitadas);
        self.chaves_digitadas =
            digitadas.into_iter().filter_map(|(k, t)| novas.get(k).copied().flatten().map(|n| (n, t))).collect();
    }

    /// Mesmo conteúdo que `outro`, sem contar os `id`s (que crescem a cada coluna nova): colunas,
    /// índices e FKs são comparados pelos nomes que têm agora.
    pub fn equivale(&self, outro: &Rascunho) -> bool {
        self.forma() == outro.forma()
    }

    fn forma(&self) -> Forma {
        Forma {
            cabeca: [&self.nome, &self.engine, &self.charset, &self.collation, &self.comentario].map(String::clone),
            colunas: self.colunas.iter().map(|c| (c.origem.clone(), c.coluna.clone())).collect(),
            indices: self
                .indices
                .iter()
                .map(|ix| IndiceForma {
                    origem: ix.origem.clone(),
                    nome: ix.nome.clone(),
                    unico: ix.unico,
                    tipo: ix.tipo.clone(),
                    colunas: ix.colunas.iter().map(|c| (self.nome_coluna(c.coluna), c.prefixo, c.desc)).collect(),
                })
                .collect(),
            chaves: self
                .chaves
                .iter()
                .map(|f| ChaveForma {
                    origem: f.origem.clone(),
                    nome: f.nome.clone(),
                    colunas: f.colunas.iter().map(|&id| self.nome_coluna(id)).collect(),
                    tabela_ref: f.tabela_ref.clone(),
                    colunas_ref: f
                        .colunas_ref
                        .iter()
                        .map(|a| match a {
                            Alvo::Propria(id) => (true, self.nome_coluna(*id)),
                            Alvo::Externa(n) => (false, n.clone()),
                        })
                        .collect(),
                    on_delete: f.on_delete.clone(),
                    on_update: f.on_update.clone(),
                })
                .collect(),
            digitadas: self.chaves_digitadas.clone(),
        }
    }

    /// Depois de aplicar parte ou o todo do `ALTER`, o original é a tabela lida de novo. Cada item do
    /// rascunho acha a sua origem na tabela nova: primeiro pelo nome que o `ALTER` lhe deu (o do rascunho
    /// `aplicado`, como era ao confirmar, achado pelo `id`), depois pela origem que já tinha, depois pelo
    /// nome atual. Índice e FK não têm `id`: são pela posição, só quando a lista não mudou desde a
    /// confirmação. O que não acha vira item novo, para o próximo `ALTER` criá-lo. Os `id`s ficam.
    pub fn rebasear(&mut self, nova: &Tabela, aplicado: &Rascunho) {
        let colunas: Vec<String> = nova.colunas.iter().map(|c| c.nome.clone()).collect();
        for c in &mut self.colunas {
            let feito = aplicado.coluna(c.id).map(|x| x.coluna.nome.clone());
            c.origem = origem_em(&colunas, [feito, c.origem.clone()], &c.coluna.nome);
        }
        let mesma_lista = aplicado.indices.len() == self.indices.len();
        let indices: Vec<String> = nova.indices.iter().map(|i| i.nome.clone()).collect();
        for (i, ix) in self.indices.iter_mut().enumerate() {
            let feito = mesma_lista.then(|| aplicado.indices[i].nome.clone());
            ix.origem = origem_em(&indices, [feito, ix.origem.clone()], &ix.nome);
        }
        let mesma_lista = aplicado.chaves.len() == self.chaves.len();
        let chaves: Vec<String> = nova.chaves_estrangeiras.iter().map(|f| f.nome.clone()).collect();
        for (i, f) in self.chaves.iter_mut().enumerate() {
            let feito = mesma_lista.then(|| aplicado.chaves[i].nome.clone());
            f.origem = origem_em(&chaves, [feito, f.origem.clone()], &f.nome);
        }
    }

    fn novo_id(&mut self) -> usize {
        let id = self.proximo_id;
        self.proximo_id += 1;
        id
    }
}

/// Índice com colunas resolvidas pelo nome dado por `nome`. Serve ao SQL (nome atual) e à
/// comparação com o original (nome original).
pub(super) fn indice_com(ix: &IndiceRascunho, nome: impl Fn(usize) -> String) -> Indice {
    Indice {
        nome: ix.nome.clone(),
        unico: ix.unico,
        tipo: ix.tipo.clone(),
        colunas: ix
            .colunas
            .iter()
            .map(|c| crate::schema_diff::ColunaIndice { nome: nome(c.coluna), prefixo: c.prefixo, desc: c.desc })
            .collect(),
    }
}

/// FK com colunas resolvidas pelos nomes dados. `tabela_ref` é o que for passado.
pub(super) fn chave_com(
    f: &ChaveRascunho,
    local: impl Fn(usize) -> String,
    alvo: impl Fn(&Alvo) -> String,
    tabela_ref: &str,
) -> ChaveEstrangeira {
    ChaveEstrangeira {
        nome: f.nome.clone(),
        colunas: f.colunas.iter().map(|&id| local(id)).collect(),
        tabela_ref: tabela_ref.to_string(),
        colunas_ref: f.colunas_ref.iter().map(alvo).collect(),
        on_delete: f.on_delete.clone(),
        on_update: f.on_update.clone(),
    }
}

/// Nome que a coluna `id` tem no original, ou um rótulo que nenhum nome original iguala.
pub(super) fn chave_origem(r: &Rascunho, id: usize) -> String {
    match r.coluna(id).and_then(|c| c.origem.clone()) {
        Some(origem) => origem,
        None => format!("\0novo{id}"),
    }
}

/// O item tem AUTO_INCREMENT no `extra` do servidor.
pub(super) fn tem_auto_increment(extra: &str) -> bool {
    extra.split_whitespace().any(|t| t.eq_ignore_ascii_case("auto_increment"))
}

/// `extra` com AUTO_INCREMENT ligado ou desligado. Os outros atributos (`ON UPDATE…`) ficam como
/// estavam, na mesma ordem.
pub fn com_auto_increment(extra: &str, ligado: bool) -> String {
    let mut partes: Vec<&str> =
        extra.split_whitespace().filter(|t| !t.eq_ignore_ascii_case("auto_increment")).collect();
    if ligado {
        partes.push("auto_increment");
    }
    partes.join(" ")
}

/// Origem que um item tem na tabela `nova`: o primeiro dos `candidatos` (nomes, na ordem de
/// preferência) que ela tem, senão o nome atual se ela já o tem, senão nada (item novo).
fn origem_em(nova: &[String], candidatos: [Option<String>; 2], nome_atual: &str) -> Option<String> {
    let existe = |n: &str| nova.iter().find(|x| chave_nome(x) == chave_nome(n)).cloned();
    candidatos.iter().flatten().find_map(|n| existe(n)).or_else(|| existe(nome_atual))
}

/// Rascunho sem os `id`s, para `equivale`: a origem de cada item e o que ele é agora.
#[derive(Debug, PartialEq, Eq)]
struct Forma {
    cabeca: [String; 5],
    colunas: Vec<(Option<String>, Coluna)>,
    indices: Vec<IndiceForma>,
    chaves: Vec<ChaveForma>,
    digitadas: Vec<(usize, TextosChave)>,
}

#[derive(Debug, PartialEq, Eq)]
struct IndiceForma {
    origem: Option<String>,
    nome: String,
    unico: bool,
    tipo: String,
    colunas: Vec<(String, Option<u32>, bool)>,
}

#[derive(Debug, PartialEq, Eq)]
struct ChaveForma {
    origem: Option<String>,
    nome: String,
    colunas: Vec<String>,
    tabela_ref: String,
    /// `true` quando a referência é a própria tabela (pelo nome da coluna); `false` quando é outra.
    colunas_ref: Vec<(bool, String)>,
    on_delete: String,
    on_update: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_diff::testes::{chave, coluna, indice, tabela};
    use crate::table_edit::{Onde, validar};

    #[test]
    fn rascunho_de_tabela_guarda_a_origem_de_cada_item() {
        let mut t = tabela("pedidos", vec![coluna("id", "int"), coluna("cliente_id", "int")]);
        t.indices = vec![indice("PRIMARY", true, &["id"])];
        t.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let r = Rascunho::de(&t);
        assert_eq!(r.colunas[1].origem.as_deref(), Some("cliente_id"));
        assert_eq!(r.indices[0].colunas[0].coluna, r.colunas[0].id);
        assert_eq!(r.chaves[0].colunas, vec![r.colunas[1].id]);
        assert_eq!(r.chaves[0].colunas_ref, vec![Alvo::Externa("id".into())]);
    }

    #[test]
    fn fk_para_a_propria_tabela_aponta_pelo_id() {
        let mut t = tabela("arvore", vec![coluna("id", "int"), coluna("pai_id", "int")]);
        t.chaves_estrangeiras = vec![chave("fk_pai", &["pai_id"], "arvore", &["id"])];
        let r = Rascunho::de(&t);
        assert_eq!(r.chaves[0].colunas_ref, vec![Alvo::Propria(r.colunas[0].id)]);
    }

    #[test]
    fn coluna_nova_recebe_id_que_nunca_se_repete() {
        let mut r = Rascunho::de(&tabela("t", vec![coluna("a", "int")]));
        let id_a = r.colunas[0].id;
        let novo = r.adicionar_coluna(coluna("b", "int"));
        assert_ne!(novo, id_a);
        assert_eq!(r.coluna(novo).map(|c| c.origem.clone()), Some(None));
    }

    #[test]
    fn auto_increment_liga_e_desliga_sem_mexer_no_resto() {
        assert_eq!(com_auto_increment("", true), "auto_increment");
        assert_eq!(
            com_auto_increment("on update current_timestamp()", true),
            "on update current_timestamp() auto_increment"
        );
        assert_eq!(com_auto_increment("AUTO_INCREMENT on update now()", false), "on update now()");
        assert_eq!(com_auto_increment("auto_increment", true), "auto_increment");
    }

    #[test]
    fn rebasear_acompanha_o_que_ja_foi_aplicado() {
        let mut r = Rascunho::de(&tabela("t", vec![coluna("a", "int"), coluna("b", "int")]));
        r.indices.push(IndiceRascunho {
            origem: None,
            nome: "ix_a".into(),
            unico: false,
            tipo: String::new(),
            colunas: vec![],
        });
        r.chaves.push(ChaveRascunho {
            origem: None,
            nome: "fk_b".into(),
            colunas: vec![],
            tabela_ref: "o".into(),
            colunas_ref: vec![],
            on_delete: String::new(),
            on_update: String::new(),
        });
        r.colunas[0].coluna.nome = "x".into();
        let aplicado = r.clone();
        // 1ª instrução aplicou: `a` virou `x`, `ix_a` e `fk_b` existem agora.
        let mut nova = tabela("t", vec![coluna("x", "int"), coluna("b", "int")]);
        nova.indices = vec![indice("ix_a", false, &[])];
        nova.chaves_estrangeiras = vec![chave("fk_b", &["b"], "o", &["id"])];
        r.rebasear(&nova, &aplicado);
        assert_eq!(r.colunas[0].origem.as_deref(), Some("x"));
        assert_eq!(r.colunas[1].origem.as_deref(), Some("b"));
        assert_eq!(r.indices[0].origem.as_deref(), Some("ix_a"));
        assert_eq!(r.chaves[0].origem.as_deref(), Some("fk_b"));
        // Nada na tabela nova com esse nome: continua item novo.
        let mut vazia = tabela("t", vec![coluna("b", "int")]);
        vazia.indices.clear();
        r.rebasear(&vazia, &aplicado);
        assert_eq!(r.colunas[0].origem, None);
        assert_eq!(r.indices[0].origem, None);
    }

    #[test]
    fn equivale_ignora_os_ids_de_coluna_que_entrou_e_saiu() {
        let t = tabela("t", vec![coluna("a", "int"), coluna("b", "int")]);
        let original = Rascunho::de(&t);
        let mut r = Rascunho::de(&t);
        let novo = r.adicionar_coluna(coluna("c", "int"));
        r.colunas.retain(|c| c.id != novo);
        assert_ne!(r, original, "os ids cresceram: == diria diferença");
        assert!(r.equivale(&original));
        r.colunas[0].coluna.tipo = "bigint".into();
        assert!(!r.equivale(&original));
    }

    #[test]
    fn rebasear_acha_a_origem_pelo_nome_aplicado_mesmo_com_edicao_durante_a_execucao() {
        let mut r = Rascunho::de(&tabela("t", vec![coluna("a", "int")]));
        r.colunas[0].coluna.nome = "x".into();
        let aplicado = r.clone();
        // a pessoa digitou durante a execução: o nome atual já não é o aplicado
        r.colunas[0].coluna.nome = "xy".into();
        r.rebasear(&tabela("t", vec![coluna("x", "int")]), &aplicado);
        assert_eq!(r.colunas[0].origem.as_deref(), Some("x"));
        // a execução parou antes de renomear: a origem antiga continua valendo
        let mut r2 = Rascunho::de(&tabela("t", vec![coluna("a", "int")]));
        r2.colunas[0].coluna.nome = "x".into();
        let aplicado2 = r2.clone();
        r2.rebasear(&tabela("t", vec![coluna("a", "int")]), &aplicado2);
        assert_eq!(r2.colunas[0].origem.as_deref(), Some("a"));
    }

    #[test]
    fn rebasear_troca_de_nomes_nao_funde_origens() {
        let mut r = Rascunho::de(&tabela("t", vec![coluna("a", "int"), coluna("b", "int")]));
        r.colunas[0].coluna.nome = "b".into();
        r.colunas[1].coluna.nome = "a".into();
        let aplicado = r.clone();
        r.rebasear(&tabela("t", vec![coluna("b", "int"), coluna("a", "int")]), &aplicado);
        assert_eq!(r.colunas[0].origem.as_deref(), Some("b"));
        assert_eq!(r.colunas[1].origem.as_deref(), Some("a"));
    }

    fn texto(locais: &str) -> TextosChave {
        TextosChave { nome: "fk".into(), locais: locais.into(), tabela_ref: "outra".into(), referenciadas: "id".into() }
    }

    #[test]
    fn chave_que_nao_resolve_fica_digitada_e_a_antiga_nao_muda() {
        let mut t = tabela("pedidos", vec![coluna("id", "int"), coluna("cliente_id", "int")]);
        t.chaves_estrangeiras = vec![chave("fk", &["cliente_id"], "outra", &["id"])];
        let mut r = Rascunho::de(&t);
        let antes = r.chaves[0].clone();
        assert_eq!(
            r.definir_chave(0, texto("nao_existe")),
            Err("a coluna `nao_existe` não existe nesta tabela".into())
        );
        assert_eq!(r.chaves[0], antes, "a chave antiga continua valendo até o texto resolver");
        assert_eq!(r.chave_texto(0), Some(texto("nao_existe")));
        assert!(!r.equivale(&Rascunho::de(&t)), "o texto digitado deixa o rascunho diferente da tabela");
        assert!(validar(&r).iter().any(|p| p.onde == Onde::Chave(0) && p.mensagem.contains("nao_existe")));
    }

    #[test]
    fn chave_digitada_resolve_quando_a_coluna_aparece_e_o_texto_some() {
        let mut t = tabela("pedidos", vec![coluna("id", "int")]);
        t.chaves_estrangeiras = vec![chave("fk", &["id"], "outra", &["id"])];
        let mut r = Rascunho::de(&t);
        assert!(r.definir_chave(0, texto("novo")).is_err());
        let novo = r.adicionar_coluna(coluna("novo", "int"));
        r.resolver_pendentes();
        assert!(r.chaves_digitadas.is_empty(), "a coluna apareceu: o texto entrou na chave");
        assert_eq!(r.chaves[0].colunas, vec![novo]);
        assert_eq!(r.chave_texto(0).map(|t| t.locais), Some("novo".into()));
    }

    #[test]
    fn retirar_uma_chave_leva_so_o_texto_dela() {
        let mut t = tabela("pedidos", vec![coluna("a", "int"), coluna("b", "int")]);
        t.chaves_estrangeiras = vec![chave("fk_a", &["a"], "outra", &["id"]), chave("fk_b", &["b"], "outra", &["id"])];
        let mut r = Rascunho::de(&t);
        assert!(r.definir_chave(1, texto("nao_existe")).is_err());
        r.retirar_chaves(|k, _| k == 0);
        assert_eq!(r.chaves.len(), 1);
        assert_eq!(r.chaves_digitadas, vec![(0, texto("nao_existe"))], "o texto da chave 1 agora é o da posição 0");
        // tirar a chave que tem o texto: o texto sai junto
        r.retirar_chaves(|k, _| k == 0);
        assert!(r.chaves.is_empty());
        assert!(r.chaves_digitadas.is_empty());
    }
}
