//! Script que deixa o destino igual à origem (#37). Só gera texto: nunca executa nada.
//!
//! Ordem: views e rotinas que saem ou mudam; FKs que mudam saem; tabelas removidas (comentadas,
//! com as FKs de todas antes dos `DROP TABLE`); tabelas criadas sem FK; um `ALTER` por tabela
//! alterada; FKs criadas no fim; rotinas e depois views. View alterada que aceita `OR REPLACE` é
//! trocada no lugar, sem DROP. Rotina alterada tem a definição antiga comentada logo antes do DROP.
//! O que perde dados, ou que some do banco, sai comentado, em bloco `DESTRUTIVO`. O que depende de
//! algo comentado, ou colide com ele, também sai comentado, em bloco `PENDENTE`, para o script
//! continuar válido sem ele. Essa dependência é calculada até estabilizar.
use std::collections::{BTreeSet, HashMap, HashSet};

use super::diff::{Atributo, Delta, Diferencas, MudancaTabela, coluna_com_collation};
use super::model::{ChaveEstrangeira, Codigo, Coluna, ColunaIndice, Indice, Padrao, Tabela, TipoCodigo};
use super::normalize::{chave_charset, chave_nome, extra_sql};
use crate::column_filter::ident;

/// Script para deixar o destino igual à origem. Vazio quando não há diferença.
pub fn script(dif: &Diferencas) -> String {
    if dif.vazia() {
        return String::new();
    }
    let plano = Plano::de(dif);
    let mut blocos = vec![cabecalho(dif)];
    // A recriação precisa do conjunto inteiro: soltar FKs, índices, colunas e restaurar o apoio.
    let agrupa_recriacao = !plano.recriadas.is_empty();
    let mut recriacoes = Vec::new();

    // Views antes de rotinas: a view pode depender de função, e tudo sai antes das tabelas.
    for tipo in [TipoCodigo::View, TipoCodigo::Procedure, TipoCodigo::Function] {
        for c in &dif.codigo {
            match c {
                Delta::Removido { item, destrutivo } if item.tipo == tipo => {
                    blocos.push(remover_codigo(item, *destrutivo))
                }
                Delta::Alterado { antes, depois, .. } if antes.tipo == tipo => {
                    blocos.extend(soltar_alterado(antes, depois, &plano))
                }
                _ => {}
            }
        }
    }

    // FKs que mudam saem antes de colunas e índices. Se a FK nova fica pendente, a antiga também.
    for t in &dif.tabelas {
        if let Delta::Alterado { antes, mudancas, .. } = t {
            let mut ativas = Vec::new();
            let mut pendentes = Vec::new();
            for c in &mudancas.chaves {
                let velha = match c {
                    Delta::Removido { item, .. } => item,
                    Delta::Alterado { antes: velha, .. } => velha,
                    Delta::Criado(_) => continue,
                };
                let clausula = format!("DROP FOREIGN KEY {}", ident(&velha.nome));
                if plano.fk_pendente(&antes.nome, &velha.nome) {
                    pendentes.push(clausula);
                } else {
                    ativas.push(clausula);
                }
            }
            if !ativas.is_empty() {
                blocos.push(alter(&antes.nome, &ativas));
            }
            if !pendentes.is_empty() {
                let bloco = pendente(&alter(&antes.nome, &pendentes));
                if agrupa_recriacao { recriacoes.push(bloco) } else { blocos.push(bloco) }
            }
        }
    }

    // Tabelas removidas: um bloco só, com as FKs de todas antes dos DROP TABLE (FK circular).
    let removidas: Vec<(&Tabela, bool)> = dif
        .tabelas
        .iter()
        .filter_map(|t| match t {
            Delta::Removido { item, destrutivo } => Some((item, *destrutivo)),
            _ => None,
        })
        .collect();
    if !removidas.is_empty() {
        let mut sql = Vec::new();
        for (t, _) in &removidas {
            for f in &t.chaves_estrangeiras {
                sql.push(alter(&t.nome, &[format!("DROP FOREIGN KEY {}", ident(&f.nome))]));
            }
        }
        for (t, _) in &removidas {
            sql.push(format!("DROP TABLE {};", ident(&t.nome)));
        }
        let nomes: Vec<String> = removidas.iter().map(|(t, _)| ident(&t.nome)).collect();
        let destrutivo = removidas.iter().any(|(_, d)| *d);
        let motivo = format!("remove as tabelas {} e todos os dados nelas", nomes.join(", "));
        blocos.push(bloco(destrutivo, &motivo, &sql.join("\n")));
    }

    for t in &dif.tabelas {
        if let Delta::Criado(t) = t {
            blocos.push(if plano.tabela_pendente(&t.nome) { pendente(&criar_tabela(t)) } else { criar_tabela(t) });
        }
    }

    for t in &dif.tabelas {
        if let Delta::Alterado { antes, depois, mudancas } = t {
            for bloco in alterar_tabela(antes, depois, mudancas, &plano) {
                if agrupa_recriacao && bloco.starts_with("--") { recriacoes.push(bloco) } else { blocos.push(bloco) }
            }
        }
    }

    for bloco in criar_chaves(dif, &plano) {
        if agrupa_recriacao && bloco.starts_with("--") { recriacoes.push(bloco) } else { blocos.push(bloco) }
    }
    if !recriacoes.is_empty() {
        blocos.push(recriacoes.join("\n"));
    }

    // Rotinas antes de views: a view pode chamar função.
    for tipo in [TipoCodigo::Procedure, TipoCodigo::Function] {
        for c in &dif.codigo {
            match c {
                Delta::Criado(c) if c.tipo == tipo => blocos.push(plano.comentar_codigo(c, &criar_codigo(c))),
                Delta::Alterado { depois, .. } if depois.tipo == tipo => {
                    blocos.push(plano.comentar_codigo(depois, &criar_codigo(depois)))
                }
                _ => {}
            }
        }
    }
    // Views criadas ou alteradas. Alterada que aceita `OR REPLACE` troca a definição no lugar: é o
    // texto novo que vai ao banco, e o antigo fica até lá. O par guarda essa definição nova, se houver.
    let views: Vec<(&Codigo, Option<String>)> = dif
        .codigo
        .iter()
        .filter_map(|c| match c {
            Delta::Criado(c) if c.tipo == TipoCodigo::View => Some((c, None)),
            Delta::Alterado { antes, depois, .. } if depois.tipo == TipoCodigo::View => {
                Some((depois, if precisa_drop(antes, depois) { None } else { view_substituivel(&depois.definicao) }))
            }
            _ => None,
        })
        .collect();
    blocos.extend(ordena_views(views).into_iter().map(|(c, troca)| {
        let sql = match troca {
            Some(definicao) => criar_codigo(&Codigo { definicao, ..c.clone() }),
            None => criar_codigo(c),
        };
        plano.comentar_codigo(c, &sql)
    }));

    blocos.join("\n\n") + "\n"
}

/// Código removido do destino. O DROP apaga a definição, então vem comentado quando é destrutivo,
/// com a definição antiga comentada logo abaixo: quem quiser recriar tem o texto à mão.
fn remover_codigo(c: &Codigo, destrutivo: bool) -> String {
    let motivo = format!("remove a {} {} e a definição dela", c.tipo.palavra(), ident(&c.nome));
    bloco(destrutivo, &motivo, &format!("{}\n{}", soltar_codigo(c), comentar(&c.definicao)))
}

/// Código alterado que precisa de DROP antes do CREATE (ver `precisa_drop`). A definição antiga
/// vai comentada logo antes do DROP, para recriar a mão se o CREATE falhar. Se o CREATE é
/// pendente, o DROP também é: um DROP ativo sem o CREATE faria a view sumir.
fn soltar_alterado(antes: &Codigo, depois: &Codigo, p: &Plano) -> Option<String> {
    if !precisa_drop(antes, depois) {
        return None;
    }
    let definicao_antiga =
        comentar(&format!("definição antiga, para recriar se o CREATE falhar:\n{}", criar_codigo(antes)));
    let sql = format!("{definicao_antiga}\n{}", soltar_codigo(antes));
    Some(p.comentar_codigo(depois, &sql))
}

/// Código alterado precisa de DROP antes do CREATE: rotina sempre, view que não aceita `OR REPLACE`,
/// e view que só troca a caixa do nome (o `OR REPLACE` criaria outra e deixaria a antiga).
fn precisa_drop(antes: &Codigo, depois: &Codigo) -> bool {
    depois.tipo != TipoCodigo::View || antes.nome != depois.nome || view_substituivel(&depois.definicao).is_none()
}

/// Definição da view com `OR REPLACE`, para trocá-la sem DROP. O `SHOW CREATE VIEW` começa por
/// `CREATE `, seguido de `ALGORITHM`, `DEFINER` e `SQL SECURITY` se houver. `None` quando a
/// definição não começa assim, ou quando tem `IF NOT EXISTS` (não existe em `CREATE OR REPLACE`).
fn view_substituivel(definicao: &str) -> Option<String> {
    let corpo = definicao.trim();
    if !corpo.get(..7)?.eq_ignore_ascii_case("create ") {
        return None;
    }
    let resto = &corpo[7..];
    let minusculo = resto.to_ascii_lowercase();
    if minusculo.contains(" if not exists ") {
        return None;
    }
    if minusculo.starts_with("or replace ") {
        return Some(corpo.to_string());
    }
    Some(format!("CREATE OR REPLACE {resto}"))
}

/// FK que muda: `antes` é a versão do destino (se existia lá) e `depois` é a da origem.
struct MudancaFk {
    tabela: String,
    antes: Option<ChaveEstrangeira>,
    depois: ChaveEstrangeira,
}

impl MudancaFk {
    /// Colunas locais das duas versões: a antiga continua valendo até o DROP.
    fn colunas_locais(&self) -> Vec<&str> {
        self.antes
            .iter()
            .chain(std::iter::once(&self.depois))
            .flat_map(|f| f.colunas.iter().map(String::as_str))
            .collect()
    }

    /// `(tabela, coluna)` referenciadas pelas duas versões.
    fn colunas_referenciadas(&self) -> Vec<(&str, &str)> {
        self.antes
            .iter()
            .chain(std::iter::once(&self.depois))
            .flat_map(|f| f.colunas_ref.iter().map(move |c| (f.tabela_ref.as_str(), c.as_str())))
            .collect()
    }
}

/// Índice que muda: `antes` e `depois` têm o mesmo nome (`None` quando só existe de um lado).
struct MudancaIndice {
    tabela: String,
    antes: Option<Indice>,
    depois: Option<Indice>,
}

impl MudancaIndice {
    fn nome(&self) -> &str {
        self.antes.as_ref().or(self.depois.as_ref()).map_or("", |i| i.nome.as_str())
    }

    fn versoes(&self) -> impl Iterator<Item = &Indice> {
        self.antes.iter().chain(self.depois.iter())
    }
}

/// Código como fica depois do script: o criado ou o alterado. `None` quando sai do banco.
fn codigo_novo(d: &Delta<Codigo>) -> Option<&Codigo> {
    match d {
        Delta::Criado(c) => Some(c),
        Delta::Alterado { depois, .. } => Some(depois),
        Delta::Removido { .. } => None,
    }
}

fn fks_mudadas(dif: &Diferencas) -> Vec<MudancaFk> {
    let mut out = Vec::new();
    for t in &dif.tabelas {
        match t {
            Delta::Criado(t) => {
                for f in &t.chaves_estrangeiras {
                    out.push(MudancaFk { tabela: t.nome.clone(), antes: None, depois: f.clone() });
                }
            }
            Delta::Alterado { depois, mudancas, .. } => {
                for c in &mudancas.chaves {
                    match c {
                        Delta::Criado(f) => {
                            out.push(MudancaFk { tabela: depois.nome.clone(), antes: None, depois: f.clone() })
                        }
                        Delta::Alterado { antes, depois: f, .. } => out.push(MudancaFk {
                            tabela: depois.nome.clone(),
                            antes: Some(antes.clone()),
                            depois: f.clone(),
                        }),
                        Delta::Removido { .. } => {}
                    }
                }
            }
            Delta::Removido { .. } => {}
        }
    }
    out
}

fn indices_mudados(dif: &Diferencas) -> Vec<MudancaIndice> {
    let mut out = Vec::new();
    for t in &dif.tabelas {
        if let Delta::Alterado { depois, mudancas, .. } = t {
            for i in &mudancas.indices {
                let (antes, depois_ix) = match i {
                    Delta::Criado(ix) => (None, Some(ix.clone())),
                    Delta::Removido { item, .. } => (Some(item.clone()), None),
                    Delta::Alterado { antes, depois, .. } => (Some(antes.clone()), Some(depois.clone())),
                };
                out.push(MudancaIndice { tabela: depois.nome.clone(), antes, depois: depois_ix });
            }
        }
    }
    out
}

