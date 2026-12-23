//! Estado da edição de uma tabela (#35), sem interface: o rascunho, a tabela como foi lida, o
//! desfazer e o resumo que a tela mostra (SQL, problemas, mudanças, bloqueios e avisos). As regras
//! são de `mygui_core::table_edit`; aqui só guarda-se o estado e pergunta-se a elas.
use mygui_core::table_edit::{
    Algoritmo, Alteracao, Alvo, ChaveRascunho, ColunaIndiceRascunho, EdicaoError, Escolha, EscolhaError,
    IndiceRascunho, Mudanca, Operacao, Problema, Rascunho, Versao, algoritmo, alterar, com_auto_increment, criar,
    validar,
};
use mygui_db::LeituraTabela;

/// Criar uma tabela nova ou alterar uma lida.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modo {
    Criar,
    Alterar,
}

/// As abas da tela de tabela.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aba {
    Colunas,
    Indices,
    Chaves,
}

/// O que a tela mostra do rascunho agora. Recalculado a cada mudança.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resumo {
    /// Instruções a executar, na ordem. Vazio quando não há mudança (ou há problema de validação).
    pub instrucoes: Vec<String>,
    pub problemas: Vec<Problema>,
    /// Mudanças do `ALTER`, com o que perdem. Vazio ao criar.
    pub mudancas: Vec<Mudanca>,
    /// Nível do `ALTER` e o motivo. `None` sem SQL.
    pub algoritmo: Option<Algoritmo>,
    /// Motivos que impedem aplicar. Copiar o SQL e abri-lo numa aba continuam possíveis.
    pub bloqueios: Vec<String>,
    /// Avisos que não impedem aplicar (ex.: trigger que pode citar a coluna renomeada).
    pub avisos: Vec<String>,
}

impl Resumo {
    /// Alguma mudança apaga dados ou converte valores que podem não caber.
    pub fn perde_dados(&self) -> bool {
        self.mudancas.iter().any(|m| m.perde_dados)
    }

    /// `ALTER` copia a tabela (o servidor reconstrói todos os dados).
    pub fn copia_tabela(&self) -> bool {
        self.algoritmo.as_ref().is_some_and(|a| a.nivel == mygui_core::table_edit::Nivel::CopiaTabela)
    }
}

/// A edição em andamento. Os campos do rascunho são editados direto pela tela; as operações que
/// mudam a estrutura (adicionar, remover, mover) passam por `editar` e entram no desfazer.
#[derive(Debug, Clone)]
pub struct Edicao {
    pub db: String,
    pub modo: Modo,
    /// A tabela como foi lida; `None` ao criar.
    pub lida: Option<LeituraTabela>,
    pub rascunho: Rascunho,
    pub versao: Versao,
    desfazer: Vec<Rascunho>,
    /// Algum campo foi editado desde a última leitura (inclusive texto que ainda não é SQL válido).
    campos_mudaram: bool,
}

impl Edicao {
    /// Tabela nova, vazia, no banco `db`.
    pub fn nova(db: &str, versao: Versao) -> Edicao {
        Edicao {
            db: db.into(),
            modo: Modo::Criar,
            lida: None,
            rascunho: Rascunho::nova(""),
            versao,
            desfazer: Vec::new(),
            campos_mudaram: false,
        }
    }

    /// Edição de uma tabela lida: o rascunho começa igual à tabela.
    pub fn de(db: &str, lida: LeituraTabela, versao: Versao) -> Edicao {
        let rascunho = Rascunho::de(&lida.tabela);
        Edicao {
            db: db.into(),
            modo: Modo::Alterar,
            lida: Some(lida),
            rascunho,
            versao,
            desfazer: Vec::new(),
            campos_mudaram: false,
        }
    }

    /// Nome da tabela como está no servidor, ou o nome digitado ao criar.
    pub fn nome_atual(&self) -> &str {
        match &self.lida {
            Some(l) => &l.tabela.nome,
            None => &self.rascunho.nome,
        }
    }

