//! Estado da edição de uma tabela (#35), sem interface: o rascunho, a tabela como foi lida, o
//! desfazer e o resumo que a tela mostra (SQL, problemas, mudanças, bloqueios e avisos). As regras
//! são de `mygui_core::table_edit`; aqui só guarda-se o estado e pergunta-se a elas.
use mygui_core::table_edit::{
    Algoritmo, Alteracao, ChaveRascunho, ColunaIndiceRascunho, EdicaoError, Escolha, EscolhaError, IndiceRascunho,
    Item, Mudanca, Nivel, Operacao, Problema, Rascunho, TextosChave, Versao, algoritmo, alterar, com_auto_increment,
    criar, perdas, validar,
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
    /// Motivos em que o SQL sairia incompleto (ex.: perda numa recriação que o editor não lê). Enquanto
    /// houver algum, o SQL não sai: não se aplica, não se copia e não se abre numa aba (ver `sql`).
    pub bloqueios: Vec<String>,
    /// Avisos que não impedem aplicar (ex.: trigger que pode citar a coluna renomeada).
    pub avisos: Vec<String>,
}

impl Resumo {
    /// Alguma mudança apaga dados ou converte valores que podem não caber.
    pub fn perde_dados(&self) -> bool {
        self.mudancas.iter().any(|m| m.perde_dados)
    }

    /// O SQL inteiro, na ordem, quando ele sai completo: sem problema de validação, sem bloqueio e com
    /// alguma instrução. Copiar e abrir numa aba usam só este texto.
    pub fn sql(&self) -> Option<String> {
        let sai = self.problemas.is_empty() && self.bloqueios.is_empty() && !self.instrucoes.is_empty();
        sai.then(|| self.instrucoes.join("\n\n"))
    }

    /// `ALTER` copia a tabela inteira (o servidor reconstrói todos os dados).
    pub fn copia_tabela(&self) -> bool {
        self.algoritmo.as_ref().is_some_and(|a| a.nivel == Nivel::CopiaTabela)
    }