/// Quais trocas ficam comentadas, e por quê. Uma coluna comentada trava o que depende dela (índice
/// ou FK), e uma FK antiga que continua no banco trava a coluna dela. Por isso o cálculo repete até
/// estabilizar.
#[derive(Default)]
struct Plano {
    /// Colunas (tabela, coluna em minúsculas) cuja troca fica comentada: destrutiva, pendente ou
    /// com AUTO_INCREMENT mudando.
    comentadas: HashSet<(String, String)>,
    /// Colunas presas por uma FK que continua no banco (de tabela removida ou de FK pendente).
    /// Trocar uma delas de verdade também fica pendente.
    presas: HashSet<(String, String)>,
    /// Colunas que mudam de VIRTUAL/STORED ou de gerada para comum: precisam de DROP + ADD.
    recriadas: HashSet<(String, String)>,
    /// Colunas que perdem AUTO_INCREMENT (ou somem). Se a troca delas fica comentada, a chave que
    /// as segura também fica: o MySQL exige que a coluna AUTO_INCREMENT seja chave.
    ai_sai: HashSet<(String, String)>,
    fk_pendentes: HashSet<(String, String)>,
    indices_pendentes: HashSet<(String, String)>,
    /// Nomes (minúsculos) de FKs de tabelas removidas: continuam no banco enquanto o DROP estiver
    /// comentado, e colidem com uma FK nova de mesmo nome.
    nomes_fk_remanescentes: HashSet<String>,
    /// Tabelas criadas (minúsculas) que pendem por colisão de nome com um objeto removido que fica no
    /// banco, view ou tabela (sem diferença de caixa). O CREATE e as FKs delas vão comentados, e as
    /// FKs que apontam para elas também.
    tabelas_pendentes: HashSet<String>,
    /// Código pendente por colisão ou por citar tabela, coluna ou código pendente: motivo por tipo/nome.
    codigo_pendentes: HashMap<(&'static str, String), String>,
}

impl Plano {
    fn de(dif: &Diferencas) -> Plano {
        let mut p = Plano::default();

        // Tabela e view dividem o nome. Tabela ou view removida continua no banco enquanto o DROP
        // estiver comentado, e criar outra com o mesmo nome colide. Sem diferença de caixa, por segurança.
        let retidos: HashSet<String> = dif
            .tabelas
            .iter()
            .filter_map(|t| match t {
                Delta::Removido { item, .. } => Some(chave_nome(&item.nome)),
                _ => None,
            })
            .chain(dif.codigo.iter().filter_map(|c| match c {
                Delta::Removido { item, .. } if item.tipo == TipoCodigo::View => Some(chave_nome(&item.nome)),
                _ => None,
            }))
            .collect();
        for t in &dif.tabelas {
            if let Delta::Criado(t) = t
                && retidos.contains(&chave_nome(&t.nome))
            {
                p.tabelas_pendentes.insert(chave_nome(&t.nome));
            }
        }
        for c in &dif.codigo {
            if let Delta::Criado(c) = c
                && c.tipo == TipoCodigo::View
                && retidos.contains(&chave_nome(&c.nome))
            {
                p.codigo_pendentes
                    .insert((c.tipo.palavra(), chave_nome(&c.nome)), "depende de alteração comentada".into());
            }
        }

        for t in &dif.tabelas {
            match t {
                Delta::Alterado { depois, mudancas, .. } => {
                    for c in &mudancas.colunas {
                        match c {
                            Delta::Removido { item, destrutivo } => {
                                if *destrutivo {
                                    p.comentadas.insert((depois.nome.clone(), chave_nome(&item.nome)));
                                }
                            }
                            Delta::Alterado { depois: col, mudancas: attrs, .. } => {
                                let chave = (depois.nome.clone(), chave_nome(&col.nome));
                                if attrs.iter().any(|a| a.nome == "expressão gerada" && a.destrutivo) {
                                    p.recriadas.insert(chave.clone());
                                }
                                if attrs.iter().any(|a| a.destrutivo) {
                                    p.comentadas.insert(chave);
                                }
                            }
                            Delta::Criado(_) => {}
                        }
                    }
                }
                Delta::Removido { item, .. } => {
                    p.nomes_fk_remanescentes.extend(item.chaves_estrangeiras.iter().map(|f| chave_nome(&f.nome)));
                    for f in &item.chaves_estrangeiras {
                        for c in &f.colunas_ref {
                            p.presas.insert((f.tabela_ref.clone(), chave_nome(c)));
                        }
                    }
                }
                Delta::Criado(_) => {}
            }
        }

        // AUTO_INCREMENT que ganha coluna: (tabela, coluna, nomes dos índices que começam por ela)
        let mut ai_ganha: Vec<(String, String, Vec<String>)> = Vec::new();
        for t in &dif.tabelas {
            if let Delta::Alterado { antes, depois, .. } = t {
                let (ia, id) = (auto_increment(antes), auto_increment(depois));
                for c in ia.difference(&id) {
                    p.ai_sai.insert((depois.nome.clone(), c.clone()));
                }
                for c in id.difference(&ia) {
                    let chaves = depois
                        .indices
                        .iter()
                        .filter(|ix| ix.colunas.first().is_some_and(|f| chave_nome(&f.nome) == *c))
                        .map(|ix| chave_nome(&ix.nome))
                        .collect();
                    ai_ganha.push((depois.nome.clone(), c.clone(), chaves));
                }
            }
        }

        let fks = fks_mudadas(dif);
        let ixs = indices_mudados(dif);
        let fks_nomes: Vec<String> = fks.iter().map(|f| chave_nome(&f.depois.nome)).collect();
        let fks_depois_cols: Vec<Vec<String>> =
            fks.iter().map(|f| f.depois.colunas.iter().map(|c| chave_nome(c)).collect()).collect();
        let fks_depois_refs: Vec<Vec<String>> =
            fks.iter().map(|f| f.depois.colunas_ref.iter().map(|c| chave_nome(c)).collect()).collect();
        let fks_locais: Vec<Vec<String>> =
            fks.iter().map(|f| f.colunas_locais().into_iter().map(chave_nome).collect()).collect();
        let fks_refs: Vec<Vec<(String, String)>> = fks
            .iter()
            .map(|f| f.colunas_referenciadas().into_iter().map(|(t, c)| (t.to_string(), chave_nome(c))).collect())
            .collect();
        let ixs_nomes: Vec<String> = ixs.iter().map(|m| chave_nome(m.nome())).collect();
        let ixs_depois_cols: Vec<Vec<Vec<String>>> = ixs
            .iter()
            .map(|m| m.depois.iter().map(|ix| ix.colunas.iter().map(|c| chave_nome(&c.nome)).collect()).collect())
            .collect();
        let ixs_antes_col0: Vec<Option<String>> = ixs
            .iter()
            .map(|m| m.antes.as_ref().and_then(|ix| ix.colunas.first()).map(|c| chave_nome(&c.nome)))
            .collect();
        let ixs_versoes_cols: Vec<Vec<Vec<String>>> = ixs
            .iter()
            .map(|m| m.versoes().map(|ix| ix.colunas.iter().map(|c| chave_nome(&c.nome)).collect()).collect())
            .collect();
        let codigos: Vec<((&'static str, String), String)> = dif
            .codigo
            .iter()
            .filter_map(codigo_novo)
            .map(|c| ((c.tipo.palavra(), chave_nome(&c.nome)), c.definicao.to_lowercase()))
            .collect();
        let tabelas_pendentes_min: Vec<String> = p.tabelas_pendentes.iter().map(|t| t.to_lowercase()).collect();
        // FKs que continuam no banco: as de tabelas removidas (DROP comentado) e a versão antiga
        // de cada FK pendente. Elas seguram os índices de origem e de destino que usam.
        let fixas: Vec<(String, ChaveEstrangeira)> = dif
            .tabelas
            .iter()
            .filter_map(|t| match t {
                Delta::Removido { item, .. } => Some(item),
                _ => None,
            })
            .flat_map(|t| t.chaves_estrangeiras.iter().map(move |f| (t.nome.clone(), f.clone())))
            .collect();
        loop {
            let mut mudou = false;
            // Coluna presa que muda de verdade também fica comentada
            for t in &dif.tabelas {
                if let Delta::Alterado { depois, mudancas, .. } = t {
                    for c in &mudancas.colunas {
                        if let Delta::Alterado { depois: col, .. } = c {
                            let chave = (depois.nome.clone(), chave_nome(&col.nome));
                            if p.presas.contains(&chave) && p.comentadas.insert(chave) {
                                mudou = true;
                            }
                        }
                    }
                }
            }
            // AUTO_INCREMENT que ganha coluna fica comentado se outra coluna da tabela perde o dela
            // numa troca comentada (a tabela aceita um só), ou se nenhum índice dela está ativo
            for (tab, col, chaves) in &ai_ganha {
                let outra_saindo = p
                    .ai_sai
                    .iter()
                    .any(|(t, c)| t == tab && p.comentadas.contains(&(t.clone(), c.clone())) && c != col);
                let chaves_pendentes =
                    chaves.iter().all(|nome| p.indices_pendentes.contains(&(tab.clone(), nome.clone())));
                if (outra_saindo || chaves_pendentes) && p.comentadas.insert((tab.clone(), col.clone())) {
                    mudou = true;
                }
            }
            let mut vivas_por_dono: HashMap<&str, Vec<&ChaveEstrangeira>> = HashMap::new();
            let mut vivas_por_ref: HashMap<&str, Vec<&ChaveEstrangeira>> = HashMap::new();
            for (tab, s) in &fixas {
                vivas_por_dono.entry(tab.as_str()).or_default().push(s);
                vivas_por_ref.entry(s.tabela_ref.as_str()).or_default().push(s);
            }
            for (fi, f) in fks.iter().enumerate() {
                if p.fk_pendentes.contains(&(f.tabela.clone(), fks_nomes[fi].clone()))
                    && let Some(a) = f.antes.as_ref()
                {
                    vivas_por_dono.entry(f.tabela.as_str()).or_default().push(a);
                    vivas_por_ref.entry(a.tabela_ref.as_str()).or_default().push(a);
                }
            }
            for (mi, m) in ixs.iter().enumerate() {
                // ADD que toca coluna comentada
                let toca = ixs_depois_cols[mi]
                    .iter()
                    .any(|cols| cols.iter().any(|c| p.comentadas.contains(&(m.tabela.clone(), c.clone()))));
                // DROP de índice que sustenta uma FK que continua no banco, do lado filho ou do pai
                let sustenta_fk = vivas_por_dono.get(m.tabela.as_str()).is_some_and(|vivas| {
                    m.antes.iter().any(|ix| vivas.iter().any(|s| sustenta(&ix.colunas, &s.colunas)))
                }) || vivas_por_ref.get(m.tabela.as_str()).is_some_and(|vivas| {
                    m.antes.iter().any(|ix| vivas.iter().any(|s| sustenta(&ix.colunas, &s.colunas_ref)))
                });
                // DROP de índice de coluna AUTO_INCREMENT que sai comentada
                let saiu_ai = ixs_antes_col0[mi].as_ref().is_some_and(|col| {
                    let k = (m.tabela.clone(), col.clone());
                    p.ai_sai.contains(&k) && p.comentadas.contains(&k)
                });
                let chave = (m.tabela.clone(), ixs_nomes[mi].clone());
                if (toca || sustenta_fk || saiu_ai) && p.indices_pendentes.insert(chave) {
                    mudou = true;
                }
            }
            // Índices pendentes por tabela: só eles podem segurar uma FK.
            let mut indices_pendentes_por_tabela: HashMap<&str, Vec<usize>> = HashMap::new();
            for (mi, m) in ixs.iter().enumerate() {
                if p.indices_pendentes.contains(&(m.tabela.clone(), ixs_nomes[mi].clone())) {
                    indices_pendentes_por_tabela.entry(m.tabela.as_str()).or_default().push(mi);
                }
            }
            for (fi, f) in fks.iter().enumerate() {
                let toca = fks_locais[fi].iter().any(|c| p.comentadas.contains(&(f.tabela.clone(), c.clone())))
                    || fks_refs[fi].iter().any(|(t, c)| p.comentadas.contains(&(t.clone(), c.clone())));
                let colide = p.nomes_fk_remanescentes.contains(&fks_nomes[fi]);
                // Índice pendente que sustenta a FK, do lado filho ou do lado do pai
                let sem_indice_no = |tabela: &str, cols: &[String]| {
                    indices_pendentes_por_tabela.get(tabela).is_some_and(|ids| {
                        ids.iter().any(|&mi| ixs_versoes_cols[mi].iter().any(|ic| sustenta_nomes(ic, cols)))
                    })
                };
                let sem_indice = sem_indice_no(&f.tabela, &fks_depois_cols[fi])
                    || sem_indice_no(&f.depois.tabela_ref, &fks_depois_refs[fi]);
                // FK de tabela criada pendente, ou que aponta para ela: a tabela não existe ao rodar
                let tabela_pendente = p.tabelas_pendentes.contains(&chave_nome(&f.tabela))
                    || p.tabelas_pendentes.contains(&chave_nome(&f.depois.tabela_ref));
                if !(toca || colide || sem_indice || tabela_pendente) {
                    continue;
                }
                if p.fk_pendentes.insert((f.tabela.clone(), fks_nomes[fi].clone())) {
                    mudou = true;
                }
                if f.antes.is_some() {
                    for c in &fks_locais[fi] {
                        if p.presas.insert((f.tabela.clone(), c.clone())) {
                            mudou = true;
                        }
                    }
                    for (t, c) in &fks_refs[fi] {
                        if p.presas.insert((t.clone(), c.clone())) {
                            mudou = true;
                        }
                    }
                }
            }
            // Sem analisar as colunas usadas, citar uma tabela com coluna pendente basta.
            let comentadas_baixas: Vec<(&str, String)> =
                p.comentadas.iter().map(|(t, _)| (t.as_str(), t.to_lowercase())).collect();
            for (chave, definicao) in &codigos {
                if p.codigo_pendentes.contains_key(chave) {
                    continue;
                }
                let coluna = comentadas_baixas.iter().find(|(_, tabela)| menciona_baixo(definicao, tabela));
                let cita = tabelas_pendentes_min.iter().any(|t| menciona_baixo(definicao, t))
                    || p.codigo_pendentes.keys().any(|(_, nome)| menciona_baixo(definicao, &nome.to_lowercase()));
                if coluna.is_some() || cita {
                    let motivo = coluna.map_or_else(
                        || "depende de alteração comentada".into(),
                        |(t, _)| format!("cita a tabela {}, que tem coluna pendente", ident(t)),
                    );
                    p.codigo_pendentes.insert((*chave).clone(), motivo);
                    mudou = true;
                }
            }
            if !mudou {
                break;
            }
        }
        p
    }

    fn fk_pendente(&self, tabela: &str, nome: &str) -> bool {
        self.fk_pendentes.contains(&(tabela.to_string(), chave_nome(nome)))
    }

    fn tabela_pendente(&self, nome: &str) -> bool {
        self.tabelas_pendentes.contains(&chave_nome(nome))
    }

    fn comentar_codigo(&self, c: &Codigo, sql: &str) -> String {
        match self.codigo_pendentes.get(&(c.tipo.palavra(), chave_nome(&c.nome))) {
            Some(motivo) => comentar(&format!("PENDENTE: {motivo}\n{sql}")),
            None => sql.to_string(),
        }
    }

    fn indice_pendente(&self, tabela: &str, nome: &str) -> bool {
        self.indices_pendentes.contains(&(tabela.to_string(), chave_nome(nome)))
    }

    fn coluna_comentada(&self, tabela: &str, coluna: &str) -> bool {
        self.comentadas.contains(&(tabela.to_string(), chave_nome(coluna)))
    }
}

/// Colunas com AUTO_INCREMENT, em minúsculas.
fn auto_increment(t: &Tabela) -> HashSet<String> {
    t.colunas
        .iter()
        .filter(|c| c.extra.to_ascii_lowercase().contains("auto_increment"))
        .map(|c| chave_nome(&c.nome))
        .collect()
}

/// Índice cobre a FK: as colunas da FK são o prefixo das colunas do índice.
fn sustenta(indice: &[ColunaIndice], colunas: &[String]) -> bool {
    colunas.len() <= indice.len() && colunas.iter().zip(indice).all(|(c, i)| chave_nome(c) == chave_nome(&i.nome))
}

/// Como `sustenta`, com os dois lados já em `chave_nome`.
fn sustenta_nomes(indice: &[String], colunas: &[String]) -> bool {
    colunas.len() <= indice.len() && indice[..colunas.len()] == *colunas
}

/// Literal de texto para `COMMENT` e `DEFAULT`: `'` dobrado; `\` e byte nulo escapados. Vale
/// para o `sql_mode` padrão do MySQL e do MariaDB (sem `NO_BACKSLASH_ESCAPES`).
pub(crate) fn texto_sql(valor: &str) -> String {
    let mut out = String::from("'");
    for ch in valor.chars() {
        match ch {
            '\'' => out.push_str("''"),
            '\\' => out.push_str("\\\\"),
            '\0' => out.push_str("\\0"),
            outro => out.push(outro),
        }
    }
    out.push('\'');
    out
}

/// Comenta cada linha física: nada de um nome ou texto vira SQL ativo.
fn comentar(texto: &str) -> String {
    texto.split(['\r', '\n']).map(|linha| format!("-- {linha}")).collect::<Vec<_>>().join("\n")
}

/// Bloco que perde dados vem comentado com o motivo; o resto passa direto.
fn bloco(destrutivo: bool, motivo: &str, sql: &str) -> String {
    if destrutivo { comentar(&format!("DESTRUTIVO: {motivo}\n{sql}")) } else { sql.to_string() }
}

/// Bloco que depende de outro comentado: fica comentado, sem ser destrutivo em si.
fn pendente(sql: &str) -> String {
    comentar(&format!("PENDENTE: depende de alteração comentada\n{sql}"))
}

/// Bloco pendente que também tira coluna destrutiva: vem comentado com o motivo destrutivo.
fn pendente_destrutivo(motivos: &str, sql: &str) -> String {
    comentar(&format!("DESTRUTIVO: {motivos}\nPENDENTE: depende de alteração comentada\n{sql}"))
}

fn cabecalho(dif: &Diferencas) -> String {
    let mut linhas = vec![
        "-- Script gerado pelo my-gui para deixar o destino igual à origem.".to_string(),
        "-- Revise antes de executar: nada foi executado. Blocos DESTRUTIVO estão comentados;".to_string(),
        "-- descomente um a um só se quiser aplicá-los. Um bloco PENDENTE depende de alteração".to_string(),
        "-- comentada: descomente-o junto com o DESTRUTIVO de que depende.".to_string(),
        "-- Índices e chaves estrangeiras que só existem no destino são removidos: o DROP INDEX e o".to_string(),
        "-- DROP FOREIGN KEY deste script ficam ativos, salvo quando o bloco for PENDENTE.".to_string(),
    ];
    for aviso in &dif.avisos {
        linhas.push(comentar(&format!("AVISO: {aviso}")));
    }
    linhas.join("\n")
}

fn alter(tabela: &str, clausulas: &[String]) -> String {
    format!("ALTER TABLE {}\n  {};", ident(tabela), clausulas.join(",\n  "))
}

fn soltar_codigo(c: &Codigo) -> String {
    format!("DROP {} IF EXISTS {};", c.tipo.palavra(), ident(&c.nome))
}

/// Rotina tem `;` dentro de `BEGIN … END`: vai entre `DELIMITER`, como o app já aceita. O
/// delimitador é `$$` (ou mais `$`) e nunca aparece no corpo.
fn criar_codigo(c: &Codigo) -> String {
    let corpo = c.definicao.trim().trim_end_matches(';').trim_end();
    match c.tipo {
        TipoCodigo::View => format!("{corpo};"),
        TipoCodigo::Procedure | TipoCodigo::Function => {
            let mut delimitador = "$$".to_string();
            while corpo.contains(&delimitador) {
                delimitador.push('$');
            }
            format!("DELIMITER {delimitador}\n{corpo}\n{delimitador}\nDELIMITER ;")
        }
    }
}

/// Ordem de criação das views: a que cita outra vem depois dela. Sem dependência, fica a ordem
/// original; um ciclo também cai na ordem original. Cada view leva um valor junto (o que for preciso
/// para criá-la), que não entra na ordem.
fn ordena_views<T>(pendentes: Vec<(&Codigo, T)>) -> Vec<(&Codigo, T)> {
    let n = pendentes.len();
    if n == 0 {
        return Vec::new();
    }
    let definicoes: Vec<String> = pendentes.iter().map(|(v, _)| v.definicao.to_lowercase()).collect();
    let nomes: Vec<String> = pendentes.iter().map(|(v, _)| v.nome.to_lowercase()).collect();
    let mut dependencias = vec![0usize; n];
    let mut reverso: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, definicao) in definicoes.iter().enumerate() {
        for j in 0..n {
            if i == j || pendentes[i].0.nome == pendentes[j].0.nome {
                continue;
            }
            if menciona_baixo(definicao, &nomes[j]) {
                dependencias[i] += 1;
                reverso[j].push(i);
            }
        }
    }
    let mut restantes: BTreeSet<usize> = (0..n).collect();
    let mut prontas: BTreeSet<usize> =
        dependencias.iter().enumerate().filter(|&(_, &grau)| grau == 0).map(|(i, _)| i).collect();
    let mut ordem = Vec::with_capacity(n);
    while let Some(&escolha) = prontas.iter().next().or_else(|| restantes.iter().next()) {
        prontas.remove(&escolha);
        restantes.remove(&escolha);
        ordem.push(escolha);
        for &pred in &reverso[escolha] {
            if restantes.contains(&pred) {
                dependencias[pred] -= 1;
                if dependencias[pred] == 0 {
                    prontas.insert(pred);
                }
            }
        }
    }
    let mut por_indice: Vec<Option<(&Codigo, T)>> = pendentes.into_iter().map(Some).collect();
    let mut ordenadas = Vec::with_capacity(n);
    for i in ordem {
        if let Some(item) = por_indice[i].take() {
            ordenadas.push(item);
        }
    }
    ordenadas
}

/// `definicao` e `nome` já em minúsculas: `definicao` cita `nome` como identificador, com
/// fronteira de palavra (crase ou espaço, por exemplo). Aproximação: uma coluna de mesmo nome
/// também conta, então a view pode ficar pendente à toa. Pendente só comenta o CREATE: nunca apaga nada.
fn menciona_baixo(definicao: &str, nome: &str) -> bool {
    definicao.match_indices(nome).any(|(i, _)| {
        let antes = definicao[..i].chars().next_back();
        let depois = definicao[i + nome.len()..].chars().next();
        !antes.is_some_and(eh_identificador) && !depois.is_some_and(eh_identificador)
    })
}

fn eh_identificador(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn criar_tabela(t: &Tabela) -> String {
    let mut defs: Vec<String> = t.colunas.iter().map(|c| definicao_coluna(c, t, t)).collect();
    defs.extend(t.indices.iter().map(definicao_indice));
    let mut opcoes = Vec::new();
    if !t.engine.is_empty() {
        opcoes.push(format!("ENGINE={}", t.engine));
    }
    if !t.charset.is_empty() {
        opcoes.push(format!("DEFAULT CHARSET={}", t.charset));
    }
    if !t.collation.is_empty() {
        opcoes.push(format!("COLLATE={}", t.collation));
    }
    if !t.comentario.is_empty() {
        opcoes.push(format!("COMMENT={}", texto_sql(&t.comentario)));
    }
    let fim = if opcoes.is_empty() { String::new() } else { format!(" {}", opcoes.join(" ")) };
    format!("CREATE TABLE {} (\n  {}\n){fim};", ident(&t.nome), defs.join(",\n  "))
}

/// Padrão como SQL. Expressão de função (`uuid()`) vai entre parênteses, como o MySQL exige; as
/// que já são aceitas assim (`current_timestamp`, `now()`, literais de bit e hex) e as já
/// entre parênteses saem como estão.
fn padrao_sql(padrao: &Padrao) -> String {
    match padrao {
        Padrao::Texto(texto) => texto_sql(texto),
        Padrao::Expressao(expressao) => {
            let minusculo = expressao.trim().to_ascii_lowercase();
            let pronta = ["current_timestamp", "now(", "b'", "x'", "0x", "("].iter().any(|p| minusculo.starts_with(p));
            if pronta { expressao.clone() } else { format!("({expressao})") }
        }
    }
}

/// Definição de coluna para `CREATE TABLE`, `MODIFY` e `ADD`. A collation vem logo após o tipo.
/// Gerada não leva `DEFAULT` (a expressão define o valor) nem `NULL`; `NOT NULL` é mantido.
pub(crate) fn definicao_coluna(c: &Coluna, t: &Tabela, antes: &Tabela) -> String {
    let herdada;
    let c = if chave_charset(&t.collation) != chave_charset(&antes.collation) && c.collation.is_none() {
        herdada = coluna_com_collation(c, t);
        &herdada
    } else {
        c
    };
    let mut s = format!("{} {}", ident(&c.nome), c.tipo.trim());
    if let Some(collation) = &c.collation {
        let charset = collation.split('_').next().unwrap_or_default();
        if chave_charset(charset) != chave_charset(&antes.charset) {
            s += &format!(" CHARACTER SET {charset}");
        }
        s += &format!(" COLLATE {collation}");
    }
    match &c.gerada {
        Some(g) => {
            let armazenamento = if g.armazenada { "STORED" } else { "VIRTUAL" };
            s += &format!(" AS ({}) {armazenamento}", g.expressao);
            if !c.nulo {
                s += " NOT NULL";
            }
        }
        None => {
            s += if c.nulo { " NULL" } else { " NOT NULL" };
            if let Some(padrao) = &c.padrao {
                s += &format!(" DEFAULT {}", padrao_sql(padrao));
            }
        }
    }
    let extra = extra_sql(&c.extra);
    if !extra.is_empty() {
        s += &format!(" {extra}");
    }
    if !c.comentario.is_empty() {
        s += &format!(" COMMENT {}", texto_sql(&c.comentario));
    }
    s
}

fn colunas_do_indice_sql(i: &Indice) -> String {
    i.colunas
        .iter()
        .map(|c| {
            let prefixo = c.prefixo.map_or_else(String::new, |p| format!("({p})"));
            let ordem = if c.desc { " DESC" } else { "" };
            format!("{}{prefixo}{ordem}", ident(&c.nome))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Definição de índice (`PRIMARY KEY`, `UNIQUE INDEX`, `FULLTEXT INDEX`…), sem o `ADD`.
pub(crate) fn definicao_indice(i: &Indice) -> String {
    let colunas = colunas_do_indice_sql(i);
    if i.nome == "PRIMARY" {
        return format!("PRIMARY KEY ({colunas})");
    }
    let tipo = i.tipo.to_ascii_uppercase();
    let mut s = match tipo.as_str() {
        "FULLTEXT" | "SPATIAL" => format!("{tipo} INDEX "),
        _ if i.unico => "UNIQUE INDEX ".to_string(),
        _ => "INDEX ".to_string(),
    };
    s += &ident(&i.nome);
    s.push(' ');
    if !matches!(tipo.as_str(), "" | "BTREE" | "FULLTEXT" | "SPATIAL") {
        s += &format!("USING {tipo} ");
    }
    s += &format!("({colunas})");
    s
}

pub(crate) fn drop_indice(i: &Indice) -> String {
    if i.nome == "PRIMARY" { "DROP PRIMARY KEY".to_string() } else { format!("DROP INDEX {}", ident(&i.nome)) }
}

pub(crate) fn definicao_chave(f: &ChaveEstrangeira) -> String {
    let colunas: Vec<String> = f.colunas.iter().map(|c| ident(c)).collect();
    let refs: Vec<String> = f.colunas_ref.iter().map(|c| ident(c)).collect();
    let mut s = format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
        ident(&f.nome),
        colunas.join(", "),
        ident(&f.tabela_ref),
        refs.join(", ")
    );
    if !f.on_delete.is_empty() {
        s += &format!(" ON DELETE {}", f.on_delete);
    }
    if !f.on_update.is_empty() {
        s += &format!(" ON UPDATE {}", f.on_update);
    }
    s
}

/// Descreve o que a mudança destrutiva de uma coluna altera, para o motivo no comentário.
fn descreve(tabela: &str, coluna: &str, mudancas: &[Atributo]) -> String {
    let lista: Vec<String> =
        mudancas.iter().filter(|a| a.destrutivo).map(|a| format!("{}: {} → {}", a.nome, a.antes, a.depois)).collect();
    format!("altera {}.{}: {}", ident(tabela), ident(coluna), lista.join("; "))
}

/// Posição da coluna na origem: `FIRST` ou `AFTER anterior`. Sem posição só quando a coluna
/// anterior é uma coluna nova que fica pendente (comentada), porque ela não existirá ao rodar.
fn posicao(t: &Tabela, col: &Coluna, m: &MudancaTabela, p: &Plano) -> String {
    match t.colunas.iter().position(|c| c.nome == col.nome) {
        Some(0) => " FIRST".to_string(),
        Some(i) => {
            let anterior = &t.colunas[i - 1].nome;
            let nova_pendente = m.colunas.iter().any(|c| matches!(c, Delta::Criado(x) if x.nome == *anterior))
                && p.coluna_comentada(&t.nome, anterior);
            if nova_pendente { String::new() } else { format!(" AFTER {}", ident(anterior)) }
        }
        None => String::new(),
    }
}

/// Nome do índice de um delta de índice.
fn nome_indice_delta(d: &Delta<Indice>) -> &str {
    match d {
        Delta::Criado(ix) | Delta::Alterado { depois: ix, .. } => &ix.nome,
        Delta::Removido { item, .. } => &item.nome,
    }
}

/// Coluna gerada que muda de VIRTUAL/STORED: DROP + ADD. Os índices da origem que usam a coluna e
/// não estão no diff saem no mesmo DROP e voltam no ADD, porque o `DROP COLUMN` tiraria a coluna
/// deles. O ADD vai em outro `ALTER` para o `ADD INDEX` ver a coluna nova.
fn recriacao(antes: &Tabela, t: &Tabela, colunas: &[&Coluna], m: &MudancaTabela, p: &Plano) -> String {
    let tab = t.nome.as_str();
    let outros: Vec<&Indice> = t
        .indices
        .iter()
        .filter(|ix| {
            ix.colunas.iter().any(|c| colunas.iter().any(|col| chave_nome(&c.nome) == chave_nome(&col.nome)))
                && !m.indices.iter().any(|d| nome_indice_delta(d) == ix.nome)
        })
        .collect();
    let mut drops: Vec<String> = outros.iter().map(|ix| drop_indice(ix)).collect();
    drops.extend(colunas.iter().map(|col| format!("DROP COLUMN {}", ident(&col.nome))));
    let mut adds: Vec<String> = colunas
        .iter()
        .map(|col| format!("ADD COLUMN {}{}", definicao_coluna(col, t, antes), posicao(t, col, m, p)))
        .collect();
    adds.extend(outros.iter().map(|ix| format!("ADD {}", definicao_indice(ix))));
    format!("{}\n{}", alter(tab, &drops), alter(tab, &adds))
}

/// Blocos de uma tabela alterada. No `ALTER` ativo: DROP INDEX, colunas, ADD INDEX e opções,
/// nessa ordem. Destrutivo vai em bloco comentado próprio. Todas as trocas pendentes da tabela
/// vão num `ALTER` comentado só, marcado `PENDENTE`.
fn alterar_tabela(antes: &Tabela, t: &Tabela, m: &MudancaTabela, p: &Plano) -> Vec<String> {
    let tab = t.nome.as_str();
    // (fase, cláusula, pendente)
    let mut clausulas: Vec<(u8, String, bool)> = Vec::new();
    let mut destrutivos: Vec<String> = Vec::new();
    // Motivos das colunas destrutivas que saem junto com um bloco pendente
    let mut motivos_pendentes: Vec<String> = Vec::new();
    let charset_pendente = m.colunas.iter().any(|c| {
        matches!(c, Delta::Alterado { depois, mudancas, .. }
            if p.coluna_comentada(tab, &depois.nome) && mudancas.iter().any(|a| a.nome == "collation"))
    });
    let mut recriadas = Vec::new();
    let mut motivos_recriacao = Vec::new();

    for c in &m.colunas {
        match c {
            Delta::Criado(col) => {
                let pend = p.coluna_comentada(tab, &col.nome);
                clausulas.push((
                    1,
                    format!("ADD COLUMN {}{}", definicao_coluna(col, t, antes), posicao(t, col, m, p)),
                    pend,
                ));
            }
            Delta::Removido { item, destrutivo } => {
                let motivo = format!("remove a coluna {}.{} e os dados nela", ident(tab), ident(&item.nome));
                let drop = format!("DROP COLUMN {}", ident(&item.nome));
                if *destrutivo && coluna_em_indice_pendente(m, p, tab, &item.nome) {
                    // O índice que usa a coluna sai no mesmo ALTER comentado: se a coluna sumisse
                    // antes, o DROP do índice falharia ao descomentar.
                    clausulas.push((1, drop, true));
                    motivos_pendentes.push(motivo);
                } else if *destrutivo {
                    destrutivos.push(bloco(true, &motivo, &alter(tab, &[drop])));
                } else {
                    clausulas.push((1, drop, p.coluna_comentada(tab, &item.nome)));
                }
            }
            Delta::Alterado { depois: col, mudancas, .. } => {
                let sufixo =
                    if mudancas.iter().any(|a| a.nome == "posição") { posicao(t, col, m, p) } else { String::new() };
                let modify = format!("MODIFY COLUMN {}{sufixo}", definicao_coluna(col, t, antes));
                if mudancas.iter().any(|a| a.destrutivo) {
                    let motivo = descreve(tab, &col.nome, mudancas);
                    if p.recriadas.contains(&(tab.to_string(), chave_nome(&col.nome))) {
                        recriadas.push(col);
                        motivos_recriacao.push(motivo);
                    } else if charset_pendente && mudancas.iter().any(|a| a.nome == "collation") {
                        clausulas.push((1, modify, true));
                        motivos_pendentes.push(motivo);
                    } else {
                        destrutivos.push(bloco(true, &motivo, &alter(tab, &[modify])));
                    }
                } else {
                    clausulas.push((1, modify, p.coluna_comentada(tab, &col.nome)));
                }
            }
        }
    }

    let mut indices_antes = Vec::new();
    for m_ix in &m.indices {
        let (antes, depois) = match m_ix {
            Delta::Criado(ix) => (None, Some(ix)),
            Delta::Removido { item, .. } => (Some(item), None),
            Delta::Alterado { antes, depois, .. } => (Some(antes), Some(depois)),
        };
        let nome = antes.or(depois).map_or("", |i| i.nome.as_str());
        let pend = p.indice_pendente(tab, nome);
        if let Some(ix) = antes {
            if pend && !recriadas.is_empty() {
                indices_antes.push(drop_indice(ix));
            } else {
                clausulas.push((0, drop_indice(ix), pend));
            }
        }
        if let Some(ix) = depois {
            clausulas.push((2, format!("ADD {}", definicao_indice(ix)), pend));
        }
    }

    for attr in &m.atributos {
        let opcao = match attr.nome {
            "engine" => format!("ENGINE={}", t.engine),
            "charset" => format!("DEFAULT CHARSET={}", t.charset),
            "collation" => format!("COLLATE={}", t.collation),
            "comentário" => format!("COMMENT={}", texto_sql(&t.comentario)),
            _ => continue,
        };
        clausulas.push((3, opcao, charset_pendente && matches!(attr.nome, "charset" | "collation")));
    }

    clausulas.sort_by_key(|c| c.0);
    let mut ativas = Vec::new();
    let mut pendentes = Vec::new();
    for (_, clausula, pend) in clausulas {
        if pend { pendentes.push(clausula) } else { ativas.push(clausula) }
    }

    let mut blocos = Vec::new();
    if !ativas.is_empty() {
        blocos.push(alter(tab, &ativas));
    }
    if !indices_antes.is_empty() {
        blocos.push(pendente(&alter(tab, &indices_antes)));
    }
    if !recriadas.is_empty() {
        blocos.push(bloco(true, &motivos_recriacao.join("; "), &recriacao(antes, t, &recriadas, m, p)));
    }
    blocos.extend(destrutivos);
    if !pendentes.is_empty() {
        let sql = alter(tab, &pendentes);
        blocos.push(if motivos_pendentes.is_empty() {
            pendente(&sql)
        } else {
            pendente_destrutivo(&motivos_pendentes.join("; "), &sql)
        });
    }
    blocos
}

/// A coluna está num índice pendente da tabela (na versão antiga dele)?
fn coluna_em_indice_pendente(m: &MudancaTabela, p: &Plano, tab: &str, coluna: &str) -> bool {
    m.indices.iter().any(|d| {
        let antes: Option<&Indice> = match d {
            Delta::Criado(_) => None,
            Delta::Removido { item, .. } => Some(item),
            Delta::Alterado { antes, .. } => Some(antes),
        };
        antes.is_some_and(|ix| {
            p.indice_pendente(tab, &ix.nome) && ix.colunas.iter().any(|c| chave_nome(&c.nome) == chave_nome(coluna))
        })
    })
}

/// `ADD CONSTRAINT ... FOREIGN KEY` de tabelas criadas e de FKs criadas ou recriadas, uma
/// `ALTER` por tabela. FK pendente vai comentada.
fn criar_chaves(dif: &Diferencas, p: &Plano) -> Vec<String> {
    let mut blocos = Vec::new();
    for t in &dif.tabelas {
        let (nome, fks): (&str, Vec<&ChaveEstrangeira>) = match t {
            Delta::Criado(t) => (t.nome.as_str(), t.chaves_estrangeiras.iter().collect()),
            Delta::Alterado { depois, mudancas, .. } => (
                depois.nome.as_str(),
                mudancas
                    .chaves
                    .iter()
                    .filter_map(|c| match c {
                        Delta::Criado(f) => Some(f),
                        Delta::Alterado { depois: f, .. } => Some(f),
                        Delta::Removido { .. } => None,
                    })
                    .collect(),
            ),
            Delta::Removido { .. } => continue,
        };
        let mut ativas = Vec::new();
        let mut pendentes = Vec::new();
        for f in fks {
            let clausula = format!("ADD {}", definicao_chave(f));
            if p.fk_pendente(nome, &f.nome) {
                pendentes.push(clausula);
            } else {
                ativas.push(clausula);
            }
        }
        if !ativas.is_empty() {
            blocos.push(alter(nome, &ativas));
        }
        if !pendentes.is_empty() {
            blocos.push(pendente(&alter(nome, &pendentes)));
        }
    }
    blocos
}

#[cfg(test)]
mod tests {
    use super::super::diff::diff;
    use super::super::model::testes::{chave, coluna, indice, tabela};
    use super::super::model::{Banco, Codigo, ColunaGerada, TipoCodigo};
    use super::*;

    fn banco(tabelas: Vec<Tabela>) -> Banco {
        Banco { tabelas, codigo: vec![] }
    }

    fn gera(origem: &Banco, destino: &Banco) -> String {
        script(&diff(origem, destino))
    }

    /// SQL que roda de fato: sem comentários nem linhas vazias.
    fn ativo(sql: &str) -> String {
        sql.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("--")).collect::<Vec<_>>().join("\n")
    }

    fn posicoes(sql: &str, trechos: &[&str]) -> Vec<usize> {
        trechos.iter().map(|t| sql.find(t).unwrap_or_else(|| panic!("falta {t:?} em:\n{sql}"))).collect()
    }

    #[test]
    fn codigo_que_cita_coluna_pendente_tambem_fica_pendente() {
        let mut destino = tabela("itens", vec![coluna("antigo", "int")]);
        destino.colunas[0].extra = "auto_increment".into();
        destino.colunas[0].nulo = false;
        destino.indices = vec![indice("PRIMARY", true, &["antigo"])];
        let mut origem = destino.clone();
        origem.colunas[0].extra.clear();
        origem.colunas[0].tipo = "smallint".into();
        let mut nova = coluna("novo", "int");
        nova.nulo = false;
        nova.extra = "auto_increment".into();
        origem.colunas.push(nova);
        origem.indices = vec![indice("PRIMARY", true, &["novo"])];
        let mut origem = banco(vec![origem]);
        origem.codigo = vec![
            Codigo {
                tipo: TipoCodigo::View,
                nome: "v".into(),
                definicao: "CREATE VIEW v AS SELECT novo FROM itens".into(),
            },
            Codigo { tipo: TipoCodigo::View, nome: "v2".into(), definicao: "CREATE VIEW v2 AS SELECT * FROM v".into() },
            Codigo {
                tipo: TipoCodigo::Function,
                nome: "f".into(),
                definicao: "CREATE FUNCTION f() RETURNS INT RETURN (SELECT novo FROM itens LIMIT 1)".into(),
            },
            Codigo {
                tipo: TipoCodigo::Procedure,
                nome: "p".into(),
                definicao: "CREATE PROCEDURE p() SELECT novo FROM itens".into(),
            },
        ];
        let mut destino = banco(vec![destino]);
        destino.codigo = origem
            .codigo
            .iter()
            .filter(|c| c.tipo != TipoCodigo::View)
            .cloned()
            .map(|mut c| {
                c.definicao = c.definicao.replace("novo", "antigo");
                c
            })
            .collect();
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("coluna pendente"), "{sql}");
        assert!(sql.contains("-- DROP FUNCTION IF EXISTS `f`;"), "{sql}");
        for c in &origem.codigo {
            assert!(sql.contains(&format!("-- {}", c.definicao)), "{sql}");
        }
    }

    #[test]
    fn default_da_tabela_e_conversoes_pendentes_ficam_no_mesmo_bloco() {
        let mut destino = tabela("itens", vec![coluna("nome", "varchar(20)"), coluna("outro", "varchar(20)")]);
        for c in &mut destino.colunas {
            c.collation = Some(destino.collation.clone());
        }
        let mut origem = destino.clone();
        origem.charset = "latin1".into();
        origem.collation = "latin1_swedish_ci".into();
        for c in &mut origem.colunas {
            c.collation = Some(origem.collation.clone());
        }
        let mut nova = coluna("nova", "varchar(20)");
        nova.collation = Some(origem.collation.clone());
        origem.colunas.push(nova);
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        let ativo = ativo(&sql);
        assert!(!ativo.contains("DEFAULT CHARSET") && !ativo.contains("COLLATE="), "{sql}");
        assert!(
            ativo.contains("ADD COLUMN `nova` varchar(20) CHARACTER SET latin1 COLLATE latin1_swedish_ci"),
            "{sql}"
        );
        let bloco = sql.split("\n\n").find(|b| b.contains("DEFAULT CHARSET=latin1")).unwrap();
        assert!(bloco.contains("MODIFY COLUMN `nome`") && bloco.contains("MODIFY COLUMN `outro`"), "{sql}");
    }

    #[test]
    fn colunas_sem_collation_explicita_usam_o_default_da_origem() {
        let destino = tabela("itens", vec![coluna("nome", "varchar(20)"), coluna("outro", "varchar(20)")]);
        let mut origem = destino.clone();
        origem.charset = "latin1".into();
        origem.collation = "latin1_swedish_ci".into();
        origem.colunas.push(coluna("nova", "varchar(20)"));
        let dif = diff(&banco(vec![origem]), &banco(vec![destino]));
        let Delta::Alterado { mudancas, .. } = &dif.tabelas[0] else { panic!("{dif:?}") };
        assert!(mudancas.atributos.iter().filter(|a| matches!(a.nome, "charset" | "collation")).all(|a| a.destrutivo));
        let sql = script(&dif);
        assert_eq!(
            ativo(&sql),
            "ALTER TABLE `itens`\n  ADD COLUMN `nova` varchar(20) CHARACTER SET latin1 COLLATE latin1_swedish_ci NULL AFTER `outro`;",
            "{sql}"
        );
        let bloco = sql.split("\n\n").find(|b| b.contains("DEFAULT CHARSET")).unwrap();
        assert!(bloco.contains("MODIFY COLUMN `nome`") && bloco.contains("MODIFY COLUMN `outro`"), "{sql}");
    }

    #[test]
    fn collation_pendente_por_outro_atributo_tambem_comenta_default() {
        let mut destino = tabela("itens", vec![coluna("nome", "varchar(20)"), coluna("outro", "varchar(20)")]);
        for c in &mut destino.colunas {
            c.collation = Some(destino.collation.clone());
        }
        let mut origem = destino.clone();
        origem.collation = "utf8mb4_bin".into();
        origem.colunas[0].collation = Some(origem.collation.clone());
        origem.colunas[0].tipo = "varchar(10)".into();
        // A segunda coluna e a nova podem mudar ativamente, mas precisam explicitar a collation.
        origem.colunas[1].collation = None;
        origem.colunas[1].comentario = "sintético".into();
        origem.colunas.push(coluna("nova", "varchar(20)"));
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        let ativo = ativo(&sql);
        assert!(!ativo.contains("COLLATE="), "{sql}");
        assert!(ativo.contains("MODIFY COLUMN `outro` varchar(20) COLLATE utf8mb4_bin"), "{sql}");
        assert!(ativo.contains("ADD COLUMN `nova` varchar(20) COLLATE utf8mb4_bin"), "{sql}");
        let bloco = sql.split("\n\n").find(|b| b.contains("COLLATE=utf8mb4_bin")).unwrap();
        assert!(bloco.contains("MODIFY COLUMN `nome` varchar(10)"), "{sql}");
    }

    #[test]
    fn default_sem_texto_afetado_continua_ativo_e_modify_explicita_charset() {
        for texto in [false, true] {
            let mut destino = tabela("itens", vec![coluna("id", "int")]);
            if texto {
                let mut c = coluna("nome", "varchar(20)");
                c.collation = Some("latin1_swedish_ci".into());
                destino.colunas.push(c);
            }
            let mut origem = destino.clone();
            origem.charset = "latin1".into();
            origem.collation = "latin1_swedish_ci".into();
            if texto {
                origem.colunas[1].comentario = "sintético".into();
            }
            let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
            let ativo = ativo(&sql);
            assert!(ativo.contains("DEFAULT CHARSET=latin1") && ativo.contains("COLLATE=latin1_swedish_ci"), "{sql}");
            if texto {
                assert!(
                    ativo.contains("MODIFY COLUMN `nome` varchar(20) CHARACTER SET latin1 COLLATE latin1_swedish_ci"),
                    "{sql}"
                );
            }
            assert!(!sql.contains("DESTRUTIVO:"), "{sql}");
        }
    }

    #[test]
    fn defaults_textuais_do_mysql_sao_citados_no_sql() {
        for valor in ["0x1A", "x'1A'", "b'1", "b'1'", "now(x", "current_timestamp_x"] {
            let mut t = tabela("itens", vec![coluna("nome", "varchar(80)")]);
            t.colunas[0].padrao = Padrao::do_servidor(Some(valor), "", "varchar(80)", false);
            let sql = gera(&banco(vec![t]), &banco(vec![]));
            assert!(ativo(&sql).contains(&format!("DEFAULT '{}'", valor.replace('\'', "''"))), "{sql}");
        }
    }

    #[test]
    fn default_binario_sai_como_hex_sem_aspas_e_vazio_como_texto_vazio() {
        // o padrão binário lido do servidor já vem como `Expressao("0x…")` ou `Texto("")` (ver `schema_read`)
        let mut t =
            tabela("itens", vec![coluna("a", "varbinary(4)"), coluna("b", "binary(2)"), coluna("c", "binary(2)")]);
        t.colunas[0].padrao = Some(Padrao::Expressao("0x0A".into()));
        t.colunas[1].padrao = Some(Padrao::Texto(String::new()));
        t.colunas[2].padrao = Some(Padrao::Expressao("0x6162".into()));
        let sql = gera(&banco(vec![t]), &banco(vec![]));
        assert!(ativo(&sql).contains("`a` varbinary(4) NULL DEFAULT 0x0A"), "{sql}");
        assert!(ativo(&sql).contains("`b` binary(2) NULL DEFAULT ''"), "{sql}");
        assert!(ativo(&sql).contains("`c` binary(2) NULL DEFAULT 0x6162"), "{sql}");
        assert!(!sql.contains("'0x"), "{sql}");
    }

    #[test]
    fn recriacao_de_gerada_solta_fk_no_mesmo_bloco_e_restaura_depois() {
        let mut destino = tabela("itens", vec![coluna("a", "int"), coluna("g", "int")]);
        destino.colunas[1].gerada = Some(ColunaGerada { expressao: "a + 1".into(), armazenada: true });
        destino.indices = vec![indice("ig", false, &["g"])];
        destino.chaves_estrangeiras = vec![chave("fk_g", &["g"], "pai", &["id"])];
        let mut origem = destino.clone();
        origem.colunas[1].gerada = None;
        let mut pai = tabela("pai", vec![coluna("id", "int")]);
        pai.indices = vec![indice("PRIMARY", true, &["id"])];
        let sql = gera(&banco(vec![origem, pai.clone()]), &banco(vec![destino, pai]));
        assert_eq!(ativo(&sql), "", "{sql}");
        let bloco = sql.split("\n\n").find(|b| b.contains("DROP COLUMN `g`")).unwrap();
        assert!(bloco.contains("DROP FOREIGN KEY `fk_g`"), "{sql}");
        let ordem = posicoes(
            &sql,
            &[
                "DROP FOREIGN KEY `fk_g`",
                "DROP INDEX `ig`",
                "DROP COLUMN `g`",
                "ADD COLUMN `g`",
                "ADD INDEX `ig`",
                "ADD CONSTRAINT `fk_g`",
            ],
        );
        assert!(ordem.windows(2).all(|p| p[0] < p[1]), "{sql}");
        assert_eq!(sql.matches("DROP FOREIGN KEY `fk_g`").count(), 1);
    }

    #[test]
    fn recriacao_composta_com_fk_recebida_e_indice_alterado_preserva_ordem() {
        for altera_indice in [false, true] {
            let mut pai = tabela("pai", vec![coluna("a", "int"), coluna("g", "int"), coluna("h", "int")]);
            for c in &mut pai.colunas[1..] {
                c.gerada = Some(ColunaGerada { expressao: "a + 1".into(), armazenada: true });
            }
            pai.indices = vec![indice("igh", false, &["g", "h"])];
            let mut filho = tabela("filho", vec![coluna("g", "int"), coluna("h", "int")]);
            filho.indices = vec![indice("ifgh", false, &["g", "h"])];
            filho.chaves_estrangeiras = vec![chave("fk_gh", &["g", "h"], "pai", &["g", "h"])];
            let mut novo = pai.clone();
            for c in &mut novo.colunas[1..] {
                c.gerada = None;
            }
            if altera_indice {
                novo.indices[0].unico = true;
            }
            // Filho primeiro para também testar a FK recebida de outra tabela.
            let sql = gera(&banco(vec![filho.clone(), novo]), &banco(vec![filho, pai]));
            assert_eq!(ativo(&sql), "", "{sql}");
            let bloco = sql.split("\n\n").find(|b| b.contains("DROP COLUMN `g`")).unwrap();
            assert!(bloco.contains("DROP FOREIGN KEY `fk_gh`") && bloco.contains("ADD CONSTRAINT `fk_gh`"), "{sql}");
            let ordem = posicoes(
                &sql,
                &[
                    "DROP FOREIGN KEY `fk_gh`",
                    "DROP INDEX `igh`",
                    "DROP COLUMN `g`",
                    "DROP COLUMN `h`",
                    "ADD COLUMN `g`",
                    "ADD COLUMN `h`",
                    if altera_indice { "ADD UNIQUE INDEX `igh`" } else { "ADD INDEX `igh`" },
                    "ADD CONSTRAINT `fk_gh`",
                ],
            );
            assert!(ordem.windows(2).all(|p| p[0] < p[1]), "{sql}");
            assert_eq!(sql.matches("DROP FOREIGN KEY `fk_gh`").count(), 1);
            assert_eq!(sql.matches("DROP INDEX `igh`").count(), 1);
        }
    }

    #[test]
    fn view_alterada_e_rotina_nova_dependentes_de_coluna_pendente_sao_comentadas() {
        let destino = tabela("itens", vec![coluna("nome", "varchar(80)")]);
        let mut origem = destino.clone();
        origem.colunas[0].tipo = "varchar(40)".into();
        let mut origem = banco(vec![origem]);
        origem.codigo = vec![
            Codigo {
                tipo: TipoCodigo::View,
                nome: "v".into(),
                definicao: "CREATE VIEW v AS SELECT nome FROM itens".into(),
            },
            Codigo {
                tipo: TipoCodigo::Function,
                nome: "f".into(),
                definicao: "CREATE FUNCTION f() RETURNS INT RETURN (SELECT COUNT(*) FROM v)".into(),
            },
            Codigo {
                tipo: TipoCodigo::Procedure,
                nome: "p".into(),
                definicao: "CREATE PROCEDURE p() SELECT f()".into(),
            },
        ];
        let mut destino = banco(vec![destino]);
        destino.codigo =
            vec![Codigo { tipo: TipoCodigo::View, nome: "v".into(), definicao: "CREATE VIEW v AS SELECT 1".into() }];
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("-- CREATE OR REPLACE VIEW v AS SELECT nome FROM itens;"), "{sql}");
        assert!(sql.contains("-- CREATE FUNCTION f()") && sql.contains("-- CREATE PROCEDURE p()"), "{sql}");
        assert!(!sql.contains("DROP VIEW"), "{sql}");
    }

    #[test]
    fn bancos_iguais_geram_script_vazio() {
        let mut origem = tabela("clientes", vec![coluna("id", "int(10) unsigned")]);
        origem.colunas[0].nulo = false;
        origem.indices = vec![indice("PRIMARY", true, &["id"])];
        origem.charset = "utf8mb3".into();
        origem.collation = "utf8mb3_general_ci".into();
        let mut destino = tabela("clientes", vec![coluna("id", "int unsigned")]);
        destino.colunas[0].nulo = false;
        destino.indices = vec![indice("PRIMARY", true, &["id"])];
        destino.charset = "utf8".into();
        destino.collation = "utf8_general_ci".into();
        assert_eq!(gera(&banco(vec![origem]), &banco(vec![destino])), "");
    }

    #[test]
    fn cria_tabela_e_fks_circulares_no_fim() {
        let mut a = tabela("a", vec![coluna("id", "int"), coluna("b_id", "int")]);
        a.indices = vec![indice("PRIMARY", true, &["id"])];
        a.chaves_estrangeiras = vec![chave("fk_a_b", &["b_id"], "b", &["id"])];
        let mut b = tabela("b", vec![coluna("id", "int"), coluna("a_id", "int")]);
        b.indices = vec![indice("PRIMARY", true, &["id"])];
        b.chaves_estrangeiras = vec![chave("fk_b_a", &["a_id"], "a", &["id"])];
        let sql = gera(&banco(vec![a, b]), &banco(vec![]));
        let p = posicoes(
            &sql,
            &["CREATE TABLE `a`", "CREATE TABLE `b`", "ADD CONSTRAINT `fk_a_b`", "ADD CONSTRAINT `fk_b_a`"],
        );
        assert!(p[0] < p[2] && p[1] < p[2] && p[1] < p[3], "{sql}");
        assert_eq!(sql.matches("CREATE TABLE").count(), 2, "{sql}");
        assert!(sql.contains("PRIMARY KEY (`id`)"));
        assert!(sql.contains("ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci"));
    }

    #[test]
    fn nomes_com_crase_e_fk_composta() {
        let mut filho = tabela("pe`dido", vec![coluna("cli`e", "int"), coluna("ano", "int")]);
        filho.chaves_estrangeiras = vec![chave("fk`c", &["cli`e", "ano"], "cli`entes", &["id", "ano"])];
        let sql = gera(&banco(vec![filho]), &banco(vec![]));
        assert!(sql.contains("CREATE TABLE `pe``dido`"), "{sql}");
        assert!(sql.contains("`cli``e` int NULL"), "{sql}");
        assert!(
            sql.contains("ADD CONSTRAINT `fk``c` FOREIGN KEY (`cli``e`, `ano`) REFERENCES `cli``entes` (`id`, `ano`)"),
            "{sql}"
        );
    }

    #[test]
    fn remocao_de_coluna_e_destrutiva_e_fica_comentada() {
        let origem = banco(vec![tabela("t", vec![coluna("a", "int")])]);
        let destino = banco(vec![tabela("t", vec![coluna("a", "int"), coluna("b", "int")])]);
        let sql = gera(&origem, &destino);
        assert!(sql.contains("-- DESTRUTIVO: remove a coluna `t`.`b` e os dados nela"), "{sql}");
        assert!(sql.contains("-- ALTER TABLE `t`\n--   DROP COLUMN `b`;"), "{sql}");
        assert_eq!(ativo(&sql), "");
    }

    #[test]
    fn tabela_removida_fica_comentada_e_ativo_continua_valido() {
        let origem = banco(vec![tabela("ok", vec![coluna("id", "int")])]);
        let destino = banco(vec![tabela("ok", vec![coluna("id", "int")]), tabela("velha", vec![coluna("id", "int")])]);
        let sql = gera(&origem, &destino);
        assert!(sql.contains("-- DROP TABLE `velha`;"), "{sql}");
        assert_eq!(ativo(&sql), "");
    }

    #[test]
    fn ciclo_de_tabelas_removidas_solta_as_fks_antes_dos_drops() {
        let mut a = tabela("a", vec![coluna("id", "int"), coluna("b_id", "int")]);
        a.chaves_estrangeiras = vec![chave("fk_a_b", &["b_id"], "b", &["id"])];
        let mut b = tabela("b", vec![coluna("id", "int"), coluna("a_id", "int")]);
        b.chaves_estrangeiras = vec![chave("fk_b_a", &["a_id"], "a", &["id"])];
        let sql = gera(&banco(vec![]), &banco(vec![a, b]));
        assert_eq!(ativo(&sql), "");
        let p = posicoes(
            &sql,
            &[
                "--   DROP FOREIGN KEY `fk_a_b`;",
                "--   DROP FOREIGN KEY `fk_b_a`;",
                "-- DROP TABLE `a`;",
                "-- DROP TABLE `b`;",
            ],
        );
        assert!(p[0] < p[2] && p[1] < p[2] && p[1] < p[3], "{sql}");
    }

    #[test]
    fn fk_removida_com_tabela_pai_alterada_trava_a_coluna_pai() {
        // `pedidos` some (comentada), mas a FK dela continua apontando para `clientes.id`:
        // trocar o tipo de `id` ativamente falharia, então a troca fica pendente.
        let origem = banco(vec![tabela("clientes", vec![coluna("id", "bigint")])]);
        let destino = banco(vec![
            tabela("clientes", vec![coluna("id", "int")]),
            Tabela {
                chaves_estrangeiras: vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])],
                ..tabela("pedidos", vec![coluna("cliente_id", "int")])
            },
        ]);
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("-- ALTER TABLE `clientes`\n--   MODIFY COLUMN `id` bigint"), "{sql}");
    }

    #[test]
    fn mudanca_destrutiva_comenta_cada_linha_fisica() {
        let mut origem = tabela("t", vec![coluna("a", "tinyint")]);
        origem.colunas[0].comentario = "it's \\ ok\nDROP TABLE x;".into();
        let destino = banco(vec![tabela("t", vec![coluna("a", "int")])]);
        let sql = gera(&banco(vec![origem]), &destino);
        let bloco: Vec<&str> = sql.lines().filter(|l| l.contains("MODIFY") || l.contains("DROP TABLE x")).collect();
        assert!(!bloco.is_empty(), "{sql}");
        for linha in bloco {
            assert!(linha.starts_with("-- "), "{linha}\n{sql}");
        }
        assert!(sql.contains("COMMENT 'it''s \\\\ ok"), "{sql}");
        assert_eq!(ativo(&sql), "");
    }

    #[test]
    fn nao_null_em_coluna_que_aceitava_null_e_destrutivo() {
        let mut origem = tabela("t", vec![coluna("a", "int")]);
        origem.colunas[0].nulo = false;
        origem.colunas[0].padrao = Some(Padrao::Texto("0".into()));
        let destino = tabela("t", vec![coluna("a", "int")]);
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        assert!(sql.contains("-- DESTRUTIVO: altera `t`.`a`: nulo: sim → não"), "{sql}");
        assert!(sql.contains("-- ALTER TABLE `t`\n--   MODIFY COLUMN `a` int NOT NULL DEFAULT '0';"), "{sql}");
        assert_eq!(ativo(&sql), "");
    }

    #[test]
    fn fk_igual_com_coluna_destrutiva_nao_perde_a_fk() {
        // NULL → NOT NULL em `cliente_id` é destrutivo. A FK, igual nos dois lados, é recriada:
        // se o DROP saísse ativo e o ADD não, a FK sumiria em silêncio. Os dois ficam comentados.
        let mut origem = tabela("pedidos", vec![coluna("cliente_id", "int")]);
        origem.colunas[0].nulo = false;
        origem.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let mut destino = tabela("pedidos", vec![coluna("cliente_id", "int")]);
        destino.chaves_estrangeiras = origem.chaves_estrangeiras.clone();
        let clientes = tabela("clientes", vec![coluna("id", "int")]);
        let sql = gera(&banco(vec![origem, clientes.clone()]), &banco(vec![destino, clientes]));
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("--   DROP FOREIGN KEY `fk_cli`;"), "{sql}");
        assert!(sql.contains("--   ADD CONSTRAINT `fk_cli` FOREIGN KEY (`cliente_id`)"), "{sql}");
    }

    #[test]
    fn indice_que_perde_coluna_comentada_fica_ativo() {
        // ix(a,b) → ix(a) com `b` saindo: só o DROP toca a coluna comentada, então DROP e ADD
        // continuam ativos, num `ALTER` só. Quem fica comentado é o DROP COLUMN de `b`.
        let mut origem = tabela("t", vec![coluna("a", "int")]);
        origem.indices = vec![indice("ix", false, &["a"])];
        let mut destino = tabela("t", vec![coluna("a", "int"), coluna("b", "int")]);
        destino.indices = vec![indice("ix", false, &["a", "b"])];
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        assert_eq!(ativo(&sql), "ALTER TABLE `t`\n  DROP INDEX `ix`,\n  ADD INDEX `ix` (`a`);", "{sql}");
        assert!(sql.contains("-- DESTRUTIVO: remove a coluna `t`.`b`"), "{sql}");
    }

    #[test]
    fn indice_novo_que_usa_coluna_comentada_fica_pendente() {
        // ADD INDEX em `b` (NULL → NOT NULL, destrutivo): o ADD fica pendente e o índice também.
        let mut origem = tabela("t", vec![coluna("a", "int"), coluna("b", "int")]);
        origem.colunas[1].nulo = false;
        origem.indices = vec![indice("ix_b", false, &["b"])];
        let destino = tabela("t", vec![coluna("a", "int"), coluna("b", "int")]);
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(
            sql.contains(
                "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `t`\n--   ADD INDEX `ix_b` (`b`);"
            ),
            "{sql}"
        );
    }

    #[test]
    fn pk_que_ganha_coluna_comentada_nao_fica_sem_chave() {
        // PK (id) → (id, x), com `x` passando de NULL para NOT NULL (destrutivo): a PK sai toda
        // comentada, para a tabela não ficar sem chave.
        let mut origem = tabela("t", vec![coluna("id", "int"), coluna("x", "int")]);
        origem.colunas[0].nulo = false;
        origem.colunas[1].nulo = false;
        origem.indices = vec![indice("PRIMARY", true, &["id", "x"])];
        let mut destino = tabela("t", vec![coluna("id", "int"), coluna("x", "int")]);
        destino.indices = vec![indice("PRIMARY", true, &["id"])];
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `t`\n--   DROP PRIMARY KEY,\n--   ADD PRIMARY KEY (`id`, `x`);"), "{sql}");
    }

    #[test]
    fn auto_increment_que_muda_de_coluna_comenta_a_troca_inteira() {
        // PK `antigo` (AUTO_INCREMENT) vira PK `novo` (AUTO_INCREMENT): `novo` entra como AI, então
        // a coluna nova e a PK ficam pendentes, e `antigo` sai em bloco destrutivo. Nada ativo.
        let mut origem = tabela("t", vec![coluna("novo", "int")]);
        origem.colunas[0].nulo = false;
        origem.colunas[0].extra = "auto_increment".into();
        origem.indices = vec![indice("PRIMARY", true, &["novo"])];
        let mut destino = tabela("t", vec![coluna("antigo", "int")]);
        destino.colunas[0].nulo = false;
        destino.colunas[0].extra = "auto_increment".into();
        destino.indices = vec![indice("PRIMARY", true, &["antigo"])];
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("-- DESTRUTIVO: remove a coluna `t`.`antigo`"), "{sql}");
        assert!(sql.contains("--   ADD COLUMN `novo` int NOT NULL auto_increment FIRST,"), "{sql}");
        // O DROP COLUMN sai no mesmo ALTER da PK, e não num bloco antes: separado, o DROP COLUMN
        // levaria a PK embora e o DROP PRIMARY KEY falharia ao descomentar.
        assert!(
            sql.contains(
                "-- DESTRUTIVO: remove a coluna `t`.`antigo` e os dados nela\n-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `t`\n--   DROP PRIMARY KEY,\n--   ADD COLUMN `novo` int NOT NULL auto_increment FIRST,\n--   DROP COLUMN `antigo`,\n"
            ),
            "{sql}"
        );
        assert!(sql.contains("--   ADD PRIMARY KEY (`novo`);"), "{sql}");
    }

    #[test]
    fn auto_increment_que_so_entra_nao_comenta_nada() {
        // Ganhar AUTO_INCREMENT numa coluna que já é PK, numa tabela que ganha PK junto, ou um índice
        // comum novo: tudo seguro, num `ALTER` ativo só.
        let mut origem = tabela("t", vec![coluna("id", "int")]);
        origem.colunas[0].nulo = false;
        origem.colunas[0].extra = "auto_increment".into();
        origem.indices = vec![indice("PRIMARY", true, &["id"])];
        let mut destino = origem.clone();
        destino.colunas[0].extra = String::new();
        let sql = gera(&banco(vec![origem.clone()]), &banco(vec![destino.clone()]));
        assert_eq!(ativo(&sql), "ALTER TABLE `t`\n  MODIFY COLUMN `id` int NOT NULL auto_increment;", "{sql}");

        destino.indices.clear();
        let sql = gera(&banco(vec![origem.clone()]), &banco(vec![destino]));
        assert_eq!(
            ativo(&sql),
            "ALTER TABLE `t`\n  MODIFY COLUMN `id` int NOT NULL auto_increment,\n  ADD PRIMARY KEY (`id`);",
            "{sql}"
        );

        let mut origem_ix = origem.clone();
        origem_ix.colunas.push(coluna("x", "int"));
        origem_ix.indices.push(indice("ix", false, &["x"]));
        let mut destino_ix = origem.clone();
        destino_ix.colunas.push(coluna("x", "int"));
        let sql = gera(&banco(vec![origem_ix]), &banco(vec![destino_ix]));
        assert_eq!(ativo(&sql), "ALTER TABLE `t`\n  ADD INDEX `ix` (`x`);", "{sql}");
    }

    #[test]
    fn indice_de_pai_segurado_por_fk_removida_fica_pendente() {
        // `velha` some, mas a FK dela continua apontando para `clientes(codigo)`: o `uq` que
        // sustenta essa FK no pai não pode sair ativo, senão o MySQL recusa o DROP (erro 1553).
        let origem = banco(vec![tabela("clientes", vec![coluna("codigo", "int")])]);
        let mut cli = tabela("clientes", vec![coluna("codigo", "int")]);
        cli.indices = vec![indice("uq", true, &["codigo"])];
        let velha = Tabela {
            chaves_estrangeiras: vec![chave("fk_velha", &["codigo"], "clientes", &["codigo"])],
            ..tabela("velha", vec![coluna("codigo", "int")])
        };
        let sql = gera(&origem, &banco(vec![cli, velha]));
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(
            sql.contains(
                "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `clientes`\n--   DROP INDEX `uq`;"
            ),
            "{sql}"
        );
    }

    #[test]
    fn indice_de_pai_segurado_por_fk_pendente_fica_pendente() {
        // `pedidos.cliente_id` vai de NULL para NOT NULL (destrutivo): a FK dela fica pendente, a
        // versão antiga continua no banco e segura o `uq` de `clientes(codigo)`.
        let mut origem_ped = tabela("pedidos", vec![coluna("cliente_id", "int")]);
        origem_ped.colunas[0].nulo = false;
        origem_ped.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["codigo"])];
        let mut destino_ped = tabela("pedidos", vec![coluna("cliente_id", "int")]);
        destino_ped.chaves_estrangeiras = origem_ped.chaves_estrangeiras.clone();
        let origem_cli = tabela("clientes", vec![coluna("codigo", "int")]);
        let mut destino_cli = tabela("clientes", vec![coluna("codigo", "int")]);
        destino_cli.indices = vec![indice("uq", true, &["codigo"])];
        let sql = gera(&banco(vec![origem_ped, origem_cli]), &banco(vec![destino_ped, destino_cli]));
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(
            sql.contains(
                "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `clientes`\n--   DROP INDEX `uq`;"
            ),
            "{sql}"
        );
    }

    #[test]
    fn coluna_presa_sem_mudanca_nao_trava_fk_nova() {
        // `pedidos.cliente_id` muda de NULL para NOT NULL (destrutivo) e a FK dela fica pendente.
        // `clientes.id` é o pai dessa FK, mas não muda: a FK nova de `notas` para `clientes(id)`
        // não depende de nada comentado e sai ativa.
        let mut origem_ped = tabela("pedidos", vec![coluna("cliente_id", "int")]);
        origem_ped.colunas[0].nulo = false;
        origem_ped.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let mut destino_ped = tabela("pedidos", vec![coluna("cliente_id", "int")]);
        destino_ped.chaves_estrangeiras = origem_ped.chaves_estrangeiras.clone();
        let mut origem_notas = tabela("notas", vec![coluna("cliente_id", "int")]);
        origem_notas.chaves_estrangeiras = vec![chave("fk_notas", &["cliente_id"], "clientes", &["id"])];
        let clientes = tabela("clientes", vec![coluna("id", "int")]);
        let sql = gera(
            &banco(vec![origem_ped, origem_notas, clientes.clone()]),
            &banco(vec![destino_ped, tabela("notas", vec![coluna("cliente_id", "int")]), clientes]),
        );
        assert_eq!(
            ativo(&sql),
            "ALTER TABLE `notas`\n  ADD CONSTRAINT `fk_notas` FOREIGN KEY (`cliente_id`) REFERENCES `clientes` (`id`) ON DELETE RESTRICT ON UPDATE RESTRICT;",
            "{sql}"
        );
    }

    #[test]
    fn coluna_presa_que_muda_de_verdade_leva_a_fk_nova_para_pendente() {
        // `clientes.id` é segurada pela FK de `pedidos` (tabela removida) e muda de int para bigint.
        // A troca fica pendente, e a FK nova de `notas` para `clientes(id)` também: se ela saísse
        // ativa, uma troca descomentada depois quebraria a FK.
        let origem_cli = tabela("clientes", vec![coluna("id", "bigint")]);
        let destino_cli = tabela("clientes", vec![coluna("id", "int")]);
        let destino_ped = Tabela {
            chaves_estrangeiras: vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])],
            ..tabela("pedidos", vec![coluna("cliente_id", "int")])
        };
        let mut origem_notas = tabela("notas", vec![coluna("cliente_id", "int")]);
        origem_notas.chaves_estrangeiras = vec![chave("fk_notas", &["cliente_id"], "clientes", &["id"])];
        let sql = gera(
            &banco(vec![origem_cli, origem_notas]),
            &banco(vec![destino_cli, destino_ped, tabela("notas", vec![coluna("cliente_id", "int")])]),
        );
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("-- ALTER TABLE `clientes`\n--   MODIFY COLUMN `id` bigint"), "{sql}");
        assert!(
            sql.contains(
                "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `notas`\n--   ADD CONSTRAINT `fk_notas`"
            ),
            "{sql}"
        );
    }

    #[test]
    fn expressao_de_funcao_vai_entre_parenteses_e_gerada_mantem_not_null() {
        let mut origem = tabela("t", vec![coluna("u", "char(36)"), coluna("g", "int")]);
        origem.colunas[0].padrao = Some(Padrao::Expressao("uuid()".into()));
        origem.colunas[1].gerada = Some(ColunaGerada { expressao: "1 + 1".into(), armazenada: true });
        origem.colunas[1].nulo = false;
        let sql = gera(&banco(vec![origem]), &banco(vec![]));
        assert!(sql.contains("`u` char(36) NULL DEFAULT (uuid())"), "{sql}");
        assert!(sql.contains("`g` int AS (1 + 1) STORED NOT NULL"), "{sql}");
    }

    #[test]
    fn padroes_de_expressao_e_texto() {
        let mut origem = tabela("t", vec![coluna("ts", "timestamp"), coluna("s", "varchar(10)")]);
        origem.colunas[0].nulo = false;
        origem.colunas[0].padrao = Some(Padrao::Expressao("current_timestamp()".into()));
        origem.colunas[0].extra = "DEFAULT_GENERATED on update CURRENT_TIMESTAMP".into();
        origem.colunas[1].padrao = Some(Padrao::Texto("it's".into()));
        let sql = gera(&banco(vec![origem]), &banco(vec![]));
        assert!(
            sql.contains("`ts` timestamp NOT NULL DEFAULT current_timestamp() on update CURRENT_TIMESTAMP"),
            "{sql}"
        );
        assert!(sql.contains("`s` varchar(10) NULL DEFAULT 'it''s'"), "{sql}");
        assert!(!sql.contains("DEFAULT_GENERATED"), "{sql}");
    }

    #[test]
    fn indice_que_sustenta_fk_sai_depois_da_fk_e_volta_com_ela() {
        let mut origem = tabela("pedidos", vec![coluna("id", "int"), coluna("cliente_id", "int")]);
        origem.indices = vec![indice("idx_cli2", false, &["cliente_id", "id"])];
        origem.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let mut destino = tabela("pedidos", vec![coluna("id", "int"), coluna("cliente_id", "int")]);
        destino.indices = vec![indice("idx_cli", false, &["cliente_id"])];
        destino.chaves_estrangeiras = origem.chaves_estrangeiras.clone();
        let mut clientes = tabela("clientes", vec![coluna("id", "int")]);
        clientes.indices = vec![indice("PRIMARY", true, &["id"])];
        let sql = gera(&banco(vec![origem, clientes.clone()]), &banco(vec![destino, clientes]));
        assert_eq!(
            ativo(&sql),
            "ALTER TABLE `pedidos`\n  DROP FOREIGN KEY `fk_cli`;\n\
             ALTER TABLE `pedidos`\n  DROP INDEX `idx_cli`,\n  ADD INDEX `idx_cli2` (`cliente_id`, `id`);\n\
             ALTER TABLE `pedidos`\n  ADD CONSTRAINT `fk_cli` FOREIGN KEY (`cliente_id`) REFERENCES `clientes` (`id`) ON DELETE RESTRICT ON UPDATE RESTRICT;",
            "{sql}"
        );
    }

    #[test]
    fn fk_pode_depender_de_coluna_do_pai_alterada() {
        let origem_pai = tabela("clientes", vec![coluna("id", "bigint")]);
        let destino_pai = tabela("clientes", vec![coluna("id", "int")]);
        let mut origem_filho = tabela("pedidos", vec![coluna("cliente_id", "bigint")]);
        origem_filho.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let mut destino_filho = tabela("pedidos", vec![coluna("cliente_id", "bigint")]);
        destino_filho.chaves_estrangeiras = origem_filho.chaves_estrangeiras.clone();
        let sql = gera(&banco(vec![origem_pai, origem_filho]), &banco(vec![destino_pai, destino_filho]));
        let p = posicoes(&sql, &["DROP FOREIGN KEY `fk_cli`", "MODIFY COLUMN `id` bigint", "ADD CONSTRAINT `fk_cli`"]);
        assert!(p[0] < p[1] && p[1] < p[2], "{sql}");
    }

    #[test]
    fn fk_que_depende_de_coluna_comentada_fica_pendente() {
        // origem: NOT NULL int com FK; destino: NULL bigint. O encolhimento e o NOT NULL são
        // destrutivos, e a FK nova fica pendente junto.
        let mut origem = tabela("pedidos", vec![coluna("cliente_id", "int")]);
        origem.colunas[0].nulo = false;
        origem.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];
        let destino = tabela("pedidos", vec![coluna("cliente_id", "bigint")]);
        let clientes = tabela("clientes", vec![coluna("id", "int")]);
        let sql = gera(&banco(vec![origem, clientes.clone()]), &banco(vec![destino, clientes]));
        assert!(sql.contains("-- DESTRUTIVO: altera `pedidos`.`cliente_id`"), "{sql}");
        assert!(
            sql.contains(
                "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `pedidos`\n--   ADD CONSTRAINT `fk_cli`"
            ),
            "{sql}"
        );
        assert_eq!(ativo(&sql), "");
    }

    #[test]
    fn coluna_gerada_virtual_stored_recria_por_drop_e_add() {
        let mut origem = tabela("t", vec![coluna("a", "int"), coluna("g", "int")]);
        let mut destino = origem.clone();
        origem.colunas[1].gerada = Some(ColunaGerada { expressao: "`a` + 1".into(), armazenada: true });
        destino.colunas[1].gerada = Some(ColunaGerada { expressao: "`a` + 1".into(), armazenada: false });
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        assert!(sql.contains("-- DESTRUTIVO: altera `t`.`g`: expressão gerada:"), "{sql}");
        assert!(sql.contains("-- ALTER TABLE `t`\n--   DROP COLUMN `g`;"), "{sql}");
        assert!(sql.contains("-- ALTER TABLE `t`\n--   ADD COLUMN `g` int AS (`a` + 1) STORED AFTER `a`;"), "{sql}");
        let mut nova = tabela("n", vec![coluna("a", "int")]);
        nova.colunas[0].gerada = Some(ColunaGerada { expressao: "1 + 1".into(), armazenada: false });
        let sql = gera(&banco(vec![nova]), &banco(vec![]));
        assert!(sql.contains("`a` int AS (1 + 1) VIRTUAL"), "{sql}");
        assert!(!sql.contains("VIRTUAL NULL"), "{sql}");
    }

    #[test]
    fn coluna_nova_no_meio_fica_depois_da_anterior_e_nenhuma_outra_se_move() {
        let origem = banco(vec![tabela("t", vec![coluna("a", "int"), coluna("novo", "int"), coluna("b", "int")])]);
        let destino = banco(vec![tabela("t", vec![coluna("a", "int"), coluna("b", "int")])]);
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "ALTER TABLE `t`\n  ADD COLUMN `novo` int NULL AFTER `a`;", "{sql}");
    }

    #[test]
    fn coluna_que_muda_de_lugar_vira_modify_after() {
        let origem = banco(vec![tabela("t", vec![coluna("a", "int"), coluna("b", "int"), coluna("c", "int")])]);
        let destino = banco(vec![tabela("t", vec![coluna("c", "int"), coluna("a", "int"), coluna("b", "int")])]);
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "ALTER TABLE `t`\n  MODIFY COLUMN `c` int NULL AFTER `b`;", "{sql}");
    }

    #[test]
    fn um_alter_por_tabela_com_indices_e_opcoes() {
        let mut origem = tabela("t", vec![coluna("id", "int"), coluna("x", "int")]);
        origem.indices = vec![indice("PRIMARY", true, &["id"]), indice("ix", false, &["x"])];
        origem.comentario = "ok".into();
        let mut destino = tabela("t", vec![coluna("id", "int"), coluna("x", "int")]);
        destino.indices = vec![indice("ix_velho", false, &["x"])];
        let sql = gera(&banco(vec![origem]), &banco(vec![destino]));
        assert_eq!(
            ativo(&sql),
            "ALTER TABLE `t`\n  DROP INDEX `ix_velho`,\n  ADD PRIMARY KEY (`id`),\n  ADD INDEX `ix` (`x`),\n  COMMENT='ok';",
            "{sql}"
        );
    }

    #[test]
    fn views_e_rotinas_saem_antes_e_entram_no_fim() {
        let mut origem = banco(vec![tabela("t", vec![coluna("id", "int")])]);
        origem.codigo =
            vec![Codigo { tipo: TipoCodigo::View, nome: "v".into(), definicao: "CREATE VIEW `v` AS SELECT 2;".into() }];
        let mut destino = banco(vec![tabela("t", vec![coluna("id", "int")])]);
        destino.codigo = vec![
            Codigo { tipo: TipoCodigo::View, nome: "v".into(), definicao: "CREATE VIEW `v` AS SELECT 1".into() },
            Codigo { tipo: TipoCodigo::Procedure, nome: "p".into(), definicao: "CREATE PROCEDURE p() SELECT 1".into() },
        ];
        origem.tabelas[0].colunas.push(coluna("novo", "int"));
        let sql = gera(&origem, &destino);
        // a view alterada troca no lugar (sem DROP), depois do ALTER da tabela
        let p = posicoes(&sql, &["ALTER TABLE `t`", "CREATE OR REPLACE VIEW `v` AS SELECT 2;"]);
        assert!(p[0] < p[1], "{sql}");
        assert!(!sql.contains("DROP VIEW"), "{sql}");
        // a procedure que só existe no destino sai comentada, com a definição dela
        assert!(sql.contains("-- DESTRUTIVO: remove a PROCEDURE `p` e a definição dela"), "{sql}");
        assert!(sql.contains("-- DROP PROCEDURE IF EXISTS `p`;"), "{sql}");
        assert!(!ativo(&sql).contains("DROP PROCEDURE"), "{sql}");
    }

    #[test]
    fn view_e_funcao_so_no_destino_saem_comentadas_com_a_definicao() {
        let mut destino = banco(vec![]);
        destino.codigo = vec![
            Codigo { tipo: TipoCodigo::View, nome: "v".into(), definicao: "CREATE VIEW `v` AS SELECT 1".into() },
            Codigo {
                tipo: TipoCodigo::Function,
                nome: "f".into(),
                definicao: "CREATE FUNCTION `f`() RETURNS INT RETURN 1".into(),
            },
        ];
        let sql = gera(&banco(vec![]), &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(
            sql.contains("-- DESTRUTIVO: remove a VIEW `v` e a definição dela\n-- DROP VIEW IF EXISTS `v`;"),
            "{sql}"
        );
        // a definição fica comentada logo abaixo do DROP, para recriar a mão
        assert!(sql.contains("-- -- CREATE VIEW `v` AS SELECT 1"), "{sql}");
        assert!(sql.contains("-- DROP FUNCTION IF EXISTS `f`;"), "{sql}");
        assert!(sql.contains("-- -- CREATE FUNCTION `f`() RETURNS INT RETURN 1"), "{sql}");
    }

    #[test]
    fn procedure_removida_e_funcao_criada_com_o_mesmo_nome_nao_colidem() {
        // Procedure e function têm espaços de nome separados: nada fica pendente.
        let mut origem = banco(vec![]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::Function,
            nome: "p".into(),
            definicao: "CREATE FUNCTION `p`() RETURNS INT RETURN 1".into(),
        }];
        let mut destino = banco(vec![]);
        destino.codigo = vec![Codigo {
            tipo: TipoCodigo::Procedure,
            nome: "p".into(),
            definicao: "CREATE PROCEDURE `p`() SELECT 1".into(),
        }];
        let sql = gera(&origem, &destino);
        assert!(!sql.contains("-- PENDENTE"), "{sql}");
        assert!(sql.contains("-- DROP PROCEDURE IF EXISTS `p`;"), "{sql}");
        assert!(
            ativo(&sql).contains("DELIMITER $$\nCREATE FUNCTION `p`() RETURNS INT RETURN 1\n$$\nDELIMITER ;"),
            "{sql}"
        );
    }

    #[test]
    fn tabela_criada_com_nome_de_view_removida_fica_pendente_junto_com_fk_e_view() {
        // `relatorio` era view no destino (fica no banco, com o DROP comentado) e vira tabela na
        // origem: o CREATE TABLE colide com ela, então pende. A FK da tabela pende junto, e a view
        // nova que cita a tabela também.
        let clientes = tabela("clientes", vec![coluna("id", "int")]);
        let mut origem_rel = tabela("relatorio", vec![coluna("cliente_id", "int")]);
        origem_rel.chaves_estrangeiras = vec![chave("fk_rel", &["cliente_id"], "clientes", &["id"])];
        let mut origem = banco(vec![clientes.clone(), origem_rel]);
        origem.codigo = vec![
            Codigo {
                tipo: TipoCodigo::View,
                nome: "topo".into(),
                definicao: "CREATE VIEW `topo` AS SELECT * FROM `relatorio`".into(),
            },
            // cita só `topo`, que pende: a pendência passa de uma view para a outra
            Codigo {
                tipo: TipoCodigo::View,
                nome: "topo2".into(),
                definicao: "CREATE VIEW `topo2` AS SELECT * FROM `topo`".into(),
            },
        ];
        let mut destino = banco(vec![clientes]);
        destino.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "relatorio".into(),
            definicao: "CREATE VIEW `relatorio` AS SELECT 1".into(),
        }];
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("-- DROP VIEW IF EXISTS `relatorio`;"), "{sql}");
        assert!(sql.contains("-- PENDENTE: depende de alteração comentada\n-- CREATE TABLE `relatorio` ("), "{sql}");
        assert!(
            sql.contains(
                "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `relatorio`\n--   ADD CONSTRAINT `fk_rel`"
            ),
            "{sql}"
        );
        assert!(sql.contains("-- PENDENTE: depende de alteração comentada\n-- CREATE VIEW `topo`"), "{sql}");
        assert!(sql.contains("-- PENDENTE: depende de alteração comentada\n-- CREATE VIEW `topo2`"), "{sql}");
    }

    #[test]
    fn fk_que_aponta_para_tabela_pendente_nao_fica_ativa() {
        // `relatorio` vira tabela e colide com a view que sai do destino. `itens` tinha FK para
        // `clientes` e passa a ter FK para `relatorio`: o DROP da FK antiga e o ADD da nova ficam
        // comentados. Um DROP ativo perderia a FK sem a nova para repor.
        let mut origem_itens = tabela("itens", vec![coluna("rel_id", "int")]);
        origem_itens.chaves_estrangeiras = vec![chave("fk_itens", &["rel_id"], "relatorio", &["id"])];
        let mut destino_itens = tabela("itens", vec![coluna("rel_id", "int")]);
        destino_itens.chaves_estrangeiras = vec![chave("fk_itens", &["rel_id"], "clientes", &["id"])];
        let origem = banco(vec![origem_itens, tabela("relatorio", vec![coluna("id", "int")])]);
        let mut destino = banco(vec![destino_itens]);
        destino.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "relatorio".into(),
            definicao: "CREATE VIEW `relatorio` AS SELECT 1".into(),
        }];
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(
            sql.contains(
                "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `itens`\n--   DROP FOREIGN KEY `fk_itens`;"
            ),
            "{sql}"
        );
        assert!(
            sql.contains(
                "-- PENDENTE: depende de alteração comentada\n-- ALTER TABLE `itens`\n--   ADD CONSTRAINT `fk_itens`"
            ),
            "{sql}"
        );
    }

    #[test]
    fn view_criada_com_nome_de_tabela_removida_fica_pendente() {
        // `resumo` era tabela no destino e vira view na origem: o DROP TABLE fica comentado, então o
        // CREATE VIEW colide e pende.
        let mut origem = banco(vec![]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "resumo".into(),
            definicao: "CREATE VIEW `resumo` AS SELECT 1".into(),
        }];
        let destino = banco(vec![tabela("resumo", vec![coluna("id", "int")])]);
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(sql.contains("-- DROP TABLE `resumo`;"), "{sql}");
        assert!(
            sql.contains("-- PENDENTE: depende de alteração comentada\n-- CREATE VIEW `resumo` AS SELECT 1;"),
            "{sql}"
        );
    }

    #[test]
    fn view_alterada_que_cita_tabela_pendente_nao_tem_drop_e_fica_pendente() {
        // `relatorio` vira tabela e colide com a view que sai do destino; `v` muda e cita `relatorio`.
        // Como a troca é `OR REPLACE`, não há DROP: a view antiga continua até a nova existir.
        let mut origem = banco(vec![tabela("relatorio", vec![coluna("id", "int")])]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "v".into(),
            definicao: "CREATE VIEW `v` AS SELECT * FROM `relatorio`".into(),
        }];
        let mut destino = banco(vec![]);
        destino.codigo = vec![
            Codigo {
                tipo: TipoCodigo::View,
                nome: "relatorio".into(),
                definicao: "CREATE VIEW `relatorio` AS SELECT 1".into(),
            },
            Codigo { tipo: TipoCodigo::View, nome: "v".into(), definicao: "CREATE VIEW `v` AS SELECT 1".into() },
        ];
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(!sql.contains("DROP VIEW IF EXISTS `v`"), "{sql}");
        assert!(sql.contains("-- PENDENTE: depende de alteração comentada\n-- CREATE OR REPLACE VIEW `v`"), "{sql}");
    }

    #[test]
    fn view_alterada_que_precisa_de_drop_leva_o_drop_para_pendente_junto() {
        // Trocar só a caixa do nome pede DROP + CREATE. Como o CREATE cita tabela pendente, o DROP
        // também fica pendente: senão a view antiga sumiria sem a nova.
        let mut origem = banco(vec![tabela("relatorio", vec![coluna("id", "int")])]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "v".into(),
            definicao: "CREATE VIEW `v` AS SELECT * FROM `relatorio`".into(),
        }];
        let mut destino = banco(vec![]);
        destino.codigo = vec![
            Codigo {
                tipo: TipoCodigo::View,
                nome: "relatorio".into(),
                definicao: "CREATE VIEW `relatorio` AS SELECT 1".into(),
            },
            Codigo { tipo: TipoCodigo::View, nome: "V".into(), definicao: "CREATE VIEW `V` AS SELECT 1".into() },
        ];
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(
            sql.contains("-- PENDENTE: depende de alteração comentada\n-- -- definição antiga, para recriar se o CREATE falhar:\n-- -- CREATE VIEW `V` AS SELECT 1;\n-- DROP VIEW IF EXISTS `V`;"),
            "{sql}"
        );
        assert!(sql.contains("-- PENDENTE: depende de alteração comentada\n-- CREATE VIEW `v`"), "{sql}");
    }

    #[test]
    fn view_alterada_com_cabecalho_do_show_create_ganha_or_replace() {
        let mut origem = banco(vec![]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "v".into(),
            definicao: "CREATE ALGORITHM=UNDEFINED DEFINER=`usuario`@`localhost` SQL SECURITY DEFINER VIEW `v` AS select `t`.`id` AS `id` from `t`".into(),
        }];
        let mut destino = banco(vec![]);
        destino.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "v".into(),
            definicao: "CREATE ALGORITHM=UNDEFINED DEFINER=`usuario`@`localhost` SQL SECURITY DEFINER VIEW `v` AS select 1 AS `id`".into(),
        }];
        let sql = gera(&origem, &destino);
        assert_eq!(
            ativo(&sql),
            "CREATE OR REPLACE ALGORITHM=UNDEFINED DEFINER=`usuario`@`localhost` SQL SECURITY DEFINER VIEW `v` AS select `t`.`id` AS `id` from `t`;",
            "{sql}"
        );
    }

    #[test]
    fn view_que_nao_comeca_por_create_sai_por_drop_com_a_definicao_antiga_comentada() {
        assert_eq!(view_substituivel("VIEW `v` AS SELECT 1"), None);
        assert_eq!(view_substituivel("CREATE VIEW IF NOT EXISTS `v` AS SELECT 1"), None);
        assert_eq!(view_substituivel("CR"), None);
        assert_eq!(
            view_substituivel("CREATE VIEW `v` AS SELECT 1"),
            Some("CREATE OR REPLACE VIEW `v` AS SELECT 1".into())
        );
        assert_eq!(
            view_substituivel("create or replace view `v` as select 1"),
            Some("create or replace view `v` as select 1".into())
        );

        let mut origem = banco(vec![]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "v".into(),
            definicao: "CREATE VIEW IF NOT EXISTS `v` AS SELECT 2".into(),
        }];
        let mut destino = banco(vec![]);
        destino.codigo =
            vec![Codigo { tipo: TipoCodigo::View, nome: "v".into(), definicao: "CREATE VIEW `v` AS SELECT 1".into() }];
        let sql = gera(&origem, &destino);
        let p = posicoes(
            &sql,
            &[
                "-- definição antiga, para recriar se o CREATE falhar:\n-- CREATE VIEW `v` AS SELECT 1;\n",
                "DROP VIEW IF EXISTS `v`;",
                "CREATE VIEW IF NOT EXISTS `v` AS SELECT 2;",
            ],
        );
        assert!(p[0] < p[1] && p[1] < p[2], "{sql}");
    }

    #[test]
    fn rotina_alterada_comenta_a_definicao_antiga_antes_do_drop() {
        let mut origem = banco(vec![]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::Procedure,
            nome: "p".into(),
            definicao: "CREATE PROCEDURE `p`()\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND".into(),
        }];
        let mut destino = banco(vec![]);
        destino.codigo = vec![Codigo {
            tipo: TipoCodigo::Procedure,
            nome: "p".into(),
            definicao: "CREATE PROCEDURE `p`()\nBEGIN\n  SELECT 0;\nEND".into(),
        }];
        let sql = gera(&origem, &destino);
        // a definição antiga inteira, linha a linha e comentada, logo antes do DROP
        assert!(
            sql.contains(
                "-- definição antiga, para recriar se o CREATE falhar:\n-- DELIMITER $$\n-- CREATE PROCEDURE `p`()\n-- BEGIN\n--   SELECT 0;\n-- END\n-- $$\n-- DELIMITER ;\nDROP PROCEDURE IF EXISTS `p`;"
            ),
            "{sql}"
        );
        assert!(!ativo(&sql).contains("SELECT 0"), "{sql}");
        // o script continua separável em instruções: o DROP e o CREATE novo
        let Ok(instrucoes) = crate::sql::statements(&sql) else {
            panic!("o script não separa em instruções:\n{sql}");
        };
        let textos: Vec<&str> = instrucoes.iter().map(|s| &sql[s.from..s.body_end]).collect();
        assert_eq!(
            textos,
            ["DROP PROCEDURE IF EXISTS `p`", "CREATE PROCEDURE `p`()\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND"],
            "{sql}"
        );
    }

    #[test]
    fn definicao_com_espaco_dentro_de_texto_gera_troca() {
        // `'a  b'` e `'a b'` são textos diferentes: a view muda e a troca sai com o texto novo, sem
        // mexer nos espaços dentro do literal.
        let mut origem = banco(vec![]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "v".into(),
            definicao: "CREATE VIEW `v` AS SELECT 'a  b'".into(),
        }];
        let mut destino = banco(vec![]);
        destino.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "v".into(),
            definicao: "CREATE VIEW `v` AS SELECT 'a b'".into(),
        }];
        let sql = gera(&origem, &destino);
        assert_eq!(ativo(&sql), "CREATE OR REPLACE VIEW `v` AS SELECT 'a  b';", "{sql}");
        // só espaço fora de texto não muda nada
        let mut origem_quebrada = banco(vec![]);
        origem_quebrada.codigo = vec![Codigo {
            tipo: TipoCodigo::View,
            nome: "v".into(),
            definicao: "CREATE VIEW `v` AS\n  SELECT 'a b'".into(),
        }];
        assert_eq!(gera(&origem_quebrada, &destino), "");
    }

    #[test]
    fn cabecalho_avisa_que_indice_e_fk_so_do_destino_sao_removidos() {
        let origem = banco(vec![tabela("t", vec![coluna("id", "int")])]);
        let mut destino_t = tabela("t", vec![coluna("id", "int")]);
        destino_t.indices = vec![indice("ix_velho", false, &["id"])];
        destino_t.chaves_estrangeiras = vec![chave("fk_velha", &["id"], "clientes", &["id"])];
        let sql = gera(&origem, &banco(vec![destino_t]));
        assert!(sql.contains("-- Índices e chaves estrangeiras que só existem no destino são removidos"), "{sql}");
        assert!(ativo(&sql).contains("DROP INDEX `ix_velho`"), "{sql}");
        assert!(ativo(&sql).contains("ALTER TABLE `t`\n  DROP FOREIGN KEY `fk_velha`;"), "{sql}");
    }

    #[test]
    fn rotina_vai_entre_delimiter() {
        let mut origem = banco(vec![]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::Procedure,
            nome: "p".into(),
            definicao: "CREATE PROCEDURE `p`() BEGIN SELECT 1; END;".into(),
        }];
        let sql = gera(&origem, &banco(vec![]));
        assert!(sql.contains("DELIMITER $$\nCREATE PROCEDURE `p`() BEGIN SELECT 1; END\n$$\nDELIMITER ;"), "{sql}");
    }

    #[test]
    fn view_que_usa_outra_view_vem_depois_dela() {
        let mut origem = banco(vec![]);
        origem.codigo = vec![
            Codigo {
                tipo: TipoCodigo::View,
                nome: "topo".into(),
                definicao: "CREATE VIEW `topo` AS SELECT * FROM base_v".into(),
            },
            Codigo {
                tipo: TipoCodigo::View,
                nome: "base_v".into(),
                definicao: "CREATE VIEW `base_v` AS SELECT 1 AS n".into(),
            },
        ];
        let sql = gera(&origem, &banco(vec![]));
        let p = posicoes(&sql, &["CREATE VIEW `base_v`", "CREATE VIEW `topo`"]);
        assert!(p[0] < p[1], "{sql}");
    }

    #[test]
    fn script_com_rotina_e_view_passa_pelo_separador_do_app() {
        // O corpo tem `;` dentro de BEGIN … END: o app tem de separar a rotina inteira.
        let mut origem = banco(vec![tabela("t", vec![coluna("id", "int"), coluna("novo", "int")])]);
        origem.codigo = vec![
            Codigo {
                tipo: TipoCodigo::Procedure,
                nome: "p".into(),
                definicao: "CREATE PROCEDURE `p`() BEGIN SELECT 1; SELECT 2; END".into(),
            },
            Codigo {
                tipo: TipoCodigo::View,
                nome: "v".into(),
                definicao: "CREATE VIEW `v` AS SELECT id FROM `t`".into(),
            },
        ];
        let destino = banco(vec![tabela("t", vec![coluna("id", "int")])]);
        let sql = gera(&origem, &destino);
        let Ok(instrucoes) = crate::sql::statements(&sql) else {
            panic!("o script não separa em instruções:\n{sql}");
        };
        let textos: Vec<&str> = instrucoes.iter().map(|s| &sql[s.from..s.body_end]).collect();
        assert_eq!(textos.len(), 3, "{sql}");
        assert!(textos[0].starts_with("ALTER TABLE `t`"), "{sql}");
        assert_eq!(textos[1], "CREATE PROCEDURE `p`() BEGIN SELECT 1; SELECT 2; END", "{sql}");
        assert_eq!(textos[2], "CREATE VIEW `v` AS SELECT id FROM `t`", "{sql}");
    }

    #[test]
    fn delimitador_nao_aparece_no_corpo_da_rotina() {
        let mut origem = banco(vec![]);
        origem.codigo = vec![Codigo {
            tipo: TipoCodigo::Procedure,
            nome: "p".into(),
            definicao: "CREATE PROCEDURE `p`() BEGIN SELECT '$$'; END".into(),
        }];
        let sql = gera(&origem, &banco(vec![]));
        assert!(
            sql.contains("DELIMITER $$$\nCREATE PROCEDURE `p`() BEGIN SELECT '$$'; END\n$$$\nDELIMITER ;"),
            "{sql}"
        );
    }

    #[test]
    fn mysql_57_e_8_e_mariadb_com_o_mesmo_schema_geram_script_vazio() {
        // MySQL 8 mostra `DEFAULT_GENERATED`, o 5.7 não; MariaDB põe `current_timestamp()` e `'abc'`
        // com aspas; os três mostram gerada e collation do seu jeito.
        let mysql8 = |extra_ts: &str| {
            let mut t = tabela(
                "itens",
                vec![
                    coluna("id", "int"),
                    coluna("nome", "varchar(80)"),
                    coluna("ts", "timestamp"),
                    coluna("n", "int"),
                    coluna("dobro", "int"),
                ],
            );
            t.charset = "utf8mb3".into();
            t.collation = "utf8mb3_general_ci".into();
            t.colunas[0].extra = "auto_increment".into();
            t.colunas[0].nulo = false;
            t.colunas[1].padrao = Padrao::do_servidor(Some("abc"), "", "varchar(80)", false);
            t.colunas[1].collation = Some("utf8mb3_general_ci".into());
            t.colunas[2].nulo = false;
            t.colunas[2].padrao = Padrao::do_servidor(Some("CURRENT_TIMESTAMP"), extra_ts, "timestamp", false);
            t.colunas[2].extra = format!("{extra_ts} on update CURRENT_TIMESTAMP").trim().to_string();
            t.colunas[3].padrao = Padrao::do_servidor(Some("0"), "", "int", false);
            t.colunas[4].extra = "VIRTUAL GENERATED".into();
            t.colunas[4].gerada = Some(ColunaGerada { expressao: "`n` * 2".into(), armazenada: false });
            t.indices = vec![indice("PRIMARY", true, &["id"])];
            banco(vec![t])
        };
        let mariadb = {
            let mut t = tabela(
                "itens",
                vec![
                    coluna("id", "int(11)"),
                    coluna("nome", "varchar(80)"),
                    coluna("ts", "timestamp"),
                    coluna("n", "int(11)"),
                    coluna("dobro", "int(11)"),
                ],
            );
            t.charset = "utf8".into();
            t.collation = "utf8_general_ci".into();
            t.colunas[0].extra = "auto_increment".into();
            t.colunas[0].nulo = false;
            t.colunas[1].padrao = Padrao::do_servidor(Some("'abc'"), "", "varchar(80)", true);
            t.colunas[1].collation = Some("utf8_general_ci".into());
            t.colunas[2].nulo = false;
            t.colunas[2].padrao = Padrao::do_servidor(Some("current_timestamp()"), "", "timestamp", true);
            t.colunas[2].extra = "on update current_timestamp()".into();
            t.colunas[3].padrao = Padrao::do_servidor(Some("0"), "", "int", true);
            t.colunas[4].extra = "VIRTUAL GENERATED".into();
            t.colunas[4].gerada = Some(ColunaGerada { expressao: "`n` * 2".into(), armazenada: false });
            t.indices = vec![indice("PRIMARY", true, &["id"])];
            banco(vec![t])
        };
        assert_eq!(gera(&mysql8("DEFAULT_GENERATED"), &mariadb), "");
        assert_eq!(gera(&mysql8(""), &mysql8("DEFAULT_GENERATED")), "");
        assert_eq!(gera(&mariadb, &mysql8("DEFAULT_GENERATED")), "");

        // Uma diferença real continua aparecendo, comentada: na origem `nome` encolhe para 40.
        let mut menor = mysql8("DEFAULT_GENERATED");
        menor.tabelas[0].colunas[1].tipo = "varchar(40)".into();
        let sql = gera(&menor, &mariadb);
        assert_eq!(ativo(&sql), "", "{sql}");
        assert!(
            sql.contains("-- ALTER TABLE `itens`\n--   MODIFY COLUMN `nome` varchar(40) COLLATE utf8mb3_general_ci NULL DEFAULT 'abc'"),
            "{sql}"
        );
    }

    #[test]
    fn cabecalho_avisa_renomeacao_sem_executar_nada() {
        let origem = banco(vec![tabela("t", vec![coluna("id", "int"), coluna("novo", "varchar(80)")])]);
        let destino = banco(vec![tabela("t", vec![coluna("id", "int"), coluna("antigo", "varchar(80)")])]);
        let sql = gera(&origem, &destino);
        assert!(sql.starts_with("-- Script gerado pelo my-gui"), "{sql}");
        assert!(sql.contains("-- AVISO: na tabela `t`, a coluna `antigo` pode ser a coluna `novo` renomeada"), "{sql}");
        assert_eq!(ativo(&sql), "ALTER TABLE `t`\n  ADD COLUMN `novo` varchar(80) NULL AFTER `id`;", "{sql}");
    }

    #[test]
    fn view_em_ciclo_mantem_a_ordem_original_das_restantes() {
        let view = |nome: &str, corpo: &str| Codigo {
            tipo: TipoCodigo::View,
            nome: nome.into(),
            definicao: format!("CREATE VIEW `{nome}` AS {corpo}"),
        };
        let mut origem = banco(vec![]);
        origem.codigo = vec![view("a", "SELECT * FROM b"), view("b", "SELECT * FROM a"), view("c", "SELECT 1")];
        let sql = gera(&origem, &banco(vec![]));
        let p = posicoes(&sql, &["CREATE VIEW `c`", "CREATE VIEW `a`", "CREATE VIEW `b`"]);
        assert!(p[0] < p[1] && p[1] < p[2], "{sql}");
    }

    #[test]
    fn saida_do_diff_e_do_script_nao_muda() {
        let mut origem_pedidos = tabela(
            "pedidos",
            vec![
                coluna("id", "int"),
                coluna("cliente_id", "bigint"),
                coluna("status", "varchar(30)"),
                coluna("novo", "int"),
            ],
        );
        origem_pedidos.indices = vec![indice("PRIMARY", true, &["id"]), indice("ix_status", false, &["status", "id"])];
        origem_pedidos.chaves_estrangeiras =
            vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"]), chave("fk_nova", &["novo"], "nova", &["id"])];
        origem_pedidos.chaves_estrangeiras[0].on_delete = "CASCADE".into();

        let mut origem_clientes = tabela("clientes", vec![coluna("id", "bigint"), coluna("nome", "varchar(80)")]);
        origem_clientes.colunas[0].nulo = false;
        origem_clientes.indices = vec![indice("PRIMARY", true, &["id"])];

        let mut origem_itens = tabela("itens", vec![coluna("id", "int"), coluna("preco_novo", "decimal(10,2)")]);
        origem_itens.indices = vec![indice("PRIMARY", true, &["id"])];

        let mut nova = tabela("nova", vec![coluna("id", "int"), coluna("cliente_id", "bigint")]);
        nova.indices = vec![indice("PRIMARY", true, &["id"])];
        nova.chaves_estrangeiras = vec![chave("fk_nova_cli", &["cliente_id"], "clientes", &["id"])];

        let mut ciclo_a = tabela("ciclo_a", vec![coluna("id", "int"), coluna("b_id", "int")]);
        ciclo_a.indices = vec![indice("PRIMARY", true, &["id"])];
        ciclo_a.chaves_estrangeiras = vec![chave("fk_ciclo_a_b", &["b_id"], "ciclo_b", &["id"])];
        let mut ciclo_b = tabela("ciclo_b", vec![coluna("id", "int"), coluna("a_id", "int")]);
        ciclo_b.indices = vec![indice("PRIMARY", true, &["id"])];
        ciclo_b.chaves_estrangeiras = vec![chave("fk_ciclo_b_a", &["a_id"], "ciclo_a", &["id"])];

        let renomeada = tabela("renomeada", vec![coluna("id", "int"), coluna("x", "int"), coluna("y", "varchar(10)")]);

        let mut origem = banco(vec![origem_clientes, origem_pedidos, origem_itens, nova, ciclo_a, ciclo_b, renomeada]);
        origem.codigo = vec![
            Codigo {
                tipo: TipoCodigo::View,
                nome: "v_alterada".into(),
                definicao: "CREATE VIEW `v_alterada` AS SELECT `id` FROM `clientes`".into(),
            },
            Codigo {
                tipo: TipoCodigo::Function,
                nome: "f_nova".into(),
                definicao: "CREATE FUNCTION `f_nova`() RETURNS INT RETURN 1".into(),
            },
        ];

        let mut destino_clientes = tabela("clientes", vec![coluna("id", "int"), coluna("nome", "varchar(60)")]);
        destino_clientes.colunas[0].nulo = false;
        destino_clientes.indices = vec![indice("PRIMARY", true, &["id"])];

        let mut destino_pedidos = tabela(
            "pedidos",
            vec![
                coluna("id", "int"),
                coluna("cliente_id", "int"),
                coluna("status", "varchar(20)"),
                coluna("antigo", "int"),
            ],
        );
        destino_pedidos.indices = vec![indice("PRIMARY", true, &["id"]), indice("ix_status", false, &["status"])];
        destino_pedidos.chaves_estrangeiras = vec![chave("fk_cli", &["cliente_id"], "clientes", &["id"])];

        let mut destino_itens = tabela("itens", vec![coluna("id", "int"), coluna("preco_antigo", "decimal(10,2)")]);
        destino_itens.indices = vec![indice("PRIMARY", true, &["id"])];

        let antiga = tabela("antiga", vec![coluna("id", "int"), coluna("x", "int"), coluna("y", "varchar(10)")]);

        let mut velha_a = tabela("velha_a", vec![coluna("id", "int"), coluna("b_id", "int")]);
        velha_a.chaves_estrangeiras = vec![
            chave("fk_velha_a_b", &["b_id"], "velha_b", &["id"]),
            chave("fk_velha_a_cli", &["id"], "clientes", &["id"]),
        ];
        let mut velha_b = tabela("velha_b", vec![coluna("id", "int"), coluna("a_id", "int")]);
        velha_b.chaves_estrangeiras = vec![chave("fk_velha_b_a", &["a_id"], "velha_a", &["id"])];

        let mut destino = banco(vec![destino_clientes, destino_pedidos, destino_itens, antiga, velha_a, velha_b]);
        destino.codigo = vec![
            Codigo {
                tipo: TipoCodigo::View,
                nome: "v_alterada".into(),
                definicao: "CREATE VIEW `v_alterada` AS SELECT 1 AS `n`;".into(),
            },
            Codigo {
                tipo: TipoCodigo::Procedure,
                nome: "p_velha".into(),
                definicao: "CREATE PROCEDURE `p_velha`() SELECT 1".into(),
            },
        ];

        let dif = diff(&origem, &destino);
        let mut resumo = String::from("TABELAS:\n");
        for t in &dif.tabelas {
            match t {
                Delta::Criado(t) => resumo.push_str(&format!("  criada {}\n", t.nome)),
                Delta::Removido { item, .. } => resumo.push_str(&format!("  removida {}\n", item.nome)),
                Delta::Alterado { depois, .. } => {
                    resumo.push_str(&format!("  alterada {}\n", depois.nome));
                }
            }
        }
        resumo.push_str("CODIGO:\n");
        for c in &dif.codigo {
            match c {
                Delta::Criado(c) => resumo.push_str(&format!("  criado {} {}\n", c.tipo.palavra(), c.nome)),
                Delta::Removido { item, .. } => {
                    resumo.push_str(&format!("  removido {} {}\n", item.tipo.palavra(), item.nome));
                }
                Delta::Alterado { antes, depois, .. } => resumo.push_str(&format!(
                    "  alterado {} {} -> {} {}\n",
                    antes.tipo.palavra(),
                    antes.nome,
                    depois.tipo.palavra(),
                    depois.nome
                )),
            }
        }
        resumo.push_str("AVISOS:\n");
        for a in &dif.avisos {
            resumo.push_str(&format!("  {a}\n"));
        }
        resumo.push_str("SCRIPT:\n");
        resumo.push_str(&script(&dif));
        // Saída gerada pelo código antes da otimização (#37): ordem, avisos e SQL com FKs,
        // tabelas criadas/removidas/alteradas e ciclo de FK.
        assert_eq!(resumo, include_str!("saida_esperada.txt"));
    }

    #[test]
    fn escala_com_3000_tabelas_de_cada_lado_fica_rapida() {
        use std::time::{Duration, Instant};
        fn cenario(n: usize) -> (Banco, Banco) {
            let mut origem = Vec::with_capacity(n);
            let mut destino = Vec::with_capacity(n);
            let metade = n / 2;
            let unicas = n - metade;
            for i in 0..metade {
                let mut o = tabela(
                    &format!("t_{i:04}"),
                    vec![coluna("id", "int"), coluna("pai_id", "int"), coluna("valor", "varchar(30)")],
                );
                let mut d = o.clone();
                o.colunas[2].tipo = "varchar(40)".into();
                o.colunas[2].comentario = "alterado".into();
                o.indices = vec![indice("idx_pai", false, &["pai_id"])];
                if i % 4 == 0 {
                    o.indices.push(indice("idx_valor", false, &["valor"]));
                }
                if i > 0 && i % 3 == 0 {
                    let pai = format!("t_{:04}", i - 1);
                    o.chaves_estrangeiras = vec![chave(&format!("fk_{i}"), &["pai_id"], &pai, &["id"])];
                    d.chaves_estrangeiras = o.chaves_estrangeiras.clone();
                }
                origem.push(o);
                destino.push(d);
            }
            for i in 0..unicas {
                let mut o = tabela(&format!("nova_{i:04}"), vec![coluna("id", "int")]);
                for k in 0..(i % 5) {
                    o.colunas.push(coluna(&format!("c_{k}"), "int"));
                }
                o.chaves_estrangeiras = vec![chave(&format!("fk_n_{i}"), &["id"], "t_0000", &["id"])];
                let mut d = tabela(&format!("velha_{i:04}"), vec![coluna("id", "int")]);
                for k in 0..((i + 2) % 5) {
                    d.colunas.push(coluna(&format!("d_{k}"), "varchar(10)"));
                }
                d.chaves_estrangeiras = vec![chave(&format!("fk_v_{i}"), &["id"], "t_0000", &["id"])];
                origem.push(o);
                destino.push(d);
            }
            (banco(origem), banco(destino))
        }

        let (origem, destino) = cenario(3000);
        assert_eq!(origem.tabelas.len(), 3000);
        assert_eq!(destino.tabelas.len(), 3000);
        let inicio = Instant::now();
        let dif = diff(&origem, &destino);
        let sql = script(&dif);
        let decorrido = inicio.elapsed();
        assert_eq!(dif.tabelas.len(), 4500, "{decorrido:?}");
        assert!(dif.avisos.is_empty());
        let alteradas = dif.tabelas.iter().filter(|t| matches!(t, Delta::Alterado { .. })).count();
        assert_eq!(alteradas, 1500);
        assert!(sql.contains("ALTER TABLE `t_0000`"));
        assert!(
            decorrido < Duration::from_secs(20),
            "3000+3000 tabelas levou {decorrido:?} (esperado menos de 20 s em debug)"
        );
    }
}