    /// Mudança estrutural: entra no desfazer. Se não mudou nada, não entra.
    pub fn editar(&mut self, f: impl FnOnce(&mut Rascunho)) {
        let antes = self.rascunho.clone();
        f(&mut self.rascunho);
        if self.rascunho != antes {
            self.desfazer.push(antes);
            self.campos_mudaram = true;
        }
    }

    /// Edição de campo (nome, tipo, texto): vale direto, sem desfazer próprio.
    pub fn editar_campo(&mut self, f: impl FnOnce(&mut Rascunho)) {
        f(&mut self.rascunho);
        self.campos_mudaram = true;
    }

    /// Desfaz a última mudança estrutural. `false` quando não há o que desfazer.
    pub fn desfazer(&mut self) -> bool {
        match self.desfazer.pop() {
            Some(antes) => {
                self.rascunho = antes;
                true
            }
            None => false,
        }
    }

    pub fn pode_desfazer(&self) -> bool {
        !self.desfazer.is_empty()
    }

    /// Há edição não aplicada: fechar a tela pergunta antes.
    pub fn sujo(&self) -> bool {
        self.campos_mudaram || !self.desfazer.is_empty()
    }

    /// Depois de aplicar (total ou em parte), a tabela lida passa a ser a que o servidor tem agora.
    /// Os itens do rascunho apontam para ela e o desfazer some.
    pub fn depois_de_aplicar(&mut self, nova: LeituraTabela) {
        self.rascunho.rebasear(&nova.tabela);
        self.lida = Some(nova);
        self.modo = Modo::Alterar;
        self.desfazer.clear();
        self.campos_mudaram = false;
    }

    /// Escolhe o padrão da coluna `id`. NULL numa coluna NOT NULL é recusado e nada muda.
    pub fn definir_padrao(&mut self, id: usize, escolha: &Escolha) -> Result<(), EscolhaError> {
        let mut erro = None;
        self.editar(|r| {
            if let Some(c) = r.colunas.iter_mut().find(|c| c.id == id)
                && let Err(e) = escolha.aplicar(&mut c.coluna)
            {
                erro = Some(e);
            }
        });
        erro.map_or(Ok(()), Err)
    }

    /// Mesmo que `definir_padrao`, para o texto do padrão que a pessoa digita: sem desfazer próprio,
    /// para não empilhar uma entrada por tecla.
    pub fn definir_padrao_campo(&mut self, id: usize, escolha: &Escolha) -> Result<(), EscolhaError> {
        let mut erro = None;
        self.editar_campo(|r| {
            if let Some(c) = r.colunas.iter_mut().find(|c| c.id == id)
                && let Err(e) = escolha.aplicar(&mut c.coluna)
            {
                erro = Some(e);
            }
        });
        erro.map_or(Ok(()), Err)
    }

    /// Liga ou desliga AUTO_INCREMENT da coluna `id`.
    pub fn definir_auto_increment(&mut self, id: usize, ligado: bool) {
        self.editar(|r| {
            if let Some(c) = r.colunas.iter_mut().find(|c| c.id == id) {
                c.coluna.extra = com_auto_increment(&c.coluna.extra, ligado);
            }
        });
    }

    /// Nome de coluna livre no rascunho: `nova`, `nova_2`… (sem diferença de maiúsculas).
    fn nome_livre(&self, base: &str) -> String {
        let usado = |n: &str| self.rascunho.colunas.iter().any(|c| c.coluna.nome.eq_ignore_ascii_case(n));
        if !usado(base) {
            return base.into();
        }
        (2..).map(|i| format!("{base}_{i}")).find(|n| !usado(n)).unwrap_or_else(|| base.into())
    }

    /// Adiciona uma coluna `int NULL` no fim. Devolve o `id` para a tela selecionar.
    pub fn adicionar_coluna(&mut self) -> usize {
        let nome = self.nome_livre("nova");
        let mut id = 0;
        self.editar(|r| {
            let coluna = mygui_core::schema_diff::Coluna {
                nome,
                tipo: "int".into(),
                nulo: true,
                padrao: None,
                extra: String::new(),
                comentario: String::new(),
                collation: None,
                gerada: None,
            };
            id = r.adicionar_coluna(coluna);
        });
        id
    }

