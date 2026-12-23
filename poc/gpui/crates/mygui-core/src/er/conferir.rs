//! Conferência de uma ligação deduzida nos dados (#38): um `SELECT` só, de leitura, que lê até
//! [`AMOSTRA`] valores não nulos da coluna de origem e conta quantos existem na coluna de destino.
//! Aqui ficam o SQL, a decisão de rodar ([`recusa`] pelo catálogo e [`recusa_plano`] pelo
//! `EXPLAIN`) e o texto do resultado ([`resumo`]). Nada
//! aqui executa SQL: quem roda é a camada de banco, e só quando a pessoa clica.
use super::{ErError, ErTable, Origin, Relation, index, link_ends, link_label};
use crate::column_filter::ident;

/// Valores não nulos lidos da origem para conferir a ligação. Sem `ORDER BY`: é a amostra das
/// primeiras linhas que o servidor devolver.
pub const AMOSTRA: usize = 1000;

/// Tempo máximo de cada conferência no servidor, em segundos.
pub const TEMPO_SEGUNDOS: u64 = 5;

/// Estimativa de linhas do destino acima da qual uma varredura dele é recusada.
pub const LINHAS_VARREDURA: u64 = 1000;

/// `SELECT` que conta a amostra e quantos de seus valores existem no destino. A subconsulta
/// `EXISTS` usa o índice do destino e não duplica linhas quando ele não é único. Erra se a
/// ligação é declarada, tem mais de uma coluna ou não bate com o mapa. Os tipos não decidem
/// nada aqui: quem diz se o servidor usa o índice é o `EXPLAIN` ([`recusa_plano`]).
pub fn conferencia_sql(tables: &[ErTable], r: &Relation) -> Result<String, ErError> {
    if r.origin == Origin::Declared {
        return Err(ErError::Declared(link_label(r)));
    }
    let (coluna, alvo) = match (r.from_columns.as_slice(), r.to_columns.as_slice()) {
        ([a], [b]) => (a.as_str(), b.as_str()),
        _ => return Err(ErError::Composta(link_label(r))),
    };
    let names = index(tables);
    link_ends(tables, &names, r)?;
    let (origem, destino) = (ident(&r.from), ident(&r.to));
    let (col_origem, col_destino) = (ident(coluna), ident(alvo));
    Ok(format!(
        "SELECT COUNT(*) AS `total`, COUNT(CASE WHEN EXISTS (SELECT 1 FROM {destino} AS `d` WHERE `d`.{col_destino} = `a`.`valor`) THEN 1 END) AS `existem`\n\
         FROM (SELECT `o`.{col_origem} AS `valor` FROM {origem} AS `o` WHERE `o`.{col_origem} IS NOT NULL LIMIT {AMOSTRA}) AS `a`"
    ))
}

/// O que o catálogo do servidor diz sobre uma ponta da ligação, lido antes da conferência.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tipo {
    Tabela,
    /// `table_type` `VIEW`: não tem índice próprio e pode ser cara demais para ler.
    View,
    /// Não aparece no catálogo: não existe mais no banco ou o usuário não tem acesso a ela.
    Ausente,
}

/// Os fatos do catálogo sobre a ligação: o tipo de cada ponta e se o destino tem índice que
/// começa pela coluna de destino.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Catalogo {
    pub origem: Tipo,
    pub destino: Tipo,
    pub destino_indexado: bool,
}

/// Motivo para não rodar a conferência, com o nome do que falta; `None` = pode rodar. Antes do
/// `EXPLAIN`, só o que o catálogo já mostra: tabela sumida, view, ou destino sem índice nenhum.
pub fn recusa(r: &Relation, catalogo: &Catalogo) -> Option<String> {
    for (nome, tipo) in [(&r.from, catalogo.origem), (&r.to, catalogo.destino)] {
        match tipo {
            Tipo::Ausente => {
                return Some(format!("a tabela `{nome}` não existe mais no banco ou seu usuário não tem acesso a ela"));
            }
            Tipo::View => return Some(format!("`{nome}` é uma view: a conferência só roda em tabelas")),
            Tipo::Tabela => {}
        }
    }
    (!catalogo.destino_indexado)
        .then(|| format!("`{}.{}` não tem índice: a conferência leria a tabela inteira", r.to, r.to_columns.join(", ")))
}

/// Acesso do servidor à tabela de destino (alias `d`) no `EXPLAIN` do `SELECT` da conferência:
/// a coluna `type` e a estimativa `rows`. `None` = NULL no `EXPLAIN` (ou a linha não apareceu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acesso {
    pub tipo: Option<String>,
    pub linhas: Option<u64>,
}

