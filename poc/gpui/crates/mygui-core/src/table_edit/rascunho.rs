//! Rascunho da tabela: o que o editor mostra e o usuário muda. Cada coluna, índice e FK guarda de
//! qual item original veio (`origem`, pelo nome original; `None` quando é novo). Índices e FKs citam
//! colunas pelo `id` da coluna no rascunho, e não pelo nome: renomear não muda a quem o índice
//! aponta, e trocar dois nomes não funde referências.
use crate::schema_diff::{ChaveEstrangeira, Coluna, Indice, Tabela};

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
    proximo_id: usize,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_diff::testes::{chave, coluna, indice, tabela};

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
}