    /// Remove a coluna `id`. Índices perdem a coluna (e índice que fica sem nenhuma sai), e FKs que
    /// usam a coluna saem: o `ALTER` mostra essas mudanças.
    pub fn remover_coluna(&mut self, id: usize) {
        self.editar(|r| {
            r.colunas.retain(|c| c.id != id);
            for ix in &mut r.indices {
                ix.colunas.retain(|c| c.coluna != id);
            }
            // índice sem nenhuma coluna não é válido: sai junto
            r.indices.retain(|ix| !ix.colunas.is_empty());
            r.chaves.retain(|f| !f.colunas.contains(&id));
        });
    }

    /// Move a coluna `id` uma posição (`delta` -1 ou 1). Sem efeito fora da lista.
    pub fn mover_coluna(&mut self, id: usize, delta: isize) {
        self.editar(|r| {
            if let Some(i) = r.colunas.iter().position(|c| c.id == id) {
                let j = i as isize + delta;
                if j >= 0 && (j as usize) < r.colunas.len() {
                    r.colunas.swap(i, j as usize);
                }
            }
        });
    }

    /// Renomeia a coluna `id`. Campo de texto: sem desfazer próprio.
    pub fn renomear_coluna(&mut self, id: usize, nome: &str) {
        self.editar_campo(|r| {
            if let Some(c) = r.colunas.iter_mut().find(|c| c.id == id) {
                c.coluna.nome = nome.to_string();
            }
        });
    }

    pub fn adicionar_indice(&mut self) {
        let nome = {
            let usado = |n: &str| self.rascunho.indices.iter().any(|ix| ix.nome.eq_ignore_ascii_case(n));
            (1..)
                .map(|i| if i == 1 { "ix_nova".to_string() } else { format!("ix_nova_{i}") })
                .find(|n| !usado(n))
                .unwrap_or_default()
        };
        self.editar(|r| {
            r.indices.push(IndiceRascunho {
                origem: None,
                nome,
                unico: false,
                tipo: String::new(),
                colunas: Vec::new(),
            });
        });
    }

    pub fn remover_indice(&mut self, i: usize) {
        self.editar(|r| {
            if i < r.indices.len() {
                r.indices.remove(i);
            }
        });
    }

    /// Põe a coluna `id` no índice `i`, no fim, ou a tira dele se já está.
    pub fn alternar_coluna_indice(&mut self, i: usize, id: usize) {
        self.editar(|r| {
            let Some(ix) = r.indices.get_mut(i) else { return };
            match ix.colunas.iter().position(|c| c.coluna == id) {
                Some(p) => {
                    ix.colunas.remove(p);
                }
                None => ix.colunas.push(ColunaIndiceRascunho { coluna: id, prefixo: None, desc: false }),
            }
        });
    }

    /// Move a coluna de posição `p` dentro do índice `i` (`delta` -1 ou 1).
    pub fn mover_coluna_indice(&mut self, i: usize, p: usize, delta: isize) {
        self.editar(|r| {
            let Some(ix) = r.indices.get_mut(i) else { return };
            let j = p as isize + delta;
            if j >= 0 && (j as usize) < ix.colunas.len() {
                ix.colunas.swap(p, j as usize);
            }
        });
    }

    /// Campo de texto do índice `i` (nome). Sem desfazer próprio.
    pub fn renomear_indice(&mut self, i: usize, nome: &str) {
        self.editar_campo(|r| {
            if let Some(ix) = r.indices.get_mut(i) {
                ix.nome = nome.to_string();
            }
        });
    }

    /// Liga ou desliga UNIQUE do índice `i`.
    pub fn definir_unico(&mut self, i: usize, unico: bool) {
        self.editar(|r| {
            if let Some(ix) = r.indices.get_mut(i) {
                ix.unico = unico;
            }
        });
    }