/// Motivo para não rodar a conferência porque o servidor leria o destino inteiro a cada valor:
/// varredura (`ALL` ou `index`) com mais de [`LINHAS_VARREDURA`] linhas estimadas. Varredura de
/// tabela pequena roda (o otimizador escolhe isso), e NULL ou linha ausente também: sem dado
/// do servidor, não há motivo para recusar.
pub fn recusa_plano(r: &Relation, destino: Option<&Acesso>) -> Option<String> {
    let acesso = destino?;
    let varre = acesso.tipo.as_deref().is_some_and(|t| t == "ALL" || t == "index");
    let grande = acesso.linhas.is_some_and(|n| n > LINHAS_VARREDURA);
    (varre && grande).then(|| {
        format!(
            "o servidor não usaria o índice de `{}.{}` e leria a tabela inteira a cada valor",
            r.to,
            r.to_columns.join(", ")
        )
    })
}

/// O que o servidor devolveu para uma conferência: o motivo de não ter rodado, ou a contagem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conferencia {
    Recusada(String),
    /// `total` valores não nulos da amostra; `existem` deles estão no destino.
    Contada {
        total: u64,
        existem: u64,
    },
}

/// `SET` que limita cada instrução da sessão de conferência a [`TEMPO_SEGUNDOS`]. O MySQL usa
/// `max_execution_time` (em ms, só para `SELECT`); o MariaDB, `max_statement_time` (em s). Cada
/// servidor recusa a variável do outro, por isso quem chama escolhe pelo rótulo do servidor.
pub fn limite_sql(mariadb: bool) -> String {
    if mariadb {
        format!("SET SESSION max_statement_time = {TEMPO_SEGUNDOS}")
    } else {
        format!("SET SESSION max_execution_time = {}", TEMPO_SEGUNDOS * 1000)
    }
}

/// Percentual de `existem` em `total` (com `total` > 0), em uma casa decimal com vírgula quando
/// não é inteiro. Trunca, para que 999 de 1000 apareça como 99,9%, nunca como 100%.
fn percentual(existem: u64, total: u64) -> String {
    if existem == total {
        return "100%".into();
    }
    let decimos = (existem * 1000 / total).min(999);
    let (inteiro, decimo) = (decimos / 10, decimos % 10);
    if decimo == 0 { format!("{inteiro}%") } else { format!("{inteiro},{decimo}%") }
}