    /// `ALTER` pode copiar a tabela inteira: depende de um dado que o editor não tem (o conjunto de
    /// caracteres de um VARCHAR), então não se afirma que copia.
    pub fn pode_copiar_tabela(&self) -> bool {
        self.algoritmo.as_ref().is_some_and(|a| a.nivel == Nivel::PodeCopiar)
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
        }
    }

    /// Edição de uma tabela lida: o rascunho começa igual à tabela.
    pub fn de(db: &str, lida: LeituraTabela, versao: Versao) -> Edicao {
        let rascunho = Rascunho::de(&lida.tabela);
        Edicao { db: db.into(), modo: Modo::Alterar, lida: Some(lida), rascunho, versao, desfazer: Vec::new() }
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
        }
    }

    /// Edição de campo (nome, tipo, texto): vale direto, sem desfazer próprio.
    pub fn editar_campo(&mut self, f: impl FnOnce(&mut Rascunho)) {
        f(&mut self.rascunho);
    }

    /// Chaves com texto digitado que resolvem agora entram no rascunho. Feito antes de confirmar a
    /// aplicação, para que o que a pessoa confirmou seja o que o rascunho guarda.
    pub fn resolver_pendentes(&mut self) {
        self.rascunho.resolver_pendentes();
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

    /// Há edição não aplicada: o rascunho é diferente do que a tabela tem (ou, ao criar, do vazio).
    /// Comparado pelo conteúdo, não pelo que foi digitado: desfazer até a tabela volta a não estar
    /// sujo, e uma falha ou cancelamento deixa o rascunho sujo, porque ele continua diferente.
    pub fn sujo(&self) -> bool {
        !self.rascunho.equivale(&self.base())
    }

    /// O que a tabela tem agora, como rascunho: o ponto de comparação de `sujo`.
    fn base(&self) -> Rascunho {
        match &self.lida {
            Some(l) => Rascunho::de(&l.tabela),
            None => Rascunho::nova(""),
        }
    }

    /// Depois de aplicar (total ou em parte), a tabela lida passa a ser a que o servidor tem agora.
    /// `aplicado` é o rascunho como estava ao confirmar. Devolve o mapa `id` antigo → `id` novo das
    /// colunas, para a tela manter a seleção.
    ///
    /// Se o servidor não mudou nada (a tabela relida é igual à lida), não se mexe em nada. Se o
    /// rascunho ainda é o confirmado, ele passa a ser a tabela relida (o servidor escreve `int` onde
    /// a pessoa pode ter digitado `int(11)`, e isso não é edição). Se a pessoa mudou algo durante a
    /// execução, o rascunho só é rebaseado, e o desfazer some: as pilhas guardam origens antigas.
    pub fn depois_de_aplicar(&mut self, nova: LeituraTabela, aplicado: &Rascunho) -> Vec<(usize, usize)> {
        self.reler(nova, aplicado, true)
    }

    /// Depois de parar no meio (uma instrução passou, outra falhou): o que faltou continua no
    /// rascunho, rebaseado na tabela relida. Nunca troca o rascunho inteiro, senão o que faltou
    /// sumiria. Por isso o mapa de ids é a identidade.
    pub fn depois_de_parar(&mut self, nova: LeituraTabela, aplicado: &Rascunho) -> Vec<(usize, usize)> {
        self.reler(nova, aplicado, false)
    }

    /// `completo`: a aplicação terminou toda; só então o rascunho confirmado vira a tabela relida.
    fn reler(&mut self, nova: LeituraTabela, aplicado: &Rascunho, completo: bool) -> Vec<(usize, usize)> {
        let antes: Vec<usize> = self.rascunho.colunas.iter().map(|c| c.id).collect();
        if self.lida.as_ref() == Some(&nova) {
            return antes.iter().map(|&id| (id, id)).collect();
        }
        let mapa = if completo && self.rascunho.equivale(aplicado) {
            self.rascunho = Rascunho::de(&nova.tabela);
            antes.into_iter().zip(self.rascunho.colunas.iter().map(|c| c.id)).collect()
        } else {
            self.rascunho.rebasear(&nova.tabela, aplicado);
            antes.iter().map(|&id| (id, id)).collect()
        };
        self.lida = Some(nova);
        self.modo = Modo::Alterar;
        self.desfazer.clear();
        mapa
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
    /// usam a coluna saem: o `ALTER` mostra essas mudanças. Chave com texto digitado não sai: o texto
    /// é o que a pessoa escreveu, e ele pode resolver numa coluna que ainda vai ser criada.
    pub fn remover_coluna(&mut self, id: usize) {
        self.editar(|r| {
            r.colunas.retain(|c| c.id != id);
            for ix in &mut r.indices {
                ix.colunas.retain(|c| c.coluna != id);
            }
            // índice sem nenhuma coluna não é válido: sai junto
            r.indices.retain(|ix| !ix.colunas.is_empty());
            let digitadas: Vec<usize> = r.chaves_digitadas.iter().map(|(k, _)| *k).collect();
            r.retirar_chaves(|k, f| f.colunas.contains(&id) && !digitadas.contains(&k));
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
        self.editar(|r| r.retirar_chaves(|k, _| k == i));
    }

    /// Textos de uma FK (nome, colunas locais, tabela e referenciadas), como a pessoa digitou. Texto que
    /// não resolve (coluna que não existe) fica digitado no rascunho: a validação mostra o motivo, Aplicar
    /// fica bloqueado e o rascunho conta como sujo. Devolve o motivo nesse caso.
    pub fn definir_chave(&mut self, i: usize, texto: TextosChave) -> Result<(), String> {
        let mut resultado = Ok(());
        self.editar_campo(|r| resultado = r.definir_chave(i, texto));
        resultado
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
        // chave com texto digitado entra aqui como resolvida, se a coluna que ela nomeia já existe; o
        // rascunho guardado só muda quando a pessoa confirma (`resolver_pendentes`)
        let mut resolvido = self.rascunho.clone();
        resolvido.resolver_pendentes();
        let rascunho = &resolvido;
        let problemas = validar(rascunho);
        let mut bloqueios = Vec::new();
        let mut avisos = Vec::new();
        let mut instrucoes = Vec::new();
        let mut mudancas = Vec::new();
        let mut algo = None;

        match self.modo {
            Modo::Criar => {
                if problemas.is_empty() {
                    match criar(rascunho) {
                        Ok(sql) => instrucoes.push(sql),
                        Err(e) => bloqueios.push(e.to_string()),
                    }
                }
            }
            Modo::Alterar => {
                if let Some(lida) = &self.lida {
                    let mut recriados: Vec<Item> = Vec::new();
                    if problemas.is_empty() {
                        match alterar(&lida.tabela, rascunho, self.versao) {
                            Ok(Alteracao { instrucoes: i, mudancas: m, recriados: r, .. }) => {
                                if !i.is_empty() {
                                    algo = Some(algoritmo(&m, self.versao));
                                }
                                instrucoes = i;
                                mudancas = m;
                                recriados = r;
                            }
                            Err(EdicaoError::Invalido(p)) => {
                                bloqueios.push(format!("{} problema(s) de validação", p.len()))
                            }
                            Err(EdicaoError::OrigemDesconhecida(n)) => {
                                bloqueios.push(format!("o item de origem `{n}` não existe mais na tabela"));
                            }
                        }
                    }
                    // o que a recriação de um item apagaria, pelo que o modelo não lê: só bloqueia
                    // a mudança que recria esse item
                    bloqueios.extend(perdas(&recriados, lida.sobras.as_deref()));
                    if !lida.avisos.is_empty() {
                        bloqueios.push(format!(
                            "a tabela tem recursos que o editor não representa e não garante preservá-los: {}",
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
        }
        Resumo { instrucoes, problemas, mudancas, algoritmo: algo, bloqueios, avisos }
    }
}

/// Texto do `Algoritmo` para a tela: `instantâneo`, `não copia` ou `vai copiar a tabela`.
pub fn rotulo_algoritmo(a: &Algoritmo) -> &'static str {
    use mygui_core::table_edit::Nivel;
    match a.nivel {
        Nivel::Instantaneo => "instantâneo",
        Nivel::NoLugar => "não é instantâneo: não copia a tabela",
        Nivel::PodeCopiar => "pode copiar a tabela",
        Nivel::CopiaTabela => "vai copiar a tabela",
    }
}

/// Aviso de uma alteração que não é `ALGORITHM=INSTANT` mas também não copia a tabela (o nível
/// `NoLugar`). Uma frase só, com o motivo no fim entre parênteses (ele já traz a versão do servidor).
pub fn aviso_nao_instantaneo(a: &Algoritmo) -> String {
    format!("A alteração não usa ALGORITHM=INSTANT, mas não copia a tabela ({}).", a.motivo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table_editor::testes::{coluna as col, indice, tabela};
    use mygui_core::table_edit::Nivel;

    #[test]
    fn aviso_nao_instantaneo_e_uma_frase_com_o_motivo_no_fim() {
        let a =
            Algoritmo { nivel: Nivel::NoLugar, motivo: "MySQL 8.4: trocar o tipo exige reescrever as linhas".into() };
        let texto = aviso_nao_instantaneo(&a);
        assert_eq!(
            texto,
            "A alteração não usa ALGORITHM=INSTANT, mas não copia a tabela (MySQL 8.4: trocar o tipo exige reescrever as linhas)."
        );
        // uma frase só: o motivo (que tem ponto na versão, como 8.4) fica dentro do parêntese
        assert!(texto.ends_with(")."), "{texto}");
        assert!(!texto.contains(". "), "uma frase só: {texto}");
    }

    fn lida(avisos: Vec<&str>, gatilhos: Vec<&str>) -> LeituraTabela {
        let mut t = tabela("pedidos", vec![col("id", "int"), col("total", "int")]);
        t.indices = vec![indice("PRIMARY", true, &["id"])];
        LeituraTabela {
            tabela: t,
            avisos: avisos.into_iter().map(String::from).collect(),
            gatilhos: gatilhos.into_iter().map(String::from).collect(),
            sobras: Some(vec![]),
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
        // sem mudança não é bloqueio: o motivo de não aplicar fica no rodapé, uma vez só
        assert!(r.bloqueios.is_empty(), "{:?}", r.bloqueios);
    }

    #[test]
    fn desfazer_ate_a_tabela_volta_a_nao_estar_sujo() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        e.adicionar_coluna();
        assert!(e.sujo());
        assert!(e.desfazer());
        assert!(!e.sujo(), "o rascunho voltou a ser a tabela");
    }

    #[test]
    fn criar_sujo_so_com_algo_digitado() {
        let mut e = Edicao::nova("loja", v());
        assert!(!e.sujo());
        e.editar_campo(|r| r.nome = "clientes".into());
        assert!(e.sujo());
    }

    #[test]
    fn falha_ou_cancelamento_deixa_o_rascunho_sujo() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "valor");
        let aplicado = e.rascunho.clone();
        // a tabela relida é a mesma: nada foi aplicado
        e.depois_de_parar(lida(vec![], vec![]), &aplicado);
        assert!(e.sujo(), "o rascunho continua diferente da tabela");
        assert!(e.resumo().instrucoes.iter().any(|i| i.contains("RENAME COLUMN")), "{:?}", e.resumo().instrucoes);
    }

    #[test]
    fn parada_no_meio_mantem_o_que_faltou() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "valor");
        e.editar_campo(|r| r.comentario = "novo".into());
        let aplicado = e.rascunho.clone();
        // o RENAME passou; o COMMENT falhou. A tabela relida já tem o nome novo, sem o comentário.
        let mut nova = lida(vec![], vec![]);
        nova.tabela.colunas[1].nome = "valor".into();
        e.depois_de_parar(nova, &aplicado);
        assert!(e.sujo(), "o comentário ainda não foi aplicado");
        let r = e.resumo();
        assert!(r.instrucoes.iter().any(|i| i.contains("COMMENT")), "{:?}", r.instrucoes);
        assert!(!r.instrucoes.iter().any(|i| i.contains("RENAME COLUMN")), "o rename já passou: {:?}", r.instrucoes);
    }

    #[test]
    fn editar_durante_a_execucao_deixa_o_rascunho_sujo() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "valor");
        let aplicado = e.rascunho.clone();
        // a pessoa digitou outro nome enquanto a execução rodava
        e.renomear_coluna(id, "valor2");
        let mut nova = lida(vec![], vec![]);
        nova.tabela.colunas[1].nome = "valor".into();
        e.depois_de_aplicar(nova, &aplicado);
        assert!(e.sujo(), "o que foi digitado depois não foi aplicado");
        let r = e.resumo();
        assert!(r.instrucoes.iter().any(|i| i.contains("RENAME COLUMN `valor` TO `valor2`")), "{:?}", r.instrucoes);
    }

    #[test]
    fn sucesso_sem_edicao_nao_fica_sujo_mesmo_com_texto_que_o_servidor_escreve_diferente() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        // `int(11)` digitado; o servidor relê como `int`
        e.editar_campo(|r| r.colunas.iter_mut().find(|c| c.id == id).unwrap().coluna.tipo = "int(11)".into());
        e.renomear_coluna(id, "valor");
        let aplicado = e.rascunho.clone();
        let mut nova = lida(vec![], vec![]);
        nova.tabela.colunas[1].nome = "valor".into();
        let mapa = e.depois_de_aplicar(nova, &aplicado);
        assert!(!e.sujo(), "a tabela relida é o rascunho");
        assert_eq!(mapa.len(), 2);
        assert!(e.resumo().instrucoes.is_empty());
    }

    #[test]
    fn perda_por_sobra_bloqueia_so_a_recriacao_do_item() {
        use mygui_core::table_edit::{Item, Sobra};
        let mut l = lida(vec![], vec![]);
        l.tabela.indices.push(indice("ix_total", false, &["total"]));
        l.sobras = Some(vec![Sobra { item: Item::Indice("ix_total".into()), texto: "COMMENT 'x'".into() }]);
        let mut e = Edicao::de("loja", l.clone(), v());
        // só o índice com comentário muda: bloqueia
        let pos = e.rascunho.indices.iter().position(|ix| ix.nome == "ix_total").unwrap();
        e.definir_unico(pos, true);
        let r = e.resumo();
        assert!(r.bloqueios.iter().any(|b| b.contains("COMMENT 'x'")), "{:?}", r.bloqueios);
        // adicionar outra coluna continua permitido
        let mut e = Edicao::de("loja", l, v());
        e.adicionar_coluna();
        assert!(e.resumo().bloqueios.is_empty(), "{:?}", e.resumo().bloqueios);
    }

    #[test]
    fn sql_so_sai_sem_bloqueio_nem_problema() {
        use mygui_core::table_edit::{Item, Sobra};
        // recriar um índice com sobra (um COMMENT que o editor não lê) bloqueia o SQL inteiro
        let mut l = lida(vec![], vec![]);
        l.tabela.indices.push(indice("ix_total", false, &["total"]));
        l.sobras = Some(vec![Sobra { item: Item::Indice("ix_total".into()), texto: "COMMENT 'x'".into() }]);
        let mut e = Edicao::de("loja", l, v());
        let pos = e.rascunho.indices.iter().position(|ix| ix.nome == "ix_total").unwrap();
        e.definir_unico(pos, true);
        let r = e.resumo();
        assert!(!r.instrucoes.is_empty());
        assert!(r.sql().is_none(), "a perda bloqueia o SQL inteiro: {:?}", r.bloqueios);
        // mudança sem perda sai inteira
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "valor");
        assert!(e.resumo().sql().is_some_and(|s| s.contains("RENAME COLUMN `total` TO `valor`")));
        // campo inválido: o SQL não sai
        e.renomear_coluna(id, "");
        assert!(e.resumo().sql().is_none());
    }

    #[test]
    fn sem_show_create_toda_recriacao_e_nao_garantida() {
        let mut l = lida(vec![], vec![]);
        l.sobras = None;
        let mut e = Edicao::de("loja", l, v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "valor");
        e.editar(|r| r.colunas[1].coluna.tipo = "bigint".into());
        assert!(e.resumo().bloqueios.iter().any(|b| b.contains("não garante")), "{:?}", e.resumo().bloqueios);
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
        let aplicado = e.rascunho.clone();
        let mut nova = lida(vec![], vec![]);
        nova.tabela.colunas[1].nome = "valor".into();
        e.depois_de_aplicar(nova, &aplicado);
        assert!(!e.sujo());
        assert!(e.resumo().instrucoes.is_empty(), "{:?}", e.resumo().instrucoes);
    }

    #[test]
    fn rotulo_do_algoritmo_diz_quando_copia() {
        let copia = Algoritmo { nivel: Nivel::CopiaTabela, motivo: String::new() };
        assert_eq!(rotulo_algoritmo(&copia), "vai copiar a tabela");
    }

    fn texto_fk(locais: &str) -> TextosChave {
        TextosChave {
            nome: "fk_cli".into(),
            locais: locais.into(),
            tabela_ref: "clientes".into(),
            referenciadas: "id".into(),
        }
    }

    #[test]
    fn chave_que_nao_resolve_fica_digitada_bloqueia_e_deixa_sujo() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        e.adicionar_chave();
        let texto = texto_fk("cliente_id");
        assert_eq!(e.definir_chave(0, texto.clone()), Err("a coluna `cliente_id` não existe nesta tabela".into()));
        assert_eq!(e.rascunho.chave_texto(0), Some(texto));
        assert!(e.sujo(), "o texto digitado ainda não foi aplicado");
        let r = e.resumo();
        assert!(r.instrucoes.is_empty());
        assert_eq!(r.bloqueios.first().map(String::as_str), Some("corrija os campos destacados"));
        assert!(r.problemas.iter().any(|p| p.onde == mygui_core::table_edit::Onde::Chave(0)));
    }

    #[test]
    fn coluna_que_faltava_entra_depois_e_a_chave_resolve_no_sql() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        e.adicionar_chave();
        assert!(e.definir_chave(0, texto_fk("cliente_id")).is_err());
        let id = e.adicionar_coluna();
        e.renomear_coluna(id, "cliente_id");
        // o SQL já mostra a chave, mas o texto segue pendente até a confirmação
        let r = e.resumo();
        assert!(r.instrucoes.iter().any(|i| i.contains("FOREIGN KEY (`cliente_id`)")), "{:?}", r.instrucoes);
        assert!(r.bloqueios.is_empty(), "{:?}", r.bloqueios);
        assert_eq!(e.rascunho.chaves_digitadas.len(), 1, "a resolução só entra no rascunho ao confirmar");
        // a pessoa segue digitando outro nome: a chave deixa de resolver, o SQL some e o texto não muda
        e.renomear_coluna(id, "cliente_idx");
        let r = e.resumo();
        assert!(r.instrucoes.is_empty());
        assert!(!r.bloqueios.is_empty());
        assert_eq!(e.rascunho.chave_texto(0).map(|t| t.locais), Some("cliente_id".into()));
        // confirmar com o nome certo grava a chave resolvida
        e.renomear_coluna(id, "cliente_id");
        e.resolver_pendentes();
        assert!(e.rascunho.chaves_digitadas.is_empty());
        assert_eq!(e.rascunho.chaves[0].colunas, vec![id]);
    }

    #[test]
    fn chave_digitada_sobrevive_a_remover_a_coluna_que_a_chave_tinha() {
        let mut l = lida(vec![], vec![]);
        l.tabela.chaves_estrangeiras = vec![mygui_core::schema_diff::ChaveEstrangeira {
            nome: "fk_cli".into(),
            colunas: vec!["total".into()],
            tabela_ref: "clientes".into(),
            colunas_ref: vec!["id".into()],
            on_delete: String::new(),
            on_update: String::new(),
        }];
        let mut e = Edicao::de("loja", l, v());
        let total = e.rascunho.colunas[1].id;
        assert!(e.definir_chave(0, texto_fk("cliente_ref")).is_err());
        // a coluna que a FK usava sai, e o texto digitado da chave fica
        e.remover_coluna(total);
        assert_eq!(e.rascunho.chave_texto(0).map(|t| t.locais), Some("cliente_ref".into()));
        assert!(e.sujo());
        // a coluna que o texto nomeia é criada: a chave resolve no SQL
        let novo = e.adicionar_coluna();
        e.renomear_coluna(novo, "cliente_ref");
        let r = e.resumo();
        assert!(r.instrucoes.iter().any(|i| i.contains("FOREIGN KEY (`cliente_ref`)")), "{:?}", r.instrucoes);
    }

    #[test]
    fn remover_outra_chave_e_desfazer_mantem_o_digitado() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        e.adicionar_chave();
        e.adicionar_chave();
        assert!(e.definir_chave(1, texto_fk("nao_existe")).is_err());
        e.remover_chave(0);
        assert_eq!(e.rascunho.chave_texto(0).map(|t| t.locais), Some("nao_existe".into()), "o texto seguiu a chave");
        assert!(e.desfazer(), "remover a chave 0 pode ser desfeito");
        assert_eq!(e.rascunho.chave_texto(1).map(|t| t.locais), Some("nao_existe".into()));
        assert!(e.sujo());
    }

    #[test]
    fn digitado_durante_a_aplicacao_continua_no_rascunho() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.renomear_coluna(id, "valor");
        let aplicado = e.rascunho.clone();
        // a pessoa adicionou uma chave e digitou algo que não resolve enquanto a execução rodava
        e.adicionar_chave();
        assert!(e.definir_chave(0, texto_fk("nao_existe")).is_err());
        let mut nova = lida(vec![], vec![]);
        nova.tabela.colunas[1].nome = "valor".into();
        e.depois_de_aplicar(nova, &aplicado);
        assert!(e.sujo());
        assert_eq!(e.rascunho.chave_texto(0).map(|t| t.locais), Some("nao_existe".into()));
    }

    #[test]
    fn padrao_expressao_vazia_fica_marcado_e_o_texto_digitado_vira_o_default() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        e.definir_padrao(id, &Escolha::Expressao(String::new())).unwrap();
        assert_eq!(e.rascunho.coluna(id).map(|c| Escolha::de(&c.coluna)), Some(Escolha::Expressao(String::new())));
        let r = e.resumo();
        assert!(r.instrucoes.is_empty());
        assert!(
            r.problemas.iter().any(|p| p.onde == mygui_core::table_edit::Onde::Coluna(id)
                && p.campo == mygui_core::table_edit::CAMPO_PADRAO)
        );
        e.definir_padrao_campo(id, &Escolha::Expressao("uuid()".into())).unwrap();
        let r = e.resumo();
        assert!(r.problemas.is_empty(), "{:?}", r.problemas);
        assert!(r.instrucoes.iter().any(|i| i.contains("DEFAULT (uuid())")), "{:?}", r.instrucoes);
    }

    #[test]
    fn trocar_a_nulidade_acompanha_a_escolha_sem_inventar_padrao() {
        let mut e = Edicao::de("loja", lida(vec![], vec![]), v());
        let id = e.rascunho.colunas[1].id;
        assert_eq!(e.rascunho.coluna(id).map(|c| Escolha::de(&c.coluna)), Some(Escolha::Nulo));
        e.editar(|r| r.colunas[1].coluna.nulo = false);
        assert_eq!(e.rascunho.coluna(id).map(|c| Escolha::de(&c.coluna)), Some(Escolha::Nenhum));
        let sql = e.resumo().instrucoes.join("\n");
        assert!(sql.contains("NOT NULL") && !sql.contains("DEFAULT"), "{sql}");
        e.definir_padrao(id, &Escolha::Texto("0".into())).unwrap();
        e.editar(|r| r.colunas[1].coluna.nulo = true);
        assert_eq!(e.rascunho.coluna(id).map(|c| Escolha::de(&c.coluna)), Some(Escolha::Texto("0".into())));
    }
}