    pub fn adicionar_chave(&mut self) {
        let nome = {
            let usado = |n: &str| self.rascunho.chaves.iter().any(|f| f.nome.eq_ignore_ascii_case(n));
            (1..)
                .map(|i| if i == 1 { "fk_nova".to_string() } else { format!("fk_nova_{i}") })
                .find(|n| !usado(n))
                .unwrap_or_default()
        };
        self.editar(|r| {
            r.chaves.push(ChaveRascunho {
                origem: None,
                nome,
                colunas: Vec::new(),
                tabela_ref: String::new(),
                colunas_ref: Vec::new(),
                on_delete: String::new(),
                on_update: String::new(),
            });
        });
    }

    pub fn remover_chave(&mut self, i: usize) {
        self.editar(|r| {
            if i < r.chaves.len() {
                r.chaves.remove(i);
            }
        });
    }

    /// Campos de texto de uma FK, com as colunas por nome (separadas por vírgula). Um nome de coluna
    /// local que não existe, ou referenciada de outra tabela sem a própria tabela, é erro e nada muda.
    pub fn definir_chave(
        &mut self,
        i: usize,
        nome: &str,
        locais: &str,
        tabela_ref: &str,
        referenciadas: &str,
    ) -> Result<(), String> {
        let nomes = |texto: &str| -> Vec<String> {
            texto.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
        };
        let mut ids = Vec::new();
        for n in nomes(locais) {
            match self.rascunho.colunas.iter().find(|c| c.coluna.nome.eq_ignore_ascii_case(&n)) {
                Some(c) => ids.push(c.id),
                None => return Err(format!("a coluna `{n}` não existe nesta tabela")),
            }
        }
        let proprio = tabela_ref == self.rascunho.nome;
        let mut refs = Vec::new();
        for n in nomes(referenciadas) {
            if proprio {
                match self.rascunho.colunas.iter().find(|c| c.coluna.nome.eq_ignore_ascii_case(&n)) {
                    Some(c) => refs.push(Alvo::Propria(c.id)),
                    None => return Err(format!("a coluna `{n}` não existe nesta tabela")),
                }
            } else {
                refs.push(Alvo::Externa(n));
            }
        }
        self.editar_campo(|r| {
            if let Some(f) = r.chaves.get_mut(i) {
                f.nome = nome.to_string();
                f.colunas = ids;
                f.tabela_ref = tabela_ref.to_string();
                f.colunas_ref = refs;
            }
        });
        Ok(())
    }

    /// Regra de ação da FK (`ON DELETE`/`ON UPDATE`), pelo texto da ação (vazio é o padrão).
    pub fn definir_acao_chave(&mut self, i: usize, delete: bool, acao: &str) {
        self.editar_campo(|r| {
            if let Some(f) = r.chaves.get_mut(i) {
                if delete {
                    f.on_delete = acao.to_string();
                } else {
                    f.on_update = acao.to_string();
                }
            }
        });
    }

    /// Projeção da edição: SQL, problemas, mudanças, bloqueios e avisos.
    pub fn resumo(&self) -> Resumo {
        let problemas = validar(&self.rascunho);
        let mut bloqueios = Vec::new();
        let mut avisos = Vec::new();
        let mut instrucoes = Vec::new();
        let mut mudancas = Vec::new();
        let mut algo = None;

        match self.modo {
            Modo::Criar => {
                if problemas.is_empty() {
                    match criar(&self.rascunho) {
                        Ok(sql) => instrucoes.push(sql),
                        Err(e) => bloqueios.push(e.to_string()),
                    }
                }
            }
            Modo::Alterar => {
                if let Some(lida) = &self.lida {
                    if problemas.is_empty() {
                        match alterar(&lida.tabela, &self.rascunho, self.versao) {
                            Ok(Alteracao { instrucoes: i, mudancas: m, .. }) => {
                                if !i.is_empty() {
                                    algo = Some(algoritmo(&m, self.versao));
                                }
                                instrucoes = i;
                                mudancas = m;
                            }
                            Err(EdicaoError::Invalido(p)) => {
                                bloqueios.push(format!("{} problema(s) de validação", p.len()))
                            }
                            Err(EdicaoError::OrigemDesconhecida(n)) => {
                                bloqueios.push(format!("o item de origem `{n}` não existe mais na tabela"));
                            }
                        }
                    }
                    if !lida.avisos.is_empty() {
                        bloqueios.push(format!(
                            "a tabela tem recursos que o editor não representa, e o ALTER os apagaria ou alteraria: {}",
                            lida.avisos.join(" ")
                        ));
                    }
                    let mexe_nomes = mudancas.iter().any(|m| {
                        matches!(m.operacao, Operacao::RemoverColuna { .. } | Operacao::RenomearColuna { .. })
                    });
                    if mexe_nomes && !lida.gatilhos.is_empty() {
                        avisos.push(format!(
                            "a tabela tem triggers ({}) que podem citar a coluna removida ou renomeada; o servidor não os corrige",
                            lida.gatilhos.join(", ")
                        ));
                    }
                }
            }
        }
        if !problemas.is_empty() {
            bloqueios.insert(0, "corrija os campos destacados".into());
        } else if instrucoes.is_empty() && self.modo == Modo::Alterar {
            bloqueios.push("nada a aplicar: a tabela já está assim".into());
        }
        Resumo { instrucoes, problemas, mudancas, algoritmo: algo, bloqueios, avisos }
    }
}