/// Linhas do resultado para a tela. Amostra vazia ou só com nulos não tem percentual: diz que não
/// há valores. Sempre avisa que é a amostra das primeiras linhas lidas.
pub fn resumo(r: &Relation, conferencia: &Conferencia) -> Vec<String> {
    const AVISO: &str = "Amostra das primeiras linhas lidas (sem ORDER BY), não a tabela inteira.";
    match *conferencia {
        Conferencia::Recusada(ref motivo) => vec![motivo.clone()],
        Conferencia::Contada { total: 0, .. } => vec!["não há valores para conferir".into()],
        Conferencia::Contada { total: 1, existem } => {
            let existe = if existem == 1 { "existe" } else { "não existe" };
            vec![format!("o valor conferido {existe} em `{}.{}`", r.to, r.to_columns.join(", ")), AVISO.into()]
        }
        Conferencia::Contada { total, existem } => {
            let mut linhas = vec![format!(
                "{} dos {total} valores conferidos existem em `{}.{}`",
                percentual(existem, total),
                r.to,
                r.to_columns.join(", ")
            )];
            match total - existem {
                0 => {}
                1 => linhas.push("1 não existe".into()),
                falta => linhas.push(format!("{falta} não existem")),
            }
            linhas.push(AVISO.into());
            linhas
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::er::Confidence;
    use crate::er::fixtures::{col, link, pk, table};
    use crate::sql::statements;

    fn mapa() -> (Vec<ErTable>, Relation) {
        let tables = vec![
            table("clientes", vec![pk("id", "int(10) unsigned"), col("nome", "varchar(80)")]),
            table("pedidos", vec![pk("id", "int"), col("cliente_id", "int(11)")]),
        ];
        (tables, link("pedidos", &["cliente_id"], "clientes", &["id"], Origin::Inferred(Confidence::High)))
    }

    #[test]
    fn sql_conta_a_amostra_sem_order_by() {
        let (tables, r) = mapa();
        let sql = conferencia_sql(&tables, &r).unwrap();
        assert_eq!(
            sql,
            "SELECT COUNT(*) AS `total`, COUNT(CASE WHEN EXISTS (SELECT 1 FROM `clientes` AS `d` WHERE `d`.`id` = `a`.`valor`) THEN 1 END) AS `existem`\n\
             FROM (SELECT `o`.`cliente_id` AS `valor` FROM `pedidos` AS `o` WHERE `o`.`cliente_id` IS NOT NULL LIMIT 1000) AS `a`"
        );
        assert_eq!(statements(&sql).map(|v| v.len()), Ok(1));
        assert!(!sql.contains("ORDER BY"));
    }

    #[test]
    fn sql_com_nomes_dificeis_fica_entre_crases() {
        let tables =
            vec![table("cli`ente <&>", vec![pk("id ;", "int")]), table("pedido -- ação", vec![col("cli ente", "int")])];
        let r = link("pedido -- ação", &["cli ente"], "cli`ente <&>", &["id ;"], Origin::Inferred(Confidence::Low));
        let sql = conferencia_sql(&tables, &r).unwrap();
        assert!(sql.contains("FROM `cli``ente <&>` AS `d` WHERE `d`.`id ;` = `a`.`valor`"), "{sql}");
        assert!(sql.contains("SELECT `o`.`cli ente` AS `valor` FROM `pedido -- ação` AS `o`"), "{sql}");
        assert_eq!(statements(&sql).map(|v| v.len()), Ok(1));
    }

    #[test]
    fn sql_recusa_declarada_composta_e_colunas_inexistentes() {
        let (tables, mut r) = mapa();
        let declarada = Relation { origin: Origin::Declared, ..r.clone() };
        assert_eq!(conferencia_sql(&tables, &declarada), Err(ErError::Declared(link_label(&declarada))));
        r.from_columns.push("nome".into());
        r.to_columns.push("nome".into());
        assert!(matches!(conferencia_sql(&tables, &r), Err(ErError::Composta(_))));
        let (tables, mut sem_coluna) = mapa();
        sem_coluna.from_columns = vec!["nada".into()];
        assert_eq!(
            conferencia_sql(&tables, &sem_coluna),
            Err(ErError::UnknownColumn { table: "pedidos".into(), column: "nada".into() })
        );
    }

    #[test]
    fn sql_roda_ligacao_de_confianca_baixa_com_tipos_diferentes() {
        // os tipos não são mais um veto: o EXPLAIN do servidor decide se o índice serve
        let tables = vec![
            table("clientes", vec![pk("id", "int")]),
            table("pedidos", vec![pk("id", "int"), col("cliente_id", "varchar(10)")]),
        ];
        let r = link("pedidos", &["cliente_id"], "clientes", &["id"], Origin::Inferred(Confidence::Low));
        let sql = conferencia_sql(&tables, &r).unwrap();
        assert!(sql.contains("FROM `clientes` AS `d` WHERE `d`.`id` = `a`.`valor`"), "{sql}");
        assert_eq!(statements(&sql).map(|v| v.len()), Ok(1));
    }

    fn catalogo(origem: Tipo, destino: Tipo, indexado: bool) -> Catalogo {
        Catalogo { origem, destino, destino_indexado: indexado }
    }

    #[test]
    fn recusa_destino_sem_indice_com_a_explicacao() {
        let (_, r) = mapa();
        let motivo = recusa(&r, &catalogo(Tipo::Tabela, Tipo::Tabela, false)).unwrap();
        assert_eq!(motivo, "`clientes.id` não tem índice: a conferência leria a tabela inteira");
    }

    #[test]
    fn recusa_view_nas_duas_pontas_e_tabela_ausente() {
        let (_, r) = mapa();
        let origem = recusa(&r, &catalogo(Tipo::View, Tipo::Tabela, true)).unwrap();
        assert_eq!(origem, "`pedidos` é uma view: a conferência só roda em tabelas");
        let destino = recusa(&r, &catalogo(Tipo::Tabela, Tipo::View, true)).unwrap();
        assert_eq!(destino, "`clientes` é uma view: a conferência só roda em tabelas");
        let sumida = recusa(&r, &catalogo(Tipo::Ausente, Tipo::Tabela, true)).unwrap();
        assert_eq!(sumida, "a tabela `pedidos` não existe mais no banco ou seu usuário não tem acesso a ela");
    }

    #[test]
    fn tabela_ausente_nao_vira_falta_de_indice() {
        // o destino some (ou fica sem permissão): não há índice a dizer que falta, só a ausência
        let (_, r) = mapa();
        let destino = recusa(&r, &catalogo(Tipo::Tabela, Tipo::Ausente, false)).unwrap();
        assert_eq!(destino, "a tabela `clientes` não existe mais no banco ou seu usuário não tem acesso a ela");
        let origem = recusa(&r, &catalogo(Tipo::Ausente, Tipo::Tabela, false)).unwrap();
        assert!(!origem.contains("índice"), "{origem}");
    }

    #[test]
    fn roda_quando_as_duas_pontas_sao_tabelas_com_indice() {
        let (_, r) = mapa();
        assert_eq!(recusa(&r, &catalogo(Tipo::Tabela, Tipo::Tabela, true)), None);
    }

    fn acesso(tipo: Option<&str>, linhas: Option<u64>) -> Acesso {
        Acesso { tipo: tipo.map(String::from), linhas }
    }

    #[test]
    fn plano_recusa_varredura_com_mais_linhas_que_o_limite() {
        let (_, r) = mapa();
        let motivo = recusa_plano(&r, Some(&acesso(Some("ALL"), Some(LINHAS_VARREDURA + 1)))).unwrap();
        assert_eq!(motivo, "o servidor não usaria o índice de `clientes.id` e leria a tabela inteira a cada valor");
        assert!(recusa_plano(&r, Some(&acesso(Some("index"), Some(50_000)))).is_some());
    }

    #[test]
    fn plano_segue_no_limite_e_em_busca_por_indice() {
        let (_, r) = mapa();
        assert_eq!(recusa_plano(&r, Some(&acesso(Some("ALL"), Some(LINHAS_VARREDURA)))), None);
        assert_eq!(recusa_plano(&r, Some(&acesso(Some("ref"), Some(50_000)))), None);
        assert_eq!(recusa_plano(&r, Some(&acesso(Some("index_subquery"), Some(50_000)))), None);
        assert_eq!(recusa_plano(&r, Some(&acesso(Some("eq_ref"), Some(50_000)))), None);
    }

    #[test]
    fn plano_segue_com_varredura_pequena_ou_dado_nulo_ou_ausente() {
        let (_, r) = mapa();
        assert_eq!(recusa_plano(&r, Some(&acesso(Some("ALL"), Some(10)))), None, "tabela pequena roda");
        assert_eq!(recusa_plano(&r, Some(&acesso(None, Some(50_000)))), None, "tipo NULL");
        assert_eq!(recusa_plano(&r, Some(&acesso(Some("ALL"), None))), None, "linhas NULL");
        assert_eq!(recusa_plano(&r, None), None, "linha do destino ausente");
    }

    #[test]
    fn limite_de_tempo_por_sabor() {
        assert_eq!(limite_sql(false), "SET SESSION max_execution_time = 5000");
        assert_eq!(limite_sql(true), "SET SESSION max_statement_time = 5");
    }

    fn contada(total: u64, existem: u64) -> Conferencia {
        Conferencia::Contada { total, existem }
    }

    #[test]
    fn resumo_sem_valores_nao_tem_percentual() {
        let (_, r) = mapa();
        assert_eq!(resumo(&r, &contada(0, 0)), ["não há valores para conferir"]);
    }

    #[test]
    fn resumo_parcial_mostra_percentual_e_faltantes() {
        let (_, r) = mapa();
        assert_eq!(
            resumo(&r, &contada(1000, 970)),
            [
                "97% dos 1000 valores conferidos existem em `clientes.id`",
                "30 não existem",
                "Amostra das primeiras linhas lidas (sem ORDER BY), não a tabela inteira.",
            ]
        );
    }

    #[test]
    fn resumo_nunca_arredonda_para_100_nem_para_0() {
        let (_, r) = mapa();
        let quase = resumo(&r, &contada(1000, 999));
        assert_eq!(quase[0], "99,9% dos 1000 valores conferidos existem em `clientes.id`");
        assert_eq!(quase[1], "1 não existe");
        let quase_zero = resumo(&r, &contada(1000, 1));
        assert_eq!(quase_zero[0], "0,1% dos 1000 valores conferidos existem em `clientes.id`");
        let nenhum = resumo(&r, &contada(4, 0));
        assert_eq!(nenhum[0], "0% dos 4 valores conferidos existem em `clientes.id`");
        assert_eq!(nenhum[1], "4 não existem");
    }

    #[test]
    fn resumo_total_e_cheio() {
        let (_, r) = mapa();
        let cheio = resumo(&r, &contada(1000, 1000));
        assert_eq!(cheio[0], "100% dos 1000 valores conferidos existem em `clientes.id`");
        assert_eq!(cheio.len(), 2, "sem linha de faltantes");
        assert_eq!(resumo(&r, &contada(1, 1))[0], "o valor conferido existe em `clientes.id`");
        assert_eq!(resumo(&r, &contada(1, 0))[0], "o valor conferido não existe em `clientes.id`");
    }

    #[test]
    fn resumo_mostra_a_recusa_como_veio() {
        let (_, r) = mapa();
        assert_eq!(resumo(&r, &Conferencia::Recusada("motivo".into())), ["motivo"]);
    }
}