/// Texto do `Algoritmo` para a tela: `instantâneo`, `não copia` ou `vai copiar a tabela`.
pub fn rotulo_algoritmo(a: &Algoritmo) -> &'static str {
    use mygui_core::table_edit::Nivel;
    match a.nivel {
        Nivel::Instantaneo => "instantâneo",
        Nivel::NoLugar => "não é instantâneo: não copia a tabela, mas reconstrói",
        Nivel::CopiaTabela => "vai copiar a tabela",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table_editor::testes::{coluna as col, indice, tabela};
    use mygui_core::table_edit::Nivel;

    fn lida(avisos: Vec<&str>, gatilhos: Vec<&str>) -> LeituraTabela {
        let mut t = tabela("pedidos", vec![col("id", "int"), col("total", "int")]);
        t.indices = vec![indice("PRIMARY", true, &["id"])];
        LeituraTabela {
            tabela: t,
            avisos: avisos.into_iter().map(String::from).collect(),
            gatilhos: gatilhos.into_iter().map(String::from).collect(),
        }
    }

    fn v() -> Versao {
        Versao::mysql(8, 4, 0)
    }

    #[test]
    fn criar_tabela_nova_gera_create_e_so_depois_de_colunas_validas() {
        let mut e = Edicao::nova("loja", v());
        e.editar_campo(|r| r.nome = "clientes".into());
        assert!(e.resumo().instrucoes.is_empty());
        assert!(e.resumo().problemas.iter().any(|p| p.mensagem.contains("pelo menos uma coluna")));
        let id = e.adicionar_coluna();
        e.renomear_coluna(id, "id");
        e.definir_auto_increment(id, true);
        e.alternar_coluna_indice(0, id); // sem índice ainda: nada acontece
        e.adicionar_indice();
        e.alternar_coluna_indice(0, id);
        let r = e.resumo();
        assert!(r.problemas.is_empty(), "{:?}", r.problemas);
        assert_eq!(r.instrucoes.len(), 1);
        assert!(r.instrucoes[0].starts_with("CREATE TABLE `clientes`"), "{}", r.instrucoes[0]);
        assert_eq!(e.modo, Modo::Criar);
        assert!(e.sujo());
    }

    #[test]
    fn renomear_coluna_gera_rename_e_tem_mudanca_que_nao_perde_dados() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "valor");
        let r = e.resumo();
        assert_eq!(r.instrucoes.len(), 1, "{:?}", r.instrucoes);
        assert!(r.instrucoes[0].contains("RENAME COLUMN `total` TO `valor`"), "{}", r.instrucoes[0]);
        assert!(!r.perde_dados());
        assert!(r.bloqueios.is_empty(), "{:?}", r.bloqueios);
        assert!(e.sujo());
    }

    #[test]
    fn validacao_aparece_com_onde_e_bloqueia_a_aplicacao() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "");
        let r = e.resumo();
        assert!(r.instrucoes.is_empty());
        assert!(r.problemas.iter().any(|p| p.onde == mygui_core::table_edit::Onde::Coluna(id)));
        assert_eq!(r.bloqueios.first().map(String::as_str), Some("corrija os campos destacados"));
    }

    #[test]
    fn remover_coluna_perde_dados_e_tira_do_indice() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let total = e.rascunho.colunas[1].id;
        e.adicionar_indice();
        e.alternar_coluna_indice(1, total);
        e.remover_coluna(total);
        // o índice novo ficou sem coluna e saiu; o PRIMARY (só `id`) continua
        assert_eq!(e.rascunho.indices.len(), 1);
        let r = e.resumo();
        assert!(r.perde_dados(), "{:?}", r.mudancas);
        assert!(r.instrucoes.iter().any(|i| i.contains("DROP COLUMN `total`")), "{:?}", r.instrucoes);
        // `total` não estava em índice no original: o DROP é instantâneo no MySQL 8.4
        assert_eq!(r.algoritmo.as_ref().map(|a| a.nivel), Some(Nivel::Instantaneo));
    }

    #[test]
    fn desfazer_volta_a_mudanca_estrutural_e_campo_nao_entra() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let antes = e.rascunho.colunas.len();
        let id = e.adicionar_coluna();
        assert_eq!(e.rascunho.colunas.len(), antes + 1);
        assert!(e.pode_desfazer());
        assert!(e.desfazer());
        assert_eq!(e.rascunho.colunas.len(), antes);
        assert!(e.rascunho.coluna(id).is_none());
        assert!(!e.desfazer());
    }

    #[test]
    fn aviso_de_nao_representado_bloqueia_e_trigger_so_avisa() {
        let e = Edicao::de("loja", lida(vec!["A tabela `pedidos` tem partição."], vec![]), v());
        assert!(e.resumo().bloqueios.iter().any(|b| b.contains("partição")));

        let mut e = Edicao::de("loja", lida(vec![], vec!["trg_total"]), v());
        let total = e.rascunho.colunas[1].id;
        e.remover_coluna(total);
        let r = e.resumo();
        assert!(r.bloqueios.is_empty(), "{:?}", r.bloqueios);
        assert!(r.avisos.iter().any(|a| a.contains("trg_total")), "{:?}", r.avisos);
    }

    #[test]
    fn sem_mudanca_nao_esta_sujo_e_nao_tem_sql() {
        let e = Edicao::de("loja", lida(vec![], vec![]), v());
        assert!(!e.sujo());
        let r = e.resumo();
        assert!(r.instrucoes.is_empty());
        assert!(r.bloqueios.iter().any(|b| b.contains("nada a aplicar")));
    }

    #[test]
    fn null_em_coluna_not_null_recusado_e_padrao_muda_com_undo() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[0].id;
        e.editar_campo(|r| r.colunas[0].coluna.nulo = false);
        assert!(e.definir_padrao(id, &Escolha::Nulo).is_err());
        assert_eq!(e.rascunho.coluna(id).map(|c| c.coluna.padrao.clone()), Some(None));
        e.definir_padrao(id, &Escolha::Texto("0".into())).unwrap();
        assert!(e.resumo().instrucoes.iter().any(|i| i.contains("DEFAULT '0'")));
    }

    #[test]
    fn depois_de_aplicar_a_base_e_a_tabela_relida() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "valor");
        let mut nova = lida(vec![], vec![]);
        nova.tabela.colunas[1].nome = "valor".into();
        e.depois_de_aplicar(nova);
        assert!(!e.sujo());
        assert!(e.resumo().instrucoes.is_empty(), "{:?}", e.resumo().instrucoes);
    }

    #[test]
    fn rotulo_do_algoritmo_diz_quando_copia() {
        let copia = Algoritmo { nivel: Nivel::CopiaTabela, motivo: String::new() };
        assert_eq!(rotulo_algoritmo(&copia), "vai copiar a tabela");
    }
}
