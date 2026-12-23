//! Leitura do modelo de um banco para comparar schemas (#37): tabelas, colunas, índices, FKs,
//! views e rotinas, com avisos do que o modelo não representa.
//!
//! As consultas ao `information_schema` são uma por tipo para o banco inteiro; só as definições
//! de view e rotina pedem um `SHOW CREATE` por objeto. Nada é escrito no servidor.
use std::collections::HashMap;

use mygui_core::schema_compare::{Alvo, AvisoLeitura, Efeito};
use mygui_core::schema_diff::{
    Banco, ChaveEstrangeira, Codigo, Coluna, ColunaGerada, ColunaIndice, Indice, Padrao, Tabela, TipoCodigo,
};
use mygui_core::sql::{Token, TokenKind, lex};
use mygui_core::table_edit::{Item, Sobra, sobras_do_show_create};
use mysql::Conn;
use mysql::prelude::Queryable;

use crate::edit::{ident, show_create_table_sql};
use crate::objects::{ObjectKind, show_create_sql};
use crate::{DbError, DbResult, ServerInfo, Session};

/// Modelo de um banco e os avisos do que ficou de fora (sem permissão, outro banco ou recurso
/// que o modelo não representa). Cada aviso diz o efeito dele na comparação.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Leitura {
    pub banco: Banco,
    pub avisos: Vec<AvisoLeitura>,
}

/// Erro de leitura cancelada: para antes da próxima consulta quando `cancelado` já é `true`.
fn parar_se_cancelado(cancelado: &dyn Fn() -> bool) -> DbResult<()> {
    if cancelado() { Err(DbError::Cancelled) } else { Ok(()) }
}

/// Códigos do servidor para "sem permissão": banco (1044), tabela (1142), privilégio específico
/// (1227) e rotina (1370).
const SEM_PERMISSAO: [u16; 4] = [1044, 1142, 1227, 1370];

/// Códigos do servidor para objeto que sumiu entre a lista e o `SHOW CREATE`.
const OBJETO_SUMIU: [u16; 3] = [1146, 1305, 1347];

/// Bancos de sistema cujas tabelas ficam de fora do modelo.
fn banco_de_sistema(nome: &str) -> bool {
    matches!(nome, "mysql" | "information_schema" | "performance_schema" | "sys")
}

/// Colunas que só existem em algumas versões do servidor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Capacidades {
    generation_expression: bool,
    expression: bool,
    is_visible: bool,
    ignored: bool,
}

fn capacidades(server: &ServerInfo) -> Capacidades {
    let n = server.numbers();
    if server.is_mariadb() {
        Capacidades {
            generation_expression: n >= [10, 2, 0],
            expression: false,
            is_visible: false,
            ignored: n >= [10, 6, 0],
        }
    } else {
        Capacidades {
            generation_expression: n >= [5, 7, 6],
            expression: n >= [8, 0, 13],
            is_visible: n >= [8, 0, 0],
            ignored: false,
        }
    }
}

fn charset_de_collation(collation: &str) -> String {
    collation.split('_').next().unwrap_or_default().to_string()
}

fn normalizar_tipo_indice(tipo: &str) -> String {
    let tipo = tipo.trim().to_ascii_uppercase();
    if tipo == "RTREE" { "SPATIAL".into() } else { tipo }
}

/// Linha de `information_schema.tables`.
#[derive(Debug, Clone)]
struct TabelaBruta {
    schema: String,
    nome: String,
    tipo: String,
    engine: String,
    collation: String,
    comentario: String,
}

/// Linha de `information_schema.columns`.
#[derive(Debug, Clone)]
struct ColunaBruta {
    schema: String,
    tabela: String,
    nome: String,
    tipo: String,
    nulo: bool,
    padrao: Option<String>,
    extra: String,
    comentario: String,
    collation: Option<String>,
    geracao: Option<String>,
    /// Padrão binário literal (`binary`/`varbinary`): o `padrao` não vem do `information_schema`
    /// (fica `None`) e o valor sai do `SHOW CREATE TABLE`, em `PadroesBinarios`.
    binario_literal: bool,
}

/// Padrões binários literais lidos do `SHOW CREATE TABLE`, por (tabela, coluna). Coluna que não
/// está aqui não se leu: o padrão dela não se garante.
type PadroesBinarios = HashMap<(String, String), Padrao>;

/// Linha de `information_schema.statistics`.
#[derive(Debug, Clone)]
struct IndiceBruto {
    schema: String,
    tabela: String,
    nome: String,
    unico: bool,
    seq: u64,
    coluna: Option<String>,
    collation: Option<String>,
    prefixo: Option<u32>,
    tipo: String,
    expressao: Option<String>,
    invisivel: bool,
    ignorado: bool,
}

/// Linha de `information_schema.key_column_usage` com as regras de `referential_constraints`.
#[derive(Debug, Clone)]
struct FkBruta {
    schema: String,
    tabela: String,
    nome: String,
    coluna: String,
    ordem: u64,
    ref_schema: Option<String>,
    ref_tabela: Option<String>,
    ref_coluna: Option<String>,
    on_delete: String,
    on_update: String,
}

#[derive(Debug, Clone)]
struct ParticaoBruta {
    schema: String,
    tabela: String,
}

#[derive(Debug, Clone)]
struct CheckBruto {
    schema: String,
    tabela: String,
    nome: String,
}

#[derive(Debug, Clone)]
struct TriggerBruto {
    schema: String,
    tabela: String,
    nome: String,
}

#[derive(Debug, Clone)]
struct EventoBruto {
    schema: String,
    nome: String,
}

/// Por que a definição de uma view ou rotina não entrou no modelo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MotivoFalha {
    SemPermissao,
    Sumiu,
    Ilegivel,
}

/// Definição lida (ou o motivo de não ter entrado) para uma view, procedure ou função.
#[derive(Debug, Clone)]
struct DefinicaoBruta {
    tipo: TipoCodigo,
    nome: String,
    resultado: Result<String, MotivoFalha>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ExpressoesColuna {
    gerada: Option<String>,
    padrao: Option<String>,
    /// Literal do `DEFAULT` como está no texto (`0x…`, `'…'` ou `_binary` antes de `'…'`); `None`
    /// quando o padrão não é literal. Vira valor em `padrao_binario_show_create`.
    literal: Option<String>,
    /// Definição da coluna com byte que não é UTF-8 fora do literal de `DEFAULT`: não se lê. Gerada,
    /// `DEFAULT (...)` ou tipo; no editor a coluna fica bloqueada, na comparação a tabela sai.
    ilegivel: bool,
}

/// Expressões extraídas do `SHOW CREATE TABLE`, por coluna em minúsculas.
type ExpressoesTabela = HashMap<String, ExpressoesColuna>;

#[derive(Debug, Clone, Default)]
struct DadosDoBanco {
    tabelas: Vec<TabelaBruta>,
    colunas: Vec<ColunaBruta>,
    indices: Vec<IndiceBruto>,
    chaves: Vec<FkBruta>,
    particoes: Vec<ParticaoBruta>,
    checks: Vec<CheckBruto>,
    triggers: Vec<TriggerBruto>,
    eventos: Vec<EventoBruto>,
    definicoes: Vec<DefinicaoBruta>,
    /// `SHOW CREATE TABLE` das tabelas com expressão ou com padrão binário literal; `None` quando não
    /// deu para ler/interpretar.
    expressoes: HashMap<String, Option<ExpressoesTabela>>,
    padroes_binarios: PadroesBinarios,
}

type TabelaRow = (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);
type ColunaRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
);
type IndiceRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
);
type FkRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);
type TriplaRow = (Option<String>, Option<String>, Option<String>);
type ParRow = (Option<String>, Option<String>);

/// Uma tabela lida para o editor de tabela (#35): o modelo dela, o que ficou de fora (bloqueia
/// alterar), os nomes dos triggers (só avisam, o `ALTER` não os apaga) e os atributos que o modelo
/// não lê (`sobras`, `None` quando o `SHOW CREATE` não se lê: então nada se garante).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeituraTabela {
    pub tabela: Tabela,
    pub avisos: Vec<String>,
    pub gatilhos: Vec<String>,
    pub sobras: Option<Vec<Sobra>>,
}

/// Modelo lido com o filtro (`somente`) aplicado, e os nomes dos triggers das tabelas lidas.
struct Modelo {
    leitura: Leitura,
    gatilhos: Vec<String>,
    /// Por tabela lida com filtro: o que o `SHOW CREATE` tem e o modelo não lê (`None` se ilegível).
    sobras: HashMap<String, Option<Vec<Sobra>>>,
}

/// Parâmetros das consultas: o banco duas vezes (o `=` e o `BINARY`), e a tabela se houver filtro.
fn parametros(db: &str, somente: Option<&str>) -> Vec<mysql::Value> {
    let mut out: Vec<mysql::Value> = vec![db.into(), db.into()];
    if let Some(tabela) = somente {
        out.push(tabela.into());
    }
    out
}

impl Session {
    /// Lê um banco inteiro para o modelo de comparação (`mygui_core::schema_diff`). Só consulta;
    /// banco inexistente ou sem permissão é erro, não um banco vazio.
    pub fn ler_banco(&mut self, db: &str) -> DbResult<Leitura> {
        self.ler_banco_cancelavel(db, &|| false)
    }

    /// Como `ler_banco`, mas confere `cancelado` antes de cada consulta: quando ele vira `true`, a
    /// leitura para com `DbError::Cancelled` e não manda mais nenhuma consulta.
    pub fn ler_banco_cancelavel(&mut self, db: &str, cancelado: &dyn Fn() -> bool) -> DbResult<Leitura> {
        Ok(self.ler_modelo(db, None, cancelado)?.leitura)
    }

    /// Lê uma tabela base de `db` pelas mesmas consultas de `ler_banco`, filtradas pela tabela (sem
    /// views, rotinas nem events). `None` quando a tabela não existe. Sem permissão no banco é erro.
    pub fn ler_tabela(&mut self, db: &str, tabela: &str) -> DbResult<Option<LeituraTabela>> {
        let Modelo { leitura: Leitura { banco, avisos }, gatilhos, mut sobras } =
            self.ler_modelo(db, Some(tabela), &|| false)?;
        let achada = banco.tabelas.into_iter().find(|t| t.nome == tabela);
        Ok(achada.map(|tabela| {
            // sem entrada, a tabela não teve `SHOW CREATE` lido: não garantido
            let sobras = sobras.remove(&tabela.nome).flatten();
            LeituraTabela { tabela, avisos: avisos.into_iter().map(|a| a.texto).collect(), gatilhos, sobras }
        }))
    }

    fn ler_modelo(&mut self, db: &str, somente: Option<&str>, cancelado: &dyn Fn() -> bool) -> DbResult<Modelo> {
        // Com filtro, cada consulta acrescenta `AND BINARY coluna = ?` na coluna da tabela.
        let filtro = |coluna: &str| somente.map_or_else(String::new, |_| format!(" AND BINARY {coluna} = ?"));
        if db.is_empty() || db.contains('\0') {
            return Err(DbError::Edit("Nome de banco inválido.".into()));
        }
        if banco_de_sistema(db) {
            return Err(erro_banco_de_sistema(db));
        }
        parar_se_cancelado(cancelado)?;
        let server = self.server_info()?;
        let mariadb = server.is_mariadb();
        let caps = capacidades(&server);
        let conn = self.conn()?;

        parar_se_cancelado(cancelado)?;
        let existe: Option<String> = conn.exec_first(
            "SELECT schema_name FROM information_schema.schemata \
             WHERE schema_name = ? AND BINARY schema_name = ?",
            (db, db),
        )?;
        if existe.is_none() {
            return Err(erro_banco_indisponivel(db));
        }

        parar_se_cancelado(cancelado)?;
        let rows: Vec<TabelaRow> = conn.exec(
            format!(
                "SELECT table_schema, table_name, table_type, engine, table_collation, table_comment \
                 FROM information_schema.tables \
                 WHERE table_schema = ? AND BINARY table_schema = ?{} \
                 ORDER BY table_name, BINARY table_name",
                filtro("table_name")
            ),
            parametros(db, somente),
        )?;
        let tabelas: Vec<TabelaBruta> = rows
            .into_iter()
            .filter_map(|(schema, nome, tipo, engine, collation, comentario)| {
                Some(TabelaBruta {
                    schema: schema?,
                    nome: nome?,
                    tipo: tipo.unwrap_or_default(),
                    engine: engine.unwrap_or_default(),
                    collation: collation.unwrap_or_default(),
                    comentario: comentario.unwrap_or_default(),
                })
            })
            .collect();
        if tabelas.is_empty() {
            parar_se_cancelado(cancelado)?;
            confirmar_acesso_a_banco_vazio(conn, db)?;
        }

        let vistas: Vec<String> = tabelas
            .iter()
            .filter(|r| r.schema == db && !banco_de_sistema(&r.schema) && r.tipo.eq_ignore_ascii_case("VIEW"))
            .map(|r| r.nome.clone())
            .collect();

        let geracao = if caps.generation_expression { "`GENERATION_EXPRESSION`" } else { "NULL" };
        // Padrão binário literal: o `information_schema` corta o valor no primeiro byte zero (e ele
        // pode não ser UTF-8), então o valor sai como `NULL` e o flag manda ler o `SHOW CREATE TABLE`.
        // No MariaDB o flag pega só o texto entre aspas: o `NULL` sem aspas é "sem padrão" e o `0x…`
        // sem aspas já sai certo pelo `do_servidor`.
        let literal_binario = if mariadb {
            "data_type IN ('binary', 'varbinary') AND LEFT(column_default, 1) = CHAR(39)"
        } else {
            "data_type IN ('binary', 'varbinary') AND column_default IS NOT NULL \
             AND LOCATE('DEFAULT_GENERATED', COALESCE(extra, '')) = 0"
        };
        let binario = format!("COALESCE({literal_binario}, 0)");
        let sql = format!(
            "SELECT table_schema, table_name, column_name, column_type, is_nullable, \
                    IF({binario}, NULL, column_default), extra, column_comment, collation_name, {geracao}, {binario} \
             FROM information_schema.columns \
             WHERE table_schema = ? AND BINARY table_schema = ?{} \
             ORDER BY table_name, BINARY table_name, ordinal_position",
            filtro("table_name")
        );
        parar_se_cancelado(cancelado)?;
        let rows: Vec<ColunaRow> = conn.exec(&sql, parametros(db, somente))?;
        let colunas: Vec<ColunaBruta> = rows
            .into_iter()
            .filter_map(
                |(schema, tabela, nome, tipo, is_nullable, padrao, extra, comentario, collation, geracao, binario)| {
                    Some(ColunaBruta {
                        schema: schema?,
                        tabela: tabela?,
                        nome: nome?,
                        tipo: tipo.unwrap_or_default(),
                        nulo: is_nullable.is_some_and(|s| s.eq_ignore_ascii_case("YES")),
                        padrao,
                        extra: extra.unwrap_or_default(),
                        comentario: comentario.unwrap_or_default(),
                        collation: collation.filter(|c| !c.is_empty()),
                        geracao,
                        binario_literal: binario == Some(1),
                    })
                },
            )
            .collect();

        // Tabelas base com coluna binária literal, com as colunas: o padrão delas sai do SHOW CREATE
        let binarias: Vec<(String, Vec<String>)> = {
            let base: Vec<&str> = tabelas
                .iter()
                .filter(|t| t.schema == db && t.tipo.eq_ignore_ascii_case("BASE TABLE"))
                .map(|t| t.nome.as_str())
                .collect();
            let mut por_tabela: Vec<(String, Vec<String>)> = Vec::new();
            for c in colunas.iter().filter(|c| c.binario_literal && base.contains(&c.tabela.as_str())) {
                match por_tabela.iter_mut().find(|(t, _)| *t == c.tabela) {
                    Some((_, nomes)) => nomes.push(c.nome.clone()),
                    None => por_tabela.push((c.tabela.clone(), vec![c.nome.clone()])),
                }
            }
            por_tabela
        };

        // MySQL 8.4 mostra a expressão com escape e charset errados no information_schema:
        // a definição do `SHOW CREATE TABLE` é a fonte confiável. Só lê tabelas que precisam.
        let mut creates: Vec<String> = if mariadb {
            Vec::new()
        } else {
            let mut nomes: Vec<String> = colunas
                .iter()
                .filter(|c| {
                    c.schema == db
                        && !banco_de_sistema(&c.schema)
                        && tabelas
                            .iter()
                            .any(|t| t.schema == db && t.nome == c.tabela && t.tipo.eq_ignore_ascii_case("BASE TABLE"))
                        && (eh_gerada(&c.extra) || eh_default_gerado(&c.extra))
                })
                .map(|c| c.tabela.clone())
                .collect();
            nomes.sort();
            nomes.dedup();
            nomes
        };
        // As tabelas com coluna binária literal também (nos dois servidores), uma vez cada
        for (tabela, _) in &binarias {
            if !creates.contains(tabela) {
                creates.push(tabela.clone());
            }
        }
        // Com filtro (editor de tabela), o `SHOW CREATE` da tabela é sempre lido: dele saem os
        // atributos que o modelo não lê (`sobras`). Sem ele, o que sobra não se garante.
        let mut sobras = HashMap::new();
        if let Some(tabela) = somente
            && !creates.iter().any(|t| t == tabela)
        {
            creates.push(tabela.to_string());
        }
        let mut expressoes = HashMap::new();
        for tabela in creates {
            parar_se_cancelado(cancelado)?;
            let texto = match show_create_table_sql(Some(db), &tabela) {
                Some(sql) => ler_show_create_tabela(conn, &sql)?,
                None => None,
            };
            if somente.is_some() {
                sobras.insert(tabela.clone(), texto.as_deref().and_then(sobras_lidas));
            }
            expressoes.insert(tabela, texto.as_deref().and_then(extrair_expressoes_show_create));
        }
        // colunas cuja definição no `SHOW CREATE` tem byte que não é UTF-8 (com o nome real do banco)
        let ilegiveis: Vec<(String, String)> = colunas
            .iter()
            .filter(|c| {
                expressoes
                    .get(&c.tabela)
                    .and_then(Option::as_ref)
                    .and_then(|m| m.get(&c.nome.to_ascii_lowercase()))
                    .is_some_and(|e| e.ilegivel)
            })
            .map(|c| (c.tabela.clone(), c.nome.clone()))
            .collect();

        // Padrão binário literal, do `DEFAULT` do `SHOW CREATE`. Sem ele, ou com forma que não se
        // interpreta, a coluna não se garante: nunca o valor cortado do `information_schema`.
        let mut padroes_binarios = PadroesBinarios::new();
        let mut nao_lidos: Vec<(String, String)> = Vec::new();
        if !binarias.is_empty() {
            // com `NO_BACKSLASH_ESCAPES` a barra não escapa, e o texto com barra fica ambíguo
            let barra_escapa = !conn.no_backslash_escape();
            for (tabela, nomes) in &binarias {
                for nome in nomes {
                    let literal = expressoes
                        .get(tabela)
                        .and_then(Option::as_ref)
                        .and_then(|m| m.get(&nome.to_ascii_lowercase()))
                        .and_then(|c| c.literal.as_deref());
                    match literal.and_then(|l| padrao_binario_show_create(l, barra_escapa)) {
                        Some(padrao) => {
                            padroes_binarios.insert((tabela.clone(), nome.clone()), padrao);
                        }
                        None => nao_lidos.push((tabela.clone(), nome.clone())),
                    }
                }
            }
        }

        let expressao = if caps.expression { "`EXPRESSION`" } else { "NULL" };
        let estado_indice = if caps.is_visible {
            "`IS_VISIBLE`"
        } else if caps.ignored {
            "`IGNORED`"
        } else {
            "NULL"
        };
        let sql = format!(
            "SELECT table_schema, table_name, index_name, non_unique, seq_in_index, column_name, \
                    collation, sub_part, index_type, {expressao}, {estado_indice} \
             FROM information_schema.statistics \
             WHERE table_schema = ? AND BINARY table_schema = ?{} \
             ORDER BY table_name, BINARY table_name, index_name, BINARY index_name, seq_in_index",
            filtro("table_name")
        );
        parar_se_cancelado(cancelado)?;
        let rows: Vec<IndiceRow> = conn.exec(&sql, parametros(db, somente))?;
        let indices: Vec<IndiceBruto> = rows
            .into_iter()
            .filter_map(
                |(
                    schema,
                    tabela,
                    nome,
                    non_unique,
                    seq,
                    coluna,
                    collation,
                    sub_part,
                    index_type,
                    expressao,
                    estado,
                )| {
                    let tipo = index_type.unwrap_or_default();
                    let prefixo = if normalizar_tipo_indice(&tipo) == "SPATIAL" {
                        None
                    } else {
                        sub_part.and_then(|p| u32::try_from(p).ok()).filter(|p| *p > 0)
                    };
                    Some(IndiceBruto {
                        schema: schema?,
                        tabela: tabela?,
                        nome: nome?,
                        unico: non_unique.is_some_and(|n| n == 0),
                        seq: seq.unwrap_or(0).max(0) as u64,
                        coluna,
                        collation,
                        prefixo,
                        tipo,
                        expressao,
                        invisivel: caps.is_visible && estado.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("NO")),
                        ignorado: caps.ignored && estado.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("YES")),
                    })
                },
            )
            .collect();

        parar_se_cancelado(cancelado)?;
        let rows: Vec<FkRow> = conn.exec(
            format!(
                "SELECT k.table_schema, k.table_name, k.constraint_name, k.column_name, k.ordinal_position, \
                        k.referenced_table_schema, k.referenced_table_name, k.referenced_column_name, \
                        r.delete_rule, r.update_rule \
                 FROM information_schema.key_column_usage k \
                 LEFT JOIN information_schema.referential_constraints r \
                   ON r.constraint_schema = k.constraint_schema \
                  AND r.constraint_name = k.constraint_name \
                  AND r.table_name = k.table_name \
                 WHERE k.table_schema = ? AND BINARY k.table_schema = ? AND k.referenced_table_name IS NOT NULL{} \
                 ORDER BY k.table_name, BINARY k.table_name, k.constraint_name, BINARY k.constraint_name, \
                          k.ordinal_position",
                filtro("k.table_name")
            ),
            parametros(db, somente),
        )?;
        let chaves: Vec<FkBruta> = rows
            .into_iter()
            .filter_map(
                |(schema, tabela, nome, coluna, ordem, ref_schema, ref_tabela, ref_coluna, on_delete, on_update)| {
                    Some(FkBruta {
                        schema: schema?,
                        tabela: tabela?,
                        nome: nome?,
                        coluna: coluna?,
                        ordem: ordem.unwrap_or(0).max(0) as u64,
                        ref_schema,
                        ref_tabela,
                        ref_coluna,
                        on_delete: on_delete.unwrap_or_default(),
                        on_update: on_update.unwrap_or_default(),
                    })
                },
            )
            .collect();

        parar_se_cancelado(cancelado)?;
        let rows: Vec<ParRow> = conn.exec(
            format!(
                "SELECT DISTINCT table_schema, table_name FROM information_schema.partitions \
                 WHERE table_schema = ? AND BINARY table_schema = ? AND partition_name IS NOT NULL{} \
                 ORDER BY table_name",
                filtro("table_name")
            ),
            parametros(db, somente),
        )?;
        let particoes: Vec<ParticaoBruta> = rows
            .into_iter()
            .filter_map(|(schema, tabela)| Some(ParticaoBruta { schema: schema?, tabela: tabela? }))
            .collect();

        parar_se_cancelado(cancelado)?;
        let rows: Vec<TriplaRow> = conn.exec(
            format!(
                "SELECT table_schema, table_name, constraint_name FROM information_schema.table_constraints \
                 WHERE table_schema = ? AND BINARY table_schema = ? AND constraint_type = 'CHECK'{} \
                 ORDER BY table_name, BINARY table_name, constraint_name, BINARY constraint_name",
                filtro("table_name")
            ),
            parametros(db, somente),
        )?;
        let checks: Vec<CheckBruto> = rows
            .into_iter()
            .filter_map(|(schema, tabela, nome)| Some(CheckBruto { schema: schema?, tabela: tabela?, nome: nome? }))
            .collect();

        parar_se_cancelado(cancelado)?;
        let rows: Vec<TriplaRow> = conn.exec(
            format!(
                "SELECT trigger_schema, event_object_table, trigger_name FROM information_schema.triggers \
                 WHERE trigger_schema = ? AND BINARY trigger_schema = ?{} \
                 ORDER BY event_object_table, BINARY event_object_table, trigger_name, BINARY trigger_name",
                filtro("event_object_table")
            ),
            parametros(db, somente),
        )?;
        let triggers: Vec<TriggerBruto> = rows
            .into_iter()
            .filter_map(|(schema, tabela, nome)| Some(TriggerBruto { schema: schema?, tabela: tabela?, nome: nome? }))
            .collect();
        // Com filtro, os triggers saem do aviso (não bloqueiam) e viram só a lista de nomes.
        let gatilhos: Vec<String> = triggers.iter().map(|t| t.nome.clone()).collect();
        let triggers = if somente.is_some() { Vec::new() } else { triggers };

        parar_se_cancelado(cancelado)?;
        // Events são do banco inteiro: com filtro de tabela não são lidos.
        let rows: Vec<ParRow> = if somente.is_some() {
            Vec::new()
        } else {
            conn.exec(
                "SELECT event_schema, event_name FROM information_schema.events \
                 WHERE event_schema = ? AND BINARY event_schema = ? \
                 ORDER BY event_name, BINARY event_name",
                (db, db),
            )?
        };
        let eventos: Vec<EventoBruto> =
            rows.into_iter().filter_map(|(schema, nome)| Some(EventoBruto { schema: schema?, nome: nome? })).collect();

        let mut definicoes = Vec::new();
        for nome in vistas {
            parar_se_cancelado(cancelado)?;
            let resultado = ler_definicao(conn, db, TipoCodigo::View, &nome)?;
            definicoes.push(DefinicaoBruta { tipo: TipoCodigo::View, nome, resultado });
        }
        parar_se_cancelado(cancelado)?;
        // Rotinas são do banco inteiro: com filtro de tabela não são lidas.
        let rows: Vec<TriplaRow> = if somente.is_some() {
            Vec::new()
        } else {
            conn.exec(
                "SELECT routine_schema, routine_name, routine_type FROM information_schema.routines \
                 WHERE routine_schema = ? AND BINARY routine_schema = ? \
                   AND routine_type IN ('PROCEDURE', 'FUNCTION') \
                 ORDER BY routine_name, BINARY routine_name, routine_type",
                (db, db),
            )?
        };
        for (schema, nome, tipo) in rows {
            let (Some(schema), Some(nome), Some(tipo)) = (schema, nome, tipo) else { continue };
            if schema != db || banco_de_sistema(&schema) {
                continue;
            }
            let tipo = if tipo.eq_ignore_ascii_case("PROCEDURE") {
                TipoCodigo::Procedure
            } else if tipo.eq_ignore_ascii_case("FUNCTION") {
                TipoCodigo::Function
            } else {
                continue;
            };
            parar_se_cancelado(cancelado)?;
            let resultado = ler_definicao(conn, db, tipo, &nome)?;
            definicoes.push(DefinicaoBruta { tipo, nome, resultado });
        }

        let dados = DadosDoBanco {
            tabelas,
            colunas,
            indices,
            chaves,
            particoes,
            checks,
            triggers,
            eventos,
            definicoes,
            expressoes,
            padroes_binarios,
        };
        let mut leitura = montar_banco(db, mariadb, dados);
        padroes_nao_lidos(&nao_lidos, somente.is_some(), &mut leitura, &mut sobras);
        expressoes_nao_lidas(&ilegiveis, somente.is_some(), &mut leitura, &mut sobras);
        Ok(Modelo { leitura, gatilhos, sobras })
    }
}

/// Padrão de coluna binária a partir do literal do `DEFAULT` no `SHOW CREATE TABLE`: sem bytes é
/// `''` (texto vazio); com bytes é o literal `0x…` em hexadecimal maiúsculo. `None` quando o literal
/// não se interpreta com segurança (nada se garante).
fn padrao_binario_show_create(literal: &str, barra_escapa: bool) -> Option<Padrao> {
    let bytes = bytes_do_literal_show_create(literal, barra_escapa)?;
    if bytes.is_empty() {
        return Some(Padrao::Texto(String::new()));
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    Some(Padrao::Expressao(format!("0x{hex}")))
}

/// Bytes de um literal binário do `SHOW CREATE TABLE`: `0x` com hex de quantidade par, ou `'…'`
/// (com `_binary` antes ou não). Estrito: qualquer outra forma, escape que o MySQL não conhece,
/// aspas que não fecham, e barra invertida com `NO_BACKSLASH_ESCAPES` (`barra_escapa` falso) são
/// `None`.
fn bytes_do_literal_show_create(literal: &str, barra_escapa: bool) -> Option<Vec<u8>> {
    let literal = match literal.get(..7) {
        Some(prefixo) if prefixo.eq_ignore_ascii_case("_binary") => literal[7..].trim_start(),
        _ => literal,
    };
    if let Some(hex) = literal.strip_prefix("0x") {
        if hex.is_empty() || hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect();
    }
    let dentro = literal.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut out = Vec::new();
    let mut chars = dentro.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if barra_escapa => {
                let ch = caractere_do_escape(chars.next()?)?;
                out.extend_from_slice(ch.encode_utf8(&mut [0u8; 4]).as_bytes());
            }
            '\\' => return None,
            '\'' => {
                // dentro do texto, a aspa vem dobrada (`''`)
                if chars.next()? != '\'' {
                    return None;
                }
                out.push(b'\'');
            }
            // caractere reservado (`texto_sem_perda`): é o byte que não era UTF-8 no servidor
            outro => match byte_do_caractere(outro) {
                Some(b) => out.push(b),
                None => out.extend_from_slice(outro.encode_utf8(&mut [0u8; 4]).as_bytes()),
            },
        }
    }
    Some(out)
}

/// Destino das colunas de padrão binário que não se leram. Na comparação (`editor` falso), a tabela
/// sai com um aviso por coluna. No editor só a coluna fica bloqueada, como um atributo que o modelo
/// não lê: recriá-la apagaria o padrão. Tabela sem `sobras` (`None`) continua `None`.
fn padroes_nao_lidos(
    nao_lidos: &[(String, String)],
    editor: bool,
    leitura: &mut Leitura,
    sobras: &mut HashMap<String, Option<Vec<Sobra>>>,
) {
    for (tabela, coluna) in nao_lidos {
        if editor {
            if let Some(Some(lista)) = sobras.get_mut(tabela) {
                lista.push(Sobra {
                    item: Item::Coluna(coluna.clone()),
                    texto: "o padrão binário não pôde ser lido do servidor".into(),
                });
            }
        } else {
            leitura.avisos.push(AvisoLeitura::new(
                format!(
                    "Não foi possível ler o padrão binário da coluna `{tabela}`.`{coluna}`: a tabela ficou de fora da comparação."
                ),
                Efeito::Fora(Alvo::Tabela(tabela.clone())),
            ));
        }
    }
}

/// Colunas cuja definição no `SHOW CREATE` tem byte que não é UTF-8 (`ilegivel`): não se leem. No
/// editor a coluna ganha uma sobra, então recriá-la é bloqueado; na comparação a tabela sai, com aviso.
fn expressoes_nao_lidas(
    ilegiveis: &[(String, String)],
    editor: bool,
    leitura: &mut Leitura,
    sobras: &mut HashMap<String, Option<Vec<Sobra>>>,
) {
    for (tabela, coluna) in ilegiveis {
        if editor {
            if let Some(Some(lista)) = sobras.get_mut(tabela) {
                lista.push(Sobra {
                    item: Item::Coluna(coluna.clone()),
                    texto: "a expressão ou o padrão tem byte que não é UTF-8, e não pôde ser lido do servidor".into(),
                });
            }
        } else {
            leitura.avisos.push(AvisoLeitura::new(
                format!(
                    "Não foi possível ler a expressão ou o padrão da coluna `{tabela}`.`{coluna}` do SHOW CREATE TABLE (byte que não é UTF-8): a tabela ficou de fora da comparação."
                ),
                Efeito::Fora(Alvo::Tabela(tabela.clone())),
            ));
        }
    }
}

fn erro_banco_indisponivel(db: &str) -> DbError {
    DbError::Edit(format!("Banco `{db}` não existe ou o usuário não tem permissão para lê-lo."))
}

fn erro_banco_de_sistema(db: &str) -> DbError {
    DbError::Edit(format!("O banco `{db}` é do sistema e não é lido para comparar schemas."))
}

/// Início da faixa de uso privado reservada aqui (U+10FF00 a U+10FFFF). Cada byte que não é UTF-8 vira
/// `BASE_BYTE_INVALIDO + byte` no texto do `SHOW CREATE`, para o literal de padrão binário voltar ao byte
/// original sem perda.
const BASE_BYTE_INVALIDO: u32 = 0x10FF00;

/// Caractere reservado de um byte que não é UTF-8.
fn caractere_do_byte(b: u8) -> Option<char> {
    char::from_u32(BASE_BYTE_INVALIDO + u32::from(b))
}

/// Byte de um caractere reservado; `None` para os outros caracteres.
fn byte_do_caractere(c: char) -> Option<u8> {
    u8::try_from(u32::from(c).checked_sub(BASE_BYTE_INVALIDO)?).ok()
}

/// Há caractere reservado no texto (veio de um byte que não é UTF-8, ou o próprio texto já o usa).
fn tem_reservado(texto: &str) -> bool {
    texto.chars().any(|c| byte_do_caractere(c).is_some())
}

/// Texto do `SHOW CREATE TABLE` sem perda: UTF-8 válido fica como está, e cada byte que não é UTF-8
/// vira um caractere reservado. `None` quando o próprio texto já usa caractere reservado: ilegível.
fn texto_sem_perda(bytes: &[u8]) -> Option<String> {
    let mut out = String::with_capacity(bytes.len());
    for pedaco in bytes.utf8_chunks() {
        let valido = pedaco.valid();
        if tem_reservado(valido) {
            return None;
        }
        out.push_str(valido);
        for &b in pedaco.invalid() {
            out.push(caractere_do_byte(b)?);
        }
    }
    Some(out)
}

/// Expressão do `SHOW CREATE` (gerada, `DEFAULT (...)`) com caractere reservado não se lê: `None`, e o
/// `information_schema` cobre, como nos outros casos sem leitura.
fn expressao_legivel(texto: String) -> Option<String> {
    (!tem_reservado(&texto)).then_some(texto)
}

/// Sobras do `SHOW CREATE TABLE` para o editor. Nome de item com caractere reservado não se lê: `None`,
/// e a tabela fica não garantida. No texto mostrado, cada caractere reservado sai como `\xFF`.
fn sobras_lidas(create: &str) -> Option<Vec<Sobra>> {
    let mut lista = sobras_do_show_create(create)?;
    for sobra in &lista {
        let nome = match &sobra.item {
            Item::Coluna(n) | Item::Indice(n) | Item::Chave(n) => n,
        };
        if tem_reservado(nome) {
            return None;
        }
    }
    for sobra in &mut lista {
        sobra.texto = exibir_bytes(&sobra.texto);
    }
    Some(lista)
}

/// Texto para mostrar: cada caractere reservado vira `\xFF`, com o byte original.
fn exibir_bytes(texto: &str) -> String {
    let mut out = String::with_capacity(texto.len());
    for c in texto.chars() {
        match byte_do_caractere(c) {
            Some(b) => out.push_str(&format!("\\x{b:02X}")),
            None => out.push(c),
        }
    }
    out
}

fn ler_show_create_tabela(conn: &mut Conn, sql: &str) -> DbResult<Option<String>> {
    match conn.query_first::<mysql::Row, _>(sql) {
        Ok(Some(row)) => Ok(row
            .get_opt::<Option<Vec<u8>>, _>(1)
            .and_then(Result::ok)
            .flatten()
            .and_then(|bytes| texto_sem_perda(&bytes))
            .filter(|t| !t.trim().is_empty())),
        Ok(None) => Ok(None),
        Err(e) => {
            let err = DbError::from(e);
            if matches!(err, DbError::Cancelled) || err.is_connectivity_error() { Err(err) } else { Ok(None) }
        }
    }
}

fn eh_op(token: &Token<'_>, texto: &str) -> bool {
    token.kind == TokenKind::Op && token.text == texto
}

fn eh_palavra_token(token: &Token<'_>, palavra: &str) -> bool {
    token.kind == TokenKind::Word && token.text.eq_ignore_ascii_case(palavra)
}

fn valor_identificador(token: &Token<'_>) -> Option<String> {
    match token.kind {
        TokenKind::Id => {
            let dentro = token.text.strip_prefix('`')?.strip_suffix('`')?;
            Some(dentro.replace("``", "`"))
        }
        TokenKind::Word if !token.text.starts_with('@') => Some(token.text.to_string()),
        _ => None,
    }
}

fn proximo_token(tokens: &[Token<'_>], mut i: usize, fim: usize) -> Option<usize> {
    while i < fim {
        if tokens[i].kind != TokenKind::Comment {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn conteudo_parenteses(src: &str, tokens: &[Token<'_>], abre: usize, fim: usize) -> Option<(String, usize)> {
    let mut nivel = 0usize;
    for i in abre..fim {
        let token = &tokens[i];
        if eh_op(token, "(") {
            nivel += 1;
        } else if eh_op(token, ")") {
            nivel = nivel.checked_sub(1)?;
            if nivel == 0 {
                let inicio = tokens[abre].pos + tokens[abre].text.len();
                return Some((src.get(inicio..token.pos)?.to_string(), i));
            }
        }
    }
    None
}

fn expressao_current_timestamp(src: &str, tokens: &[Token<'_>], i: usize, fim: usize) -> Option<(String, usize)> {
    let mut ultimo = i;
    if let Some(abre) = proximo_token(tokens, i + 1, fim)
        && eh_op(&tokens[abre], "(")
    {
        let (_, fecha) = conteudo_parenteses(src, tokens, abre, fim)?;
        ultimo = fecha;
    }
    let inicio = tokens[i].pos;
    let final_ = tokens[ultimo].pos + tokens[ultimo].text.len();
    Some((src.get(inicio..final_)?.to_string(), ultimo))
}

fn ler_segmento_coluna_show_create(
    src: &str,
    tokens: &[Token<'_>],
    inicio: usize,
    fim: usize,
    out: &mut ExpressoesTabela,
) -> Option<()> {
    let Some(primeiro) = proximo_token(tokens, inicio, fim) else { return Some(()) };
    // Só definições de coluna começam com identificador entre crases; o resto é chave/índice.
    if tokens[primeiro].kind != TokenKind::Id {
        return Some(());
    }
    let nome = valor_identificador(&tokens[primeiro])?;
    // nome com caractere reservado não se lê: sem ele não há como identificar a coluna
    if tem_reservado(&nome) {
        return None;
    }
    let mut coluna = ExpressoesColuna::default();
    let mut j = primeiro + 1;
    let mut profundidade = 0usize;
    while j < fim {
        let token = &tokens[j];
        if token.kind == TokenKind::Comment {
            j += 1;
            continue;
        }
        if eh_op(token, "(") {
            profundidade += 1;
            j += 1;
            continue;
        }
        if eh_op(token, ")") {
            profundidade = profundidade.saturating_sub(1);
            j += 1;
            continue;
        }
        if profundidade > 0 {
            j += 1;
            continue;
        }
        if eh_palavra_token(token, "DEFAULT") {
            if let Some(prox) = proximo_token(tokens, j + 1, fim) {
                if eh_op(&tokens[prox], "(") {
                    let (conteudo, fecha) = conteudo_parenteses(src, tokens, prox, fim)?;
                    coluna.padrao = expressao_legivel(conteudo.trim().to_string());
                    j = fecha + 1;
                    continue;
                }
                if eh_palavra_token(&tokens[prox], "CURRENT_TIMESTAMP") {
                    let (texto, ultimo) = expressao_current_timestamp(src, tokens, prox, fim)?;
                    coluna.padrao = expressao_legivel(texto);
                    j = ultimo + 1;
                    continue;
                }
                coluna.literal = literal_do_default(src, tokens, prox, fim);
            }
        } else if eh_palavra_token(token, "GENERATED") {
            let mut k = j + 1;
            let mut as_idx = None;
            while k < fim {
                if tokens[k].kind == TokenKind::Comment {
                    k += 1;
                    continue;
                }
                if eh_palavra_token(&tokens[k], "AS") {
                    as_idx = Some(k);
                    break;
                }
                k += 1;
            }
            let as_idx = as_idx?;
            let abre = proximo_token(tokens, as_idx + 1, fim)?;
            if !eh_op(&tokens[abre], "(") {
                return None;
            }
            let (conteudo, fecha) = conteudo_parenteses(src, tokens, abre, fim)?;
            coluna.gerada = expressao_legivel(conteudo.trim().to_string());
            j = fecha + 1;
            continue;
        }
        j += 1;
    }
    // caractere reservado fora do literal de `DEFAULT` (gerada, `DEFAULT (...)`, tipo): não se lê
    let reservados = |t: &str| t.chars().filter(|&c| byte_do_caractere(c).is_some()).count();
    let no_segmento: usize = tokens[inicio..fim].iter().map(|t| reservados(t.text)).sum();
    let no_literal = coluna.literal.as_deref().map_or(0, reservados);
    coluna.ilegivel = no_segmento > no_literal;
    out.insert(nome.to_ascii_lowercase(), coluna);
    Some(())
}

/// Literal que começa no token `prox`, depois de `DEFAULT`: `0x…`, `'…'`, ou `_binary` seguido de
/// `'…'`. Vem como está no texto (`src`); o valor sai em `padrao_binario_show_create`. `None` para
/// `NULL`, número, nome e o resto.
fn literal_do_default(src: &str, tokens: &[Token<'_>], prox: usize, fim: usize) -> Option<String> {
    let t = &tokens[prox];
    match t.kind {
        TokenKind::Num | TokenKind::Str => Some(t.text.to_string()),
        TokenKind::Word if t.text.eq_ignore_ascii_case("_binary") => {
            let s = &tokens[proximo_token(tokens, prox + 1, fim)?];
            if s.kind != TokenKind::Str {
                return None;
            }
            src.get(t.pos..s.pos + s.text.len()).map(str::to_string)
        }
        _ => None,
    }
}

/// Extrai as expressões de coluna (gerada e `DEFAULT (...)`) do `SHOW CREATE TABLE`.
/// `None` quando a estrutura não é um `CREATE TABLE` que dê para interpretar com segurança.
fn extrair_expressoes_show_create(create: &str) -> Option<ExpressoesTabela> {
    let tokens = lex(create);
    let table = tokens.iter().position(|t| eh_palavra_token(t, "TABLE"))?;
    let abre = (table + 1..tokens.len()).find(|&i| eh_op(&tokens[i], "("))?;
    let (_, fecha) = conteudo_parenteses(create, &tokens, abre, tokens.len())?;
    let mut out = ExpressoesTabela::new();
    let mut inicio = abre + 1;
    let mut nivel = 0usize;
    let mut i = abre + 1;
    while i < fecha {
        let token = &tokens[i];
        if eh_op(token, "(") {
            nivel += 1;
        } else if eh_op(token, ")") {
            nivel = nivel.saturating_sub(1);
        } else if nivel == 0 && eh_op(token, ",") {
            ler_segmento_coluna_show_create(create, &tokens, inicio, i, &mut out)?;
            inicio = i + 1;
        }
        i += 1;
    }
    if inicio < fecha {
        ler_segmento_coluna_show_create(create, &tokens, inicio, fecha, &mut out)?;
    }
    Some(out)
}

/// Caractere de uma sequência de escape do MySQL (`\n`, `\0`, `\\`…); `None` quando não é uma delas.
fn caractere_do_escape(esc: char) -> Option<char> {
    Some(match esc {
        '0' => '\0',
        'b' => '\u{0008}',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'Z' => '\u{001A}',
        '\\' => '\\',
        '\'' => '\'',
        '"' => '"',
        _ => return None,
    })
}

/// Desfaz uma camada de escape de texto do MySQL (a que o `information_schema` 8.4 acrescenta).
fn desfazer_escape_mysql(texto: &str) -> String {
    let mut out = String::with_capacity(texto.len());
    let mut chars = texto.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(esc) = chars.next() else {
            out.push('\\');
            break;
        };
        out.push(caractere_do_escape(esc).unwrap_or(esc));
    }
    out
}

/// Um banco sem linhas em `information_schema.tables` pode estar vazio ou fora do alcance do
/// usuário (que só enxerga o nome em `schemata`): `SHOW FULL TABLES` diz qual dos dois.
fn confirmar_acesso_a_banco_vazio(conn: &mut Conn, db: &str) -> DbResult<()> {
    let sql = format!("SHOW FULL TABLES FROM {}", ident(db));
    match conn.query::<(String, String), _>(sql) {
        Ok(_) => Ok(()),
        Err(e) => {
            let err = DbError::from(e);
            match &err {
                DbError::Mysql(mysql::Error::MySqlError(m)) if matches!(m.code, 1044 | 1049 | 1142 | 1227) => {
                    Err(erro_banco_indisponivel(db))
                }
                _ => Err(err),
            }
        }
    }
}

/// Motivo de falha do `SHOW CREATE` quando o erro do servidor é de permissão ou objeto sumido.
fn motivo_do_erro(err: &DbError) -> Option<MotivoFalha> {
    let DbError::Mysql(mysql::Error::MySqlError(m)) = err else { return None };
    if SEM_PERMISSAO.contains(&m.code) {
        Some(MotivoFalha::SemPermissao)
    } else if OBJETO_SUMIU.contains(&m.code) {
        Some(MotivoFalha::Sumiu)
    } else if m.code == 1356 {
        // view inválida: o objeto existe, mas a definição não pôde ser lida
        Some(MotivoFalha::Ilegivel)
    } else {
        None
    }
}

fn ler_definicao(conn: &mut Conn, db: &str, tipo: TipoCodigo, nome: &str) -> DbResult<Result<String, MotivoFalha>> {
    let kind = match tipo {
        TipoCodigo::View => ObjectKind::View,
        TipoCodigo::Procedure => ObjectKind::Procedure,
        TipoCodigo::Function => ObjectKind::Function,
    };
    let Some(sql) = show_create_sql(kind, db, nome) else {
        return Ok(Err(MotivoFalha::Ilegivel));
    };
    match conn.query_first::<mysql::Row, _>(sql) {
        Ok(None) => Ok(Err(MotivoFalha::Sumiu)),
        Ok(Some(row)) => {
            let coluna = if tipo == TipoCodigo::View { 1 } else { 2 };
            let lida = row.get_opt::<Option<String>, _>(coluna).and_then(Result::ok);
            Ok(match lida {
                Some(Some(texto)) if !texto.trim().is_empty() => Ok(texto),
                Some(None) => Err(MotivoFalha::SemPermissao),
                _ => Err(MotivoFalha::Ilegivel),
            })
        }
        Err(e) => {
            let err = DbError::from(e);
            match motivo_do_erro(&err) {
                Some(motivo) => Ok(Err(motivo)),
                None => Err(err),
            }
        }
    }
}

fn nome_tipo(tipo: TipoCodigo) -> &'static str {
    match tipo {
        TipoCodigo::View => "view",
        TipoCodigo::Procedure => "procedure",
        TipoCodigo::Function => "função",
    }
}

/// Montagem pura do modelo a partir das linhas lidas do servidor.
fn montar_banco(db: &str, mariadb: bool, dados: DadosDoBanco) -> Leitura {
    let DadosDoBanco {
        tabelas,
        colunas,
        indices,
        chaves,
        particoes,
        checks,
        triggers,
        eventos,
        definicoes,
        expressoes,
        padroes_binarios,
    } = dados;
    let mut banco = Banco::default();
    let mut avisos = Vec::new();

    for row in tabelas {
        if row.schema != db || banco_de_sistema(&row.schema) {
            continue;
        }
        if row.tipo.eq_ignore_ascii_case("BASE TABLE") {
            let charset = charset_de_collation(&row.collation);
            banco.tabelas.push(Tabela {
                nome: row.nome,
                engine: row.engine,
                charset,
                collation: row.collation,
                comentario: row.comentario,
                colunas: Vec::new(),
                indices: Vec::new(),
                indices_nao_comparados: Vec::new(),
                chaves_estrangeiras: Vec::new(),
            });
        } else if row.tipo.eq_ignore_ascii_case("VIEW")
            || row.tipo.eq_ignore_ascii_case("SYSTEM VIEW")
            || row.tipo.eq_ignore_ascii_case("TEMPORARY")
        {
            // views entram em `codigo`; views de sistema e temporárias ficam de fora
        } else {
            avisos.push(AvisoLeitura::new(
                format!("Objeto `{}` do tipo `{}` não é representado no modelo.", row.nome, row.tipo),
                Efeito::Fora(Alvo::Ambos(row.nome.clone())),
            ));
        }
    }

    for row in colunas {
        if row.schema != db || banco_de_sistema(&row.schema) {
            continue;
        }
        let gerada_esperada = eh_gerada(&row.extra);
        let default_gerado = !mariadb && eh_default_gerado(&row.extra);
        let expressoes_coluna = if gerada_esperada || default_gerado {
            expressoes.get(&row.tabela).and_then(|t| t.as_ref()).and_then(|m| m.get(&row.nome.to_ascii_lowercase()))
        } else {
            None
        };
        let armazenada = eh_armazenada(&row.extra);
        let (mut gerada, faltou_gerada) = gerada_da_linha(&row.extra, row.geracao.as_deref());
        if gerada_esperada && !mariadb {
            let do_show = expressoes_coluna.and_then(|c| c.gerada.as_deref()).map(str::trim).filter(|e| !e.is_empty());
            if let Some(expressao) = do_show {
                gerada = Some(ColunaGerada { expressao: expressao.to_string(), armazenada });
            } else if let Some(bruto) = row.geracao.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
                avisos.push(AvisoLeitura::new(
                    format!(
                        "Não foi possível extrair a expressão gerada da coluna `{}`.`{}` do SHOW CREATE TABLE; o escape do information_schema foi desfeito.",
                        row.tabela, row.nome
                    ),
                    Efeito::Nada,
                ));
                gerada = Some(ColunaGerada { expressao: desfazer_escape_mysql(bruto), armazenada });
            }
        }
        if faltou_gerada && gerada.is_none() {
            // a coluna fica sem a expressão: comparar a tabela com ela daria uma alteração falsa
            avisos.push(AvisoLeitura::new(
                format!(
                    "A expressão da coluna gerada `{}`.`{}` não pôde ser lida: atributo gerado ignorado.",
                    row.tabela, row.nome
                ),
                Efeito::Fora(Alvo::Tabela(row.tabela.clone())),
            ));
        }
        let padrao = if row.binario_literal {
            // lido do `SHOW CREATE TABLE`; sem leitura (`None`), o padrão não se garante
            padroes_binarios.get(&(row.tabela.clone(), row.nome.clone())).cloned()
        } else if default_gerado {
            let do_show = expressoes_coluna.and_then(|c| c.padrao.as_deref()).map(str::trim).filter(|e| !e.is_empty());
            if let Some(expressao) = do_show {
                Some(Padrao::Expressao(expressao.to_string()))
            } else if let Some(bruto) = row.padrao.as_deref() {
                avisos.push(AvisoLeitura::new(
                    format!(
                        "Não foi possível extrair a expressão padrão da coluna `{}`.`{}` do SHOW CREATE TABLE; o escape do information_schema foi desfeito.",
                        row.tabela, row.nome
                    ),
                    Efeito::Nada,
                ));
                Some(Padrao::Expressao(desfazer_escape_mysql(bruto)))
            } else {
                None
            }
        } else {
            Padrao::do_servidor(row.padrao.as_deref(), &row.extra, &row.tipo, mariadb)
        };
        let Some(tabela) = banco.tabelas.iter_mut().find(|t| t.nome == row.tabela) else { continue };
        tabela.colunas.push(Coluna {
            nome: row.nome,
            tipo: row.tipo,
            nulo: row.nulo,
            padrao,
            extra: row.extra,
            comentario: row.comentario,
            collation: row.collation,
            gerada,
        });
    }

    montar_indices(db, &mut banco, indices, &mut avisos);
    montar_chaves(db, &mut banco, chaves, &mut avisos);
    montar_recursos_nao_representados(db, &banco, &particoes, &checks, &triggers, &eventos, &mut avisos);
    montar_definicoes(db, &mut banco, definicoes, &mut avisos);
    Leitura { banco, avisos }
}

fn eh_gerada(extra: &str) -> bool {
    extra.split_whitespace().any(|t| {
        t.eq_ignore_ascii_case("VIRTUAL") || t.eq_ignore_ascii_case("STORED") || t.eq_ignore_ascii_case("PERSISTENT")
    })
}

fn eh_armazenada(extra: &str) -> bool {
    extra.split_whitespace().any(|t| t.eq_ignore_ascii_case("STORED") || t.eq_ignore_ascii_case("PERSISTENT"))
}

fn eh_default_gerado(extra: &str) -> bool {
    extra.split_whitespace().any(|t| t.eq_ignore_ascii_case("DEFAULT_GENERATED"))
}

fn gerada_da_linha(extra: &str, expressao: Option<&str>) -> (Option<ColunaGerada>, bool) {
    if !eh_gerada(extra) {
        return (None, false);
    }
    let armazenada = eh_armazenada(extra);
    match expressao.map(str::trim).filter(|e| !e.is_empty()) {
        Some(expressao) => (Some(ColunaGerada { expressao: expressao.to_string(), armazenada }), false),
        None => (None, true),
    }
}

struct GrupoIndice {
    tabela: String,
    nome: String,
    linhas: Vec<IndiceBruto>,
}

/// O que um aviso de índice ignorado tira da comparação: só o índice, da tabela dele.
fn efeito_indice(grupo: &GrupoIndice) -> Efeito {
    Efeito::Fora(Alvo::Indice { tabela: grupo.tabela.clone(), nome: grupo.nome.clone() })
}

fn montar_indices(db: &str, banco: &mut Banco, indices: Vec<IndiceBruto>, avisos: &mut Vec<AvisoLeitura>) {
    let mut grupos: Vec<GrupoIndice> = Vec::new();
    for row in indices {
        if row.schema != db || banco_de_sistema(&row.schema) {
            continue;
        }
        if !banco.tabelas.iter().any(|t| t.nome == row.tabela) {
            continue;
        }
        match grupos.iter_mut().find(|g| g.tabela == row.tabela && g.nome == row.nome) {
            Some(g) => g.linhas.push(row),
            None => grupos.push(GrupoIndice { tabela: row.tabela.clone(), nome: row.nome.clone(), linhas: vec![row] }),
        }
    }
    for mut grupo in grupos {
        grupo.linhas.sort_by_key(|r| r.seq);
        let expressao = grupo.linhas.iter().any(|r| {
            r.expressao.as_deref().is_some_and(|e| !e.trim().is_empty())
                || r.coluna.as_deref().is_none_or(|c| c.is_empty())
        });
        let invisivel = grupo.linhas.iter().any(|r| r.invisivel);
        let ignorado = grupo.linhas.iter().any(|r| r.ignorado);
        if expressao {
            avisos.push(AvisoLeitura::new(
                format!(
                    "O índice `{}` da tabela `{}` usa expressão, que não é representada no modelo: índice ignorado.",
                    grupo.nome, grupo.tabela
                ),
                efeito_indice(&grupo),
            ));
        }
        if invisivel {
            avisos.push(AvisoLeitura::new(
                format!(
                    "O índice `{}` da tabela `{}` é invisível, que não é representado no modelo: índice ignorado.",
                    grupo.nome, grupo.tabela
                ),
                efeito_indice(&grupo),
            ));
        }
        if ignorado {
            avisos.push(AvisoLeitura::new(
                format!(
                    "O índice `{}` da tabela `{}` é IGNORED (ignorado), que não é representado no modelo: índice ignorado.",
                    grupo.nome, grupo.tabela
                ),
                efeito_indice(&grupo),
            ));
        }
        if expressao || invisivel || ignorado {
            if let Some(tabela) = banco.tabelas.iter_mut().find(|t| t.nome == grupo.tabela)
                && !tabela.indices_nao_comparados.contains(&grupo.nome)
            {
                tabela.indices_nao_comparados.push(grupo.nome);
            }
            continue;
        }
        let Some(primeira) = grupo.linhas.first() else { continue };
        let unico = primeira.unico;
        let tipo = normalizar_tipo_indice(&primeira.tipo);
        let colunas: Vec<ColunaIndice> = grupo
            .linhas
            .iter()
            .filter_map(|r| {
                let nome = r.coluna.clone()?;
                let desc = r.collation.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("D"));
                let prefixo = if tipo == "SPATIAL" { None } else { r.prefixo };
                Some(ColunaIndice { nome, prefixo, desc })
            })
            .collect();
        if colunas.is_empty() {
            continue;
        }
        if let Some(tabela) = banco.tabelas.iter_mut().find(|t| t.nome == grupo.tabela) {
            tabela.indices.push(Indice { nome: grupo.nome, unico, tipo, colunas });
        }
    }
}

struct GrupoFk {
    tabela: String,
    nome: String,
    linhas: Vec<FkBruta>,
}

/// O que um aviso de FK ignorada tira da comparação: só a FK, da tabela dela.
fn efeito_fk(grupo: &GrupoFk) -> Efeito {
    Efeito::Fora(Alvo::ChaveEstrangeira { tabela: grupo.tabela.clone(), nome: grupo.nome.clone() })
}

fn montar_chaves(db: &str, banco: &mut Banco, chaves: Vec<FkBruta>, avisos: &mut Vec<AvisoLeitura>) {
    let mut grupos: Vec<GrupoFk> = Vec::new();
    for row in chaves {
        if row.schema != db || banco_de_sistema(&row.schema) {
            continue;
        }
        if !banco.tabelas.iter().any(|t| t.nome == row.tabela) {
            continue;
        }
        match grupos.iter_mut().find(|g| g.tabela == row.tabela && g.nome == row.nome) {
            Some(g) => g.linhas.push(row),
            None => grupos.push(GrupoFk { tabela: row.tabela.clone(), nome: row.nome.clone(), linhas: vec![row] }),
        }
    }
    for mut grupo in grupos {
        grupo.linhas.sort_by_key(|r| r.ordem);
        let Some(primeira) = grupo.linhas.first() else { continue };
        if primeira.ref_schema.as_deref() != Some(db) {
            let alvo = match primeira.ref_schema.as_deref() {
                Some(outro) => format!("banco `{outro}`"),
                None => "um banco desconhecido".into(),
            };
            avisos.push(AvisoLeitura::new(
                format!(
                    "A chave estrangeira `{}` da tabela `{}` aponta para outro ({alvo}) e não é representada no modelo.",
                    grupo.nome, grupo.tabela
                ),
                efeito_fk(&grupo),
            ));
            continue;
        }
        let Some(tabela_ref) = primeira.ref_tabela.clone() else {
            avisos.push(AvisoLeitura::new(
                format!(
                    "A chave estrangeira `{}` da tabela `{}` não tem tabela referenciada e foi ignorada.",
                    grupo.nome, grupo.tabela
                ),
                efeito_fk(&grupo),
            ));
            continue;
        };
        let mut colunas = Vec::new();
        let mut colunas_ref = Vec::new();
        let mut completa = true;
        for linha in &grupo.linhas {
            if linha.coluna.is_empty() {
                completa = false;
                break;
            }
            let Some(ref_coluna) = linha.ref_coluna.as_deref().filter(|c| !c.is_empty()) else {
                completa = false;
                break;
            };
            colunas.push(linha.coluna.clone());
            colunas_ref.push(ref_coluna.to_string());
        }
        if !completa {
            avisos.push(AvisoLeitura::new(
                format!(
                    "A chave estrangeira `{}` da tabela `{}` tem metadados incompletos e foi ignorada.",
                    grupo.nome, grupo.tabela
                ),
                efeito_fk(&grupo),
            ));
            continue;
        }
        let fk = ChaveEstrangeira {
            nome: grupo.nome,
            colunas,
            tabela_ref,
            colunas_ref,
            on_delete: primeira.on_delete.clone(),
            on_update: primeira.on_update.clone(),
        };
        if let Some(tabela) = banco.tabelas.iter_mut().find(|t| t.nome == grupo.tabela) {
            tabela.chaves_estrangeiras.push(fk);
        }
    }
}

fn montar_recursos_nao_representados(
    db: &str,
    banco: &Banco,
    particoes: &[ParticaoBruta],
    checks: &[CheckBruto],
    triggers: &[TriggerBruto],
    eventos: &[EventoBruto],
    avisos: &mut Vec<AvisoLeitura>,
) {
    let mut particoes_vistas: Vec<String> = Vec::new();
    for p in particoes {
        if p.schema != db || banco_de_sistema(&p.schema) || particoes_vistas.contains(&p.tabela) {
            continue;
        }
        if banco.tabelas.iter().any(|t| t.nome == p.tabela) {
            particoes_vistas.push(p.tabela.clone());
            avisos.push(AvisoLeitura::new(
                format!("A tabela `{}` tem partição, recurso que o modelo não representa.", p.tabela),
                Efeito::Nada,
            ));
        }
    }
    for c in checks {
        if c.schema != db || banco_de_sistema(&c.schema) {
            continue;
        }
        if banco.tabelas.iter().any(|t| t.nome == c.tabela) {
            avisos.push(AvisoLeitura::new(
                format!("A restrição CHECK `{}` da tabela `{}` não é representada no modelo.", c.nome, c.tabela),
                Efeito::Nada,
            ));
        }
    }
    for t in triggers {
        if t.schema != db || banco_de_sistema(&t.schema) {
            continue;
        }
        if banco.tabelas.iter().any(|tab| tab.nome == t.tabela) {
            avisos.push(AvisoLeitura::new(
                format!("O trigger `{}` da tabela `{}` não é representado no modelo.", t.nome, t.tabela),
                Efeito::Nada,
            ));
        }
    }
    for e in eventos {
        if e.schema != db || banco_de_sistema(&e.schema) {
            continue;
        }
        avisos.push(AvisoLeitura::new(format!("O event `{}` não é representado no modelo.", e.nome), Efeito::Nada));
    }
}

fn montar_definicoes(db: &str, banco: &mut Banco, definicoes: Vec<DefinicaoBruta>, avisos: &mut Vec<AvisoLeitura>) {
    for definicao in definicoes {
        // o objeto de fora da leitura: só ele sai da comparação, pelo nome e pelo tipo
        let fora = Efeito::Fora(Alvo::Codigo { tipo: definicao.tipo, nome: definicao.nome.clone() });
        match definicao.resultado {
            Ok(texto) => {
                let (limpo, tirou_definer, avisos_definicao) =
                    limpar_definicao(db, definicao.tipo, &definicao.nome, &texto);
                if tirou_definer {
                    avisos.push(AvisoLeitura::new(
                        format!(
                            "A definição da {} `{}` usava DEFINER; o DEFINER foi removido.",
                            nome_tipo(definicao.tipo),
                            definicao.nome
                        ),
                        Efeito::Nada,
                    ));
                }
                avisos.extend(avisos_definicao);
                banco.codigo.push(Codigo { tipo: definicao.tipo, nome: definicao.nome, definicao: limpo });
            }
            Err(MotivoFalha::SemPermissao) => avisos.push(AvisoLeitura::new(
                format!(
                    "Sem permissão para ver a definição da {} `{}`: objeto ignorado.",
                    nome_tipo(definicao.tipo),
                    definicao.nome
                ),
                fora,
            )),
            Err(MotivoFalha::Sumiu) => avisos.push(AvisoLeitura::new(
                format!(
                    "A {} `{}` sumiu entre a listagem e o SHOW CREATE: objeto ignorado.",
                    nome_tipo(definicao.tipo),
                    definicao.nome
                ),
                fora,
            )),
            Err(MotivoFalha::Ilegivel) => avisos.push(AvisoLeitura::new(
                format!(
                    "Não foi possível ler a definição da {} `{}`: objeto ignorado.",
                    nome_tipo(definicao.tipo),
                    definicao.nome
                ),
                fora,
            )),
        }
    }
}

type TrechoRemovido = (usize, usize);

fn eh_conta_token(token: &Token<'_>) -> bool {
    matches!(token.kind, TokenKind::Str | TokenKind::Id)
        || (token.kind == TokenKind::Word && !token.text.starts_with('@'))
}

fn eh_arroba(token: &Token<'_>) -> bool {
    token.text == "@" && matches!(token.kind, TokenKind::Word | TokenKind::Op)
}

fn anterior_token(tokens: &[Token<'_>], i: usize) -> Option<usize> {
    (0..i).rev().find(|&j| tokens[j].kind != TokenKind::Comment)
}

/// Remove o trecho de `tokens[inicio..=fim]` preservando comentários dentro dele, e os espaços
/// logo depois do fim (como o `DEFINER` antigo fazia).
fn intervalo_sem_comentarios(src: &str, tokens: &[Token<'_>], inicio: usize, fim: usize) -> Vec<TrechoRemovido> {
    let comeco = tokens[inicio].pos;
    let termino = tokens[fim].pos + tokens[fim].text.len();
    let mut ranges = Vec::new();
    let mut cursor = comeco;
    for token in &tokens[inicio..=fim] {
        if token.kind == TokenKind::Comment {
            if cursor < token.pos {
                ranges.push((cursor, token.pos));
            }
            cursor = token.pos + token.text.len();
        }
    }
    if cursor < termino {
        ranges.push((cursor, termino));
    }
    let mut depois = termino;
    while let Some(c) = src[depois..].chars().next().filter(|c| c.is_whitespace()) {
        depois += c.len_utf8();
    }
    if depois > termino {
        ranges.push((termino, depois));
    }
    ranges
}

/// Tira o `DEFINER = usuario@host` do cabeçalho (`CREATE ... VIEW`/`PROCEDURE`/`FUNCTION`), sem
/// tocar em `SQL SECURITY DEFINER` nem no corpo.
fn remover_definer(src: &str, tokens: &[Token<'_>]) -> (Vec<TrechoRemovido>, bool) {
    let Some(limite) = tokens.iter().position(|t| {
        eh_palavra_token(t, "VIEW") || eh_palavra_token(t, "PROCEDURE") || eh_palavra_token(t, "FUNCTION")
    }) else {
        return (Vec::new(), false);
    };
    let mut ranges = Vec::new();
    let mut removeu = false;
    let mut i = 0usize;
    while i < limite {
        if !eh_palavra_token(&tokens[i], "DEFINER") {
            i += 1;
            continue;
        }
        let Some(igual) = proximo_token(tokens, i + 1, limite) else { break };
        if !eh_op(&tokens[igual], "=") {
            i += 1;
            continue;
        }
        let mut ultimo = igual;
        if let Some(conta) = proximo_token(tokens, igual + 1, limite) {
            if eh_palavra_token(&tokens[conta], "CURRENT_USER") {
                ultimo = conta;
                if let Some(abre) = proximo_token(tokens, conta + 1, limite)
                    && eh_op(&tokens[abre], "(")
                {
                    ultimo = abre;
                    if let Some(fecha) = proximo_token(tokens, abre + 1, limite)
                        && eh_op(&tokens[fecha], ")")
                    {
                        ultimo = fecha;
                    }
                }
            } else if eh_conta_token(&tokens[conta]) {
                ultimo = conta;
                if let Some(arroba) = proximo_token(tokens, conta + 1, limite)
                    && eh_arroba(&tokens[arroba])
                {
                    ultimo = arroba;
                    if let Some(host) = proximo_token(tokens, arroba + 1, limite)
                        && eh_conta_token(&tokens[host])
                    {
                        ultimo = host;
                    }
                }
            }
        }
        // Espaços dentro do trecho e o logo depois do fim não precisam ficar; comentários ficam.
        ranges.extend(intervalo_sem_comentarios(src, tokens, i, ultimo));
        removeu = true;
        i = ultimo + 1;
    }
    (ranges, removeu)
}

fn aplicar_remocoes(src: &str, mut ranges: Vec<TrechoRemovido>) -> String {
    ranges.sort_unstable();
    let mut out = String::with_capacity(src.len());
    let mut pos = 0usize;
    for (a, b) in ranges {
        if b <= pos || a >= b {
            continue;
        }
        let a = a.max(pos);
        if a > pos {
            out.push_str(&src[pos..a]);
        }
        pos = b;
    }
    if pos < src.len() {
        out.push_str(&src[pos..]);
    }
    out
}

fn abre_subconsulta(tokens: &[Token<'_>], abre: usize) -> bool {
    matches!(
        proximo_token(tokens, abre + 1, tokens.len()),
        Some(j) if eh_palavra_token(&tokens[j], "SELECT") || eh_palavra_token(&tokens[j], "WITH")
    )
}

/// Marca os tokens que abrem uma referência de tabela: depois de `FROM`, `JOIN` ou vírgula da
/// lista de `FROM`, rastreando parênteses para subconsultas e ignorando `FROM` de expressões
/// (`EXTRACT(... FROM ...)`), onde ainda não há `SELECT` no parêntese. Parênteses de lista de
/// tabelas (`FROM (t JOIN u ...)`) mantêm a posição de tabela por dentro; subconsulta e função
/// abrem um contexto novo como antes.
fn posicoes_de_tabela(tokens: &[Token<'_>]) -> Vec<bool> {
    struct Contexto {
        tem_select: bool,
        em_from: bool,
    }
    let mut out = vec![false; tokens.len()];
    let mut pilha = vec![Contexto { tem_select: false, em_from: false }];
    let mut anterior: Option<usize> = None;
    for (i, token) in tokens.iter().enumerate() {
        if token.kind == TokenKind::Comment {
            continue;
        }
        let (tem_select, em_from) = {
            let ctx = pilha.last().expect("pilha sempre tem o nível de cima");
            (ctx.tem_select, ctx.em_from)
        };
        out[i] = match anterior {
            Some(p) => {
                let prev = &tokens[p];
                if eh_palavra_token(prev, "FROM") {
                    tem_select && em_from
                } else if eh_palavra_token(prev, "JOIN") || eh_palavra_token(prev, "STRAIGHT_JOIN") {
                    true
                } else if eh_op(prev, ",") || eh_op(prev, "(") {
                    em_from
                } else {
                    false
                }
            }
            None => false,
        };
        match token.kind {
            TokenKind::Op if token.text == "(" => {
                if out[i] && !abre_subconsulta(tokens, i) {
                    pilha.push(Contexto { tem_select, em_from: true });
                } else {
                    pilha.push(Contexto { tem_select: false, em_from: false });
                }
            }
            TokenKind::Op if token.text == ")" => {
                if pilha.len() > 1 {
                    pilha.pop();
                }
            }
            TokenKind::Op if token.text == ";" => {
                if let Some(ctx) = pilha.last_mut() {
                    ctx.em_from = false;
                }
            }
            TokenKind::Word => {
                let ctx = pilha.last_mut().expect("pilha sempre tem o nível de cima");
                if token.text.eq_ignore_ascii_case("SELECT") {
                    ctx.tem_select = true;
                } else if token.text.eq_ignore_ascii_case("FROM") && ctx.tem_select {
                    ctx.em_from = true;
                } else if [
                    "WHERE",
                    "GROUP",
                    "HAVING",
                    "ORDER",
                    "LIMIT",
                    "UNION",
                    "EXCEPT",
                    "INTERSECT",
                    "WINDOW",
                    "QUALIFY",
                    "INTO",
                    "RETURNING",
                    "FOR",
                    "LOCK",
                ]
                .iter()
                .any(|p| token.text.eq_ignore_ascii_case(p))
                {
                    ctx.em_from = false;
                }
            }
            _ => {}
        }
        anterior = Some(i);
    }
    out
}

fn aviso_qualificador_view(nome: &str, db: &str) -> AvisoLeitura {
    AvisoLeitura::new(
        format!(
            "Na definição da view `{nome}`, o qualificador `{db}.` estava em posição ambígua e foi mantido como está."
        ),
        Efeito::Nada,
    )
}

/// Em view, só tira `banco.` quando é o banco com certeza: três partes (`banco`.`tabela`.`coluna`)
/// ou duas em posição de tabela (`FROM`/`JOIN`/vírgula do `FROM`). O resto fica e avisa.
fn remover_qualificador_da_view(
    db: &str,
    nome: &str,
    tokens: &[Token<'_>],
    inicio: usize,
    posicoes: &[bool],
    ranges: &mut Vec<TrechoRemovido>,
    avisos: &mut Vec<AvisoLeitura>,
) {
    let mut i = inicio;
    while i < tokens.len() {
        let token = &tokens[i];
        if token.kind == TokenKind::Comment || valor_identificador(token).as_deref() != Some(db) {
            i += 1;
            continue;
        }
        if anterior_token(tokens, i).is_some_and(|a| eh_op(&tokens[a], ".")) {
            i += 1;
            continue;
        }
        let Some(dot) = proximo_token(tokens, i + 1, tokens.len()) else {
            i += 1;
            continue;
        };
        if !eh_op(&tokens[dot], ".") {
            i += 1;
            continue;
        }
        let Some(segundo) = proximo_token(tokens, dot + 1, tokens.len()) else {
            avisos.push(aviso_qualificador_view(nome, db));
            i += 1;
            continue;
        };
        if valor_identificador(&tokens[segundo]).is_none() {
            avisos.push(aviso_qualificador_view(nome, db));
            i += 1;
            continue;
        }
        if let Some(dot2) = proximo_token(tokens, segundo + 1, tokens.len()).filter(|&j| eh_op(&tokens[j], ".")) {
            let Some(terceiro) = proximo_token(tokens, dot2 + 1, tokens.len()) else {
                avisos.push(aviso_qualificador_view(nome, db));
                i += 1;
                continue;
            };
            if valor_identificador(&tokens[terceiro]).is_none()
                || proximo_token(tokens, terceiro + 1, tokens.len()).is_some_and(|j| eh_op(&tokens[j], "."))
            {
                avisos.push(aviso_qualificador_view(nome, db));
                i += 1;
                continue;
            }
            ranges.push((tokens[i].pos, tokens[dot].pos + tokens[dot].text.len()));
            i = dot + 1;
            continue;
        }
        if posicoes.get(i).copied().unwrap_or(false) {
            ranges.push((tokens[i].pos, tokens[dot].pos + tokens[dot].text.len()));
        } else {
            avisos.push(aviso_qualificador_view(nome, db));
        }
        i += 1;
    }
}

fn limpar_definicao(db: &str, tipo: TipoCodigo, nome: &str, definicao: &str) -> (String, bool, Vec<AvisoLeitura>) {
    let tokens = lex(definicao);
    let (mut ranges, removeu_definer) = remover_definer(definicao, &tokens);
    let mut avisos = Vec::new();
    let palavra = match tipo {
        TipoCodigo::View => "VIEW",
        TipoCodigo::Procedure => "PROCEDURE",
        TipoCodigo::Function => "FUNCTION",
    };
    let Some(kw) = tokens.iter().position(|t| eh_palavra_token(t, palavra)) else {
        avisos.push(AvisoLeitura::new(
            format!(
                "Não foi possível identificar o cabeçalho da {} `{nome}`: definição mantida como está.",
                nome_tipo(tipo)
            ),
            Efeito::Nada,
        ));
        return (aplicar_remocoes(definicao, ranges), removeu_definer, avisos);
    };
    let Some(primeiro) = proximo_token(&tokens, kw + 1, tokens.len()) else {
        avisos.push(AvisoLeitura::new(
            format!(
                "Não foi possível identificar o nome da {} `{nome}`: definição mantida como está.",
                nome_tipo(tipo)
            ),
            Efeito::Nada,
        ));
        return (aplicar_remocoes(definicao, ranges), removeu_definer, avisos);
    };
    let mut nome_idx = primeiro;
    if let Some(valor) = valor_identificador(&tokens[primeiro])
        && let Some(dot) = proximo_token(&tokens, primeiro + 1, tokens.len())
        && eh_op(&tokens[dot], ".")
    {
        if let Some(segundo) = proximo_token(&tokens, dot + 1, tokens.len())
            && valor_identificador(&tokens[segundo]).is_some()
        {
            if valor == db {
                ranges.push((tokens[primeiro].pos, tokens[dot].pos + tokens[dot].text.len()));
            }
            nome_idx = segundo;
        } else if valor == db {
            avisos.push(AvisoLeitura::new(
                format!(
                    "Na definição da {} `{nome}`, o qualificador `{db}.` do cabeçalho estava ambíguo e foi mantido.",
                    nome_tipo(tipo)
                ),
                Efeito::Nada,
            ));
        }
    }
    if tipo == TipoCodigo::View {
        let posicoes = posicoes_de_tabela(&tokens);
        remover_qualificador_da_view(db, nome, &tokens, nome_idx + 1, &posicoes, &mut ranges, &mut avisos);
    } else {
        let cita = (nome_idx + 1..tokens.len()).any(|i| {
            tokens[i].kind != TokenKind::Comment
                && valor_identificador(&tokens[i]).as_deref() == Some(db)
                && proximo_token(&tokens, i + 1, tokens.len()).is_some_and(|j| eh_op(&tokens[j], "."))
        });
        if cita {
            avisos.push(AvisoLeitura::new(
                format!(
                    "A definição da {} `{nome}` cita o banco `{db}` no corpo; o corpo foi mantido como está.",
                    nome_tipo(tipo)
                ),
                Efeito::Nada,
            ));
        }
    }
    (aplicar_remocoes(definicao, ranges), removeu_definer, avisos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabela(schema: &str, nome: &str, tipo: &str) -> TabelaBruta {
        TabelaBruta {
            schema: schema.into(),
            nome: nome.into(),
            tipo: tipo.into(),
            engine: "InnoDB".into(),
            collation: "utf8mb4_general_ci".into(),
            comentario: String::new(),
        }
    }

    fn coluna(schema: &str, tabela: &str, nome: &str) -> ColunaBruta {
        ColunaBruta {
            schema: schema.into(),
            tabela: tabela.into(),
            nome: nome.into(),
            tipo: "int".into(),
            nulo: true,
            padrao: None,
            extra: String::new(),
            comentario: String::new(),
            collation: None,
            geracao: None,
            binario_literal: false,
        }
    }

    fn indice(schema: &str, tabela: &str, nome: &str, coluna: &str, seq: u64) -> IndiceBruto {
        IndiceBruto {
            schema: schema.into(),
            tabela: tabela.into(),
            nome: nome.into(),
            unico: false,
            seq,
            coluna: Some(coluna.into()),
            collation: Some("A".into()),
            prefixo: None,
            tipo: "BTREE".into(),
            expressao: None,
            invisivel: false,
            ignorado: false,
        }
    }

    fn chave(schema: &str, tabela: &str, nome: &str, coluna: &str, ordem: u64) -> FkBruta {
        FkBruta {
            schema: schema.into(),
            tabela: tabela.into(),
            nome: nome.into(),
            coluna: coluna.into(),
            ordem,
            ref_schema: Some(schema.into()),
            ref_tabela: Some("pai".into()),
            ref_coluna: Some(coluna.into()),
            on_delete: "RESTRICT".into(),
            on_update: "RESTRICT".into(),
        }
    }

    #[test]
    fn capacidades_por_versao_e_sabor() {
        let c =
            |flavor: &str, version: &str| capacidades(&ServerInfo { flavor: flavor.into(), version: version.into() });
        assert_eq!(
            c("MySQL", "5.7.44"),
            Capacidades { generation_expression: true, expression: false, is_visible: false, ignored: false }
        );
        assert_eq!(
            c("MySQL", "8.0.12"),
            Capacidades { generation_expression: true, expression: false, is_visible: true, ignored: false }
        );
        assert_eq!(
            c("MySQL", "8.0.13"),
            Capacidades { generation_expression: true, expression: true, is_visible: true, ignored: false }
        );
        assert_eq!(
            c("MySQL", "8.4.0"),
            Capacidades { generation_expression: true, expression: true, is_visible: true, ignored: false }
        );
        assert_eq!(
            c("MariaDB", "10.11.6"),
            Capacidades { generation_expression: true, expression: false, is_visible: false, ignored: true }
        );
        assert_eq!(
            c("MariaDB", "11.4.2"),
            Capacidades { generation_expression: true, expression: false, is_visible: false, ignored: true }
        );
        assert_eq!(
            c("MariaDB", "10.5.9"),
            Capacidades { generation_expression: true, expression: false, is_visible: false, ignored: false }
        );
        assert!(!c("MariaDB", "10.1.0").generation_expression);
    }

    #[test]
    fn monta_banco_a_partir_de_linhas_falsas() {
        let tabelas = vec![
            TabelaBruta {
                collation: "utf8mb4_0900_ai_ci".into(),
                comentario: "d'água \\ fim".into(),
                ..tabela("app", "clientes", "BASE TABLE")
            },
            tabela("app", "v_clientes", "VIEW"),
            tabela("app", "v_sistema", "SYSTEM VIEW"),
            tabela("app", "temporaria", "TEMPORARY"),
            tabela("app", "sequencia", "SEQUENCE"),
            tabela("mysql", "user", "BASE TABLE"),
            tabela("outro", "ignorada", "BASE TABLE"),
        ];

        let mut c_id = coluna("app", "clientes", "id");
        c_id.tipo = "int(11)".into();
        c_id.nulo = false;
        c_id.extra = "auto_increment".into();
        c_id.padrao = None;
        let mut c_nome = coluna("app", "clientes", "nome");
        c_nome.tipo = "varchar(80)".into();
        c_nome.padrao = Some("'abc'".into());
        c_nome.comentario = "nome d'água \\ fim".into();
        c_nome.collation = Some("utf8mb4_general_ci".into());
        let mut c_gerada = coluna("app", "clientes", "dobro");
        c_gerada.tipo = "int(11)".into();
        c_gerada.extra = "STORED GENERATED".into();
        c_gerada.geracao = Some("(`id` * 2)".into());
        let mut c_sem_expr = coluna("app", "clientes", "falta");
        c_sem_expr.extra = "VIRTUAL GENERATED".into();
        c_sem_expr.geracao = None;
        let mut c_vista = coluna("app", "v_clientes", "id");
        c_vista.tipo = "int".into();
        let colunas = vec![c_id, c_nome, c_gerada, c_sem_expr, c_vista, coluna("outro", "clientes", "x")];

        let mut ix_primary = indice("app", "clientes", "PRIMARY", "id", 1);
        ix_primary.unico = true;
        let ix_comp = indice("app", "clientes", "ix_nome", "nome", 2);
        let mut ix_comp1 = indice("app", "clientes", "ix_nome", "nome", 1);
        ix_comp1.collation = Some("D".into());
        ix_comp1.prefixo = Some(10);
        let mut ix_expr = indice("app", "clientes", "ix_expr", "", 1);
        ix_expr.coluna = None;
        ix_expr.expressao = Some("(lower(`nome`))".into());
        let mut ix_inv = indice("app", "clientes", "ix_inv", "id", 1);
        ix_inv.invisivel = true;
        let mut ix_ig = indice("app", "clientes", "ix_ig", "id", 1);
        ix_ig.ignorado = true;
        let mut ix_spatial = indice("app", "clientes", "ix_sp", "id", 1);
        ix_spatial.tipo = "RTREE".into();
        ix_spatial.prefixo = Some(32);
        let indices = vec![ix_comp1, ix_comp, ix_primary, ix_expr, ix_inv, ix_ig, ix_spatial];

        let mut fk1 = chave("app", "clientes", "fk_pai", "pai_id", 1);
        fk1.ref_tabela = Some("pai".into());
        let mut fk1b = chave("app", "clientes", "fk_pai", "ano", 2);
        fk1b.ref_coluna = Some("ano".into());
        let mut fk_outro = chave("app", "clientes", "fk_outro", "x", 1);
        fk_outro.ref_schema = Some("outro".into());
        let chaves = vec![fk1b, fk_outro, fk1];
        let particoes = vec![
            ParticaoBruta { schema: "app".into(), tabela: "clientes".into() },
            ParticaoBruta { schema: "app".into(), tabela: "clientes".into() },
        ];
        let checks = vec![CheckBruto { schema: "app".into(), tabela: "clientes".into(), nome: "ck_id".into() }];
        let triggers = vec![TriggerBruto { schema: "app".into(), tabela: "clientes".into(), nome: "trg".into() }];
        let eventos = vec![EventoBruto { schema: "app".into(), nome: "ev".into() }];
        let definicoes = vec![
            DefinicaoBruta {
                tipo: TipoCodigo::View,
                nome: "v_clientes".into(),
                resultado: Ok("CREATE DEFINER=`root`@`localhost` SQL SECURITY DEFINER VIEW `app`.`v_clientes` AS \
                     select `app`.`clientes`.`id` AS `id`, 'app.clientes' AS `texto` from `app`.`clientes`"
                    .into()),
            },
            DefinicaoBruta { tipo: TipoCodigo::Procedure, nome: "p".into(), resultado: Err(MotivoFalha::SemPermissao) },
            DefinicaoBruta { tipo: TipoCodigo::Function, nome: "f".into(), resultado: Err(MotivoFalha::Sumiu) },
        ];
        let dados = DadosDoBanco {
            tabelas,
            colunas,
            indices,
            chaves,
            particoes,
            checks,
            triggers,
            eventos,
            definicoes,
            expressoes: HashMap::new(),
            padroes_binarios: PadroesBinarios::new(),
        };

        let leitura = montar_banco("app", true, dados);
        assert_eq!(leitura.banco.tabelas.len(), 1);
        let t = &leitura.banco.tabelas[0];
        assert_eq!((t.nome.as_str(), t.engine.as_str()), ("clientes", "InnoDB"));
        assert_eq!((t.charset.as_str(), t.collation.as_str()), ("utf8mb4", "utf8mb4_0900_ai_ci"));
        assert_eq!(t.comentario, "d'água \\ fim");
        assert_eq!(t.colunas.len(), 4);
        assert_eq!(t.colunas[0].nome, "id");
        assert!(!t.colunas[0].nulo);
        assert_eq!(t.colunas[0].extra, "auto_increment");
        assert!(t.colunas[0].padrao.is_none());
        assert_eq!(t.colunas[1].padrao, Some(Padrao::Texto("abc".into())));
        assert_eq!(t.colunas[1].collation.as_deref(), Some("utf8mb4_general_ci"));
        assert_eq!(t.colunas[2].gerada, Some(ColunaGerada { expressao: "(`id` * 2)".into(), armazenada: true }));
        assert!(t.colunas[3].gerada.is_none());

        // índices: o composto mantém a ordem por seq e o prefixo/desc; expressão e invisível saem
        assert_eq!(t.indices.len(), 3);
        assert_eq!(t.indices[0].nome, "ix_nome");
        assert_eq!(t.indices[0].colunas.len(), 2);
        assert_eq!(t.indices[0].colunas[0].nome, "nome");
        assert_eq!(t.indices[0].colunas[0].prefixo, Some(10));
        assert!(t.indices[0].colunas[0].desc);
        assert_eq!(t.indices[0].colunas[1].nome, "nome");
        assert!(t.indices[1].unico);
        assert_eq!(t.indices[1].nome, "PRIMARY");
        assert_eq!(t.indices[2].tipo, "SPATIAL");
        assert_eq!(t.indices[2].colunas[0].prefixo, None);
        for nome in ["ix_expr", "ix_inv", "ix_ig"] {
            assert!(t.indices_nao_comparados.iter().any(|n| n == nome), "{nome} em {:?}", t.indices_nao_comparados);
        }

        assert_eq!(t.chaves_estrangeiras.len(), 1);
        let fk = &t.chaves_estrangeiras[0];
        assert_eq!((fk.nome.as_str(), fk.tabela_ref.as_str()), ("fk_pai", "pai"));
        assert_eq!(fk.colunas, ["pai_id", "ano"]);
        assert_eq!(fk.colunas_ref, ["pai_id", "ano"]);
        assert_eq!((fk.on_delete.as_str(), fk.on_update.as_str()), ("RESTRICT", "RESTRICT"));

        assert_eq!(leitura.banco.codigo.len(), 1);
        let cod = &leitura.banco.codigo[0];
        assert_eq!(cod.tipo, TipoCodigo::View);
        assert_eq!(cod.nome, "v_clientes");
        assert!(!cod.definicao.contains("DEFINER=`root`"));
        assert!(cod.definicao.contains("SQL SECURITY DEFINER"));
        assert!(cod.definicao.contains("VIEW `v_clientes`"));
        assert!(cod.definicao.contains("`clientes`.`id`"));
        assert!(cod.definicao.contains("'app.clientes'"));

        let avisos: Vec<&str> = leitura.avisos.iter().map(|a| a.texto.as_str()).collect();
        let avisos = avisos.join("\n");
        for trecho in [
            "sequencia",
            "falta",
            "ix_expr",
            "ix_inv",
            "ix_ig",
            "IGNORED",
            "fk_outro",
            "partição",
            "ck_id",
            "trg",
            "ev",
            "v_clientes",
            "DEFINER",
            "Sem permissão",
            "p`",
            "f`",
        ] {
            assert!(avisos.contains(trecho), "faltou {trecho:?} em:\n{avisos}");
        }
        assert_eq!(leitura.avisos.iter().filter(|a| a.texto.contains("partição")).count(), 1);
        // o efeito é o que quem escreveu o aviso disse, não o que o texto parece dizer
        let efeito = |trecho: &str| {
            leitura.avisos.iter().find(|a| a.texto.contains(trecho)).map(|a| a.efeito.clone()).expect(trecho)
        };
        assert_eq!(efeito("sequencia"), Efeito::Fora(Alvo::Ambos("sequencia".into())));
        assert_eq!(efeito("falta"), Efeito::Fora(Alvo::Tabela("clientes".into())));
        assert_eq!(efeito("ix_expr"), Efeito::Fora(Alvo::Indice { tabela: "clientes".into(), nome: "ix_expr".into() }));
        assert_eq!(
            efeito("fk_outro"),
            Efeito::Fora(Alvo::ChaveEstrangeira { tabela: "clientes".into(), nome: "fk_outro".into() })
        );
        assert_eq!(efeito("partição"), Efeito::Nada);
        assert_eq!(efeito("ck_id"), Efeito::Nada);
        assert_eq!(efeito("trg"), Efeito::Nada);
        assert_eq!(efeito("usava DEFINER"), Efeito::Nada);
        assert_eq!(
            efeito("Sem permissão"),
            Efeito::Fora(Alvo::Codigo { tipo: TipoCodigo::Procedure, nome: "p".into() })
        );
        assert_eq!(efeito("sumiu"), Efeito::Fora(Alvo::Codigo { tipo: TipoCodigo::Function, nome: "f".into() }));
        assert!(!avisos.contains("v_sistema") && !avisos.contains("temporaria"));
    }

    #[test]
    fn definicao_tira_qualificador_e_definer_so_fora_de_texto_e_comentario() {
        let def = "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`localhost` SQL SECURITY DEFINER \
                   VIEW `app`.`v` AS select `app`.`t`.`id` AS `id`, 'app.t' AS `texto` \
                   /* `app`.`t` */ from `app`.`t` join `outro`.`u` on `outro`.`u`.`id` = `app`.`t`.`id`";
        let (limpa, removeu, avisos) = limpar_definicao("app", TipoCodigo::View, "v", def);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(removeu);
        assert!(!limpa.contains("DEFINER=`root`"), "{limpa}");
        assert!(limpa.contains("SQL SECURITY DEFINER"), "{limpa}");
        assert!(limpa.contains("VIEW `v`"), "{limpa}");
        assert!(limpa.contains("`t`.`id`"), "{limpa}");
        assert!(limpa.contains("'app.t'"), "{limpa}");
        assert!(limpa.contains("/* `app`.`t` */"), "{limpa}");
        assert!(limpa.contains("`outro`.`u`"), "{limpa}");
        assert!(!limpa.contains("from `app`.`t`"), "{limpa}");
        assert!(!limpa.contains("select `app`"), "{limpa}");
    }

    #[test]
    fn definicao_nao_mexe_no_corpo_nem_em_sem_definer() {
        let proc = "CREATE DEFINER=CURRENT_USER PROCEDURE `p`() BEGIN \
                    UPDATE t SET definer = 1; SELECT '`app`.`t` DEFINER=root'; END";
        let (limpa, removeu, avisos) = limpar_definicao("app", TipoCodigo::Procedure, "p", proc);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(removeu);
        assert!(limpa.starts_with("CREATE PROCEDURE `p`()"), "{limpa}");
        assert!(limpa.contains("SET definer = 1"), "{limpa}");
        assert!(limpa.contains("'`app`.`t` DEFINER=root'"), "{limpa}");

        let sem = "CREATE VIEW `app`.`v` AS SELECT 1 -- DEFINER=x\n";
        let (limpa, removeu, avisos) = limpar_definicao("app", TipoCodigo::View, "v", sem);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(!removeu);
        assert_eq!(limpa, "CREATE VIEW `v` AS SELECT 1 -- DEFINER=x\n");

        let conta = "CREATE DEFINER = 'u'@'h' FUNCTION `f`() RETURNS INT DETERMINISTIC RETURN 1";
        let (limpa, removeu, avisos) = limpar_definicao("app", TipoCodigo::Function, "f", conta);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(removeu);
        assert_eq!(limpa, "CREATE FUNCTION `f`() RETURNS INT DETERMINISTIC RETURN 1");
    }

    #[test]
    fn qualificador_de_view_so_sai_quando_e_o_banco() {
        let def = "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`localhost` SQL SECURITY DEFINER VIEW `loja`.`v` AS \
                   select `loja`.`loja`.`id` AS `id`, `loja`.`t`.`loja` AS `col`, `loja`.`id` AS `alias` \
                   from `loja`.`loja` join `outro`.`u` on `outro`.`u`.`id` = `loja`.`t`.`id` \
                   , `loja`.`t` where `loja`.`loja`.`id` = `loja`.`id`";
        let (limpa, removeu, avisos) = limpar_definicao("loja", TipoCodigo::View, "v", def);
        assert!(removeu, "{limpa}");
        assert!(limpa.contains("VIEW `v`"), "{limpa}");
        assert!(limpa.contains("`loja`.`id` AS `id`"), "{limpa}");
        assert!(limpa.contains("`t`.`loja` AS `col`"), "{limpa}");
        assert!(limpa.contains("`loja`.`id` AS `alias`"), "{limpa}");
        assert!(limpa.contains("from `loja` join"), "{limpa}");
        assert!(limpa.contains("on `outro`.`u`.`id` = `t`.`id`"), "{limpa}");
        assert!(limpa.contains(", `t` where"), "{limpa}");
        assert!(!limpa.contains("`loja`.`loja`"), "{limpa}");
        assert!(!limpa.contains("from `loja`.`loja`"), "{limpa}");
        assert!(!limpa.contains(", `loja`.`t`"), "{limpa}");
        assert!(!avisos.is_empty(), "esperava aviso para os qualificadores ambíguos");
        assert!(avisos.iter().all(|a| a.texto.contains("v") && a.texto.contains("loja")), "{avisos:?}");

        let alias = "CREATE VIEW `loja`.`v_alias` AS select `loja`.`id` from `loja`.`t` as `loja`";
        let (limpa, _, avisos) = limpar_definicao("loja", TipoCodigo::View, "v_alias", alias);
        assert!(limpa.contains("select `loja`.`id` from `t` as `loja`"), "{limpa}");
        assert!(avisos.iter().any(|a| a.texto.contains("v_alias") && a.texto.contains("loja")), "{avisos:?}");
    }

    #[test]
    fn join_entre_parenteses_tira_qualificador_de_todas_as_tabelas() {
        let def = "CREATE VIEW `app`.`v` AS select `t`.`id` AS `id`, `u`.`valor` AS `valor` \
                   from (`app`.`t` join `app`.`u` on((`app`.`u`.`t_id` = `app`.`t`.`id`)))";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", def);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(limpa.contains("from (`t` join `u` on("), "{limpa}");
        assert!(!limpa.contains("`app`.`t`") && !limpa.contains("`app`.`u`"), "{limpa}");

        let aninhado = "CREATE VIEW `app`.`v` AS select 1 \
                        from ((`app`.`t` join `app`.`u` on((`app`.`u`.`t_id` = `app`.`t`.`id`))) \
                        left join `app`.`w` on((`app`.`w`.`id` = `app`.`t`.`id`)))";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", aninhado);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(limpa.contains("from ((`t` join `u` on("), "{limpa}");
        assert!(limpa.contains("left join `w` on("), "{limpa}");
        assert!(!limpa.contains("`app`."), "{limpa}");

        let virgula = "CREATE VIEW `app`.`v` AS select 1 from (`app`.`t`, `app`.`u`, `app`.`w`)";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", virgula);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(limpa.contains("from (`t`, `u`, `w`)"), "{limpa}");
    }

    #[test]
    fn join_com_subconsulta_union_straight_using_e_nome_do_banco() {
        let subconsulta = "CREATE VIEW `app`.`v` AS select `s`.`id` AS `id` \
                           from (select `app`.`t`.`id` AS `id` from `app`.`t` \
                           join `app`.`u` on((`app`.`u`.`t_id` = `app`.`t`.`id`))) `s` \
                           join `app`.`w` on((`app`.`w`.`id` = `s`.`id`))";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", subconsulta);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(limpa.contains("from (select `t`.`id` AS `id` from `t` join `u` on("), "{limpa}");
        assert!(limpa.contains(") `s` join `w` on("), "{limpa}");
        assert!(!limpa.contains("`app`."), "{limpa}");

        let union = "CREATE VIEW `app`.`v` AS select `t`.`id` AS `id` \
                     from (`app`.`t` join `app`.`u` on((`app`.`u`.`t_id` = `app`.`t`.`id`))) \
                     union all select `w`.`id` AS `id` from `app`.`w`";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", union);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(limpa.contains("from (`t` join `u` on("), "{limpa}");
        assert!(limpa.contains("union all select `w`.`id` AS `id` from `w`"), "{limpa}");
        assert!(!limpa.contains("`app`."), "{limpa}");

        let straight = "CREATE VIEW `app`.`v` AS select `t`.`id` AS `id` \
                        from (`app`.`t` straight_join `app`.`u` using (`id`)) \
                        join `app`.`w` using (`id`)";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", straight);
        assert!(avisos.is_empty(), "{avisos:?}");
        assert!(limpa.contains("from (`t` straight_join `u` using (`id`)) join `w` using (`id`)"), "{limpa}");
        assert!(!limpa.contains("`app`."), "{limpa}");

        let nome_igual = "CREATE VIEW `app`.`v` AS select `app`.`id` AS `id` \
                          from (`app`.`app` join `app`.`u` on((`app`.`u`.`app_id` = `app`.`app`.`id`)))";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", nome_igual);
        assert!(limpa.contains("from (`app` join `u` on((`u`.`app_id` = `app`.`id`)))"), "{limpa}");
        assert!(limpa.contains("select `app`.`id` AS `id`"), "{limpa}");
        assert!(!limpa.contains("`app`.`app`"), "{limpa}");
        assert!(avisos.iter().any(|a| a.texto.contains("v") && a.texto.contains("app")), "{avisos:?}");
    }

    #[test]
    fn parenteses_de_funcao_continuam_sem_posicao_de_tabela() {
        let def = "CREATE VIEW `app`.`v` AS select 1 \
                   from (`app`.`t` join `app`.`u` on((coalesce(`app`.`flag`, 0) = `app`.`u`.`flag`)))";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", def);
        assert!(limpa.contains("from (`t` join `u` on((coalesce(`app`.`flag`, 0) = `u`.`flag`)))"), "{limpa}");
        assert!(avisos.iter().any(|a| a.texto.contains("v") && a.texto.contains("app")), "{avisos:?}");

        let alias = "CREATE VIEW `app`.`v` AS select `app`.`id` from (select `app`.`id` from `app`.`t`) `app`";
        let (limpa, _, avisos) = limpar_definicao("app", TipoCodigo::View, "v", alias);
        assert!(limpa.contains("from (select `app`.`id` from `t`) `app`"), "{limpa}");
        assert!(limpa.contains("select `app`.`id`"), "{limpa}");
        assert!(avisos.iter().any(|a| a.texto.contains("app")), "{avisos:?}");
    }

    #[test]
    fn rotina_mantem_corpo_e_tira_so_qualificador_do_cabecalho() {
        let proc = "CREATE DEFINER=`root`@`localhost` PROCEDURE `loja`.`p`(IN `loja` INT) BEGIN \
                    UPDATE `loja` SET `loja` = `loja` + 1 WHERE `loja`.`id` = `loja`; END";
        let (limpa, removeu, avisos) = limpar_definicao("loja", TipoCodigo::Procedure, "p", proc);
        assert!(removeu);
        assert_eq!(
            limpa,
            "CREATE PROCEDURE `p`(IN `loja` INT) BEGIN UPDATE `loja` SET `loja` = `loja` + 1 WHERE `loja`.`id` = `loja`; END"
        );
        assert_eq!(avisos.len(), 1, "{avisos:?}");
        assert!(avisos[0].texto.contains("p") && avisos[0].texto.contains("loja") && avisos[0].texto.contains("corpo"));

        let exato = "CREATE PROCEDURE `loja`.`p2`() BEGIN UPDATE loja SET x=1 WHERE loja.id = id; END";
        let (limpa, _, avisos) = limpar_definicao("loja", TipoCodigo::Procedure, "p2", exato);
        assert_eq!(limpa, "CREATE PROCEDURE `p2`() BEGIN UPDATE loja SET x=1 WHERE loja.id = id; END");
        assert!(avisos.iter().any(|a| a.texto.contains("p2")), "{avisos:?}");

        let func = "CREATE FUNCTION `loja`.`f`(`loja` INT) RETURNS INT DETERMINISTIC RETURN `loja` + 1";
        let (limpa, removeu, avisos) = limpar_definicao("loja", TipoCodigo::Function, "f", func);
        assert!(!removeu);
        assert_eq!(limpa, "CREATE FUNCTION `f`(`loja` INT) RETURNS INT DETERMINISTIC RETURN `loja` + 1");
        assert!(avisos.is_empty(), "{avisos:?}");
    }

    #[test]
    fn show_create_table_extrai_expressoes_e_desfaz_escape_do_mysql() {
        let create = "CREATE TABLE `t` (\n\
                      `a` varchar(20) DEFAULT NULL,\n\
                      `g` varchar(80) GENERATED ALWAYS AS (concat(`a`,_utf8mb4'x\\\\y')) VIRTUAL,\n\
                      `d` varchar(80) DEFAULT (concat(_utf8mb4'it\\'s',_utf8mb4'b')),\n\
                      `ts` timestamp NULL DEFAULT CURRENT_TIMESTAMP,\n\
                      PRIMARY KEY (`a`)\n\
                      ) ENGINE=InnoDB";
        let exp = extrair_expressoes_show_create(create).expect("parse");
        assert_eq!(exp["g"].gerada.as_deref(), Some(r"concat(`a`,_utf8mb4'x\\y')"));
        assert_eq!(exp["d"].padrao.as_deref(), Some(r"concat(_utf8mb4'it\'s',_utf8mb4'b')"));
        assert_eq!(exp["ts"].padrao.as_deref(), Some("CURRENT_TIMESTAMP"));
        assert_eq!(exp["a"], ExpressoesColuna::default());
        assert!(extrair_expressoes_show_create("CREATE TABLE `t` (`g` int GENERATED ALWAYS AS (a + )").is_none());

        assert_eq!(
            desfazer_escape_mysql(r"concat(_latin1\'it\\\'s\',_latin1\'b\')"),
            r"concat(_latin1'it\'s',_latin1'b')"
        );
        assert_eq!(desfazer_escape_mysql(r"concat(`a`,_latin1\'x\\\\y\')"), r"concat(`a`,_latin1'x\\y')");
    }

    #[test]
    fn montar_banco_usa_show_create_e_cai_no_escape_sem_mariadb() {
        let mut g = coluna("app", "t", "g");
        g.tipo = "varchar(80)".into();
        g.extra = "VIRTUAL GENERATED".into();
        g.geracao = Some(r"concat(_latin1\'x\')".into());
        let mut d = coluna("app", "t", "d");
        d.tipo = "varchar(80)".into();
        d.extra = "DEFAULT_GENERATED".into();
        d.padrao = Some(r"concat(_latin1\'it\\\'s\',_latin1\'b\')".into());
        let mut m = coluna("app", "t", "m");
        m.tipo = "varchar(80)".into();
        m.extra = "VIRTUAL GENERATED".into();
        m.geracao = Some(r"concat(_latin1\'y\')".into());
        let tabelas = vec![tabela("app", "t", "BASE TABLE")];
        let mut exp = ExpressoesTabela::new();
        exp.insert("g".into(), ExpressoesColuna { gerada: Some(r"concat(_utf8mb4'x')".into()), ..Default::default() });
        exp.insert(
            "d".into(),
            ExpressoesColuna {
                gerada: None,
                padrao: Some(r"concat(_utf8mb4'it\'s',_utf8mb4'b')".into()),
                ..Default::default()
            },
        );
        let mut expressoes = HashMap::new();
        expressoes.insert("t".into(), Some(exp));
        let dados = DadosDoBanco { tabelas, colunas: vec![g.clone(), d, m], expressoes, ..Default::default() };
        let leitura = montar_banco("app", false, dados);
        let t = &leitura.banco.tabelas[0];
        assert_eq!(t.colunas[0].gerada.as_ref().map(|g| g.expressao.as_str()), Some(r"concat(_utf8mb4'x')"));
        assert_eq!(t.colunas[1].padrao, Some(Padrao::Expressao(r"concat(_utf8mb4'it\'s',_utf8mb4'b')".into())));
        assert_eq!(t.colunas[2].gerada.as_ref().map(|g| g.expressao.as_str()), Some(r"concat(_latin1'y')"));
        assert!(
            leitura.avisos.iter().any(|a| a.texto.contains("m") && a.texto.contains("SHOW CREATE TABLE")),
            "{:?}",
            leitura.avisos
        );

        // MariaDB tem outro formato: não desfaz o escape nem usa o SHOW CREATE.
        let dados =
            DadosDoBanco { tabelas: vec![tabela("app", "t", "BASE TABLE")], colunas: vec![g], ..Default::default() };
        let leitura = montar_banco("app", true, dados);
        assert_eq!(
            leitura.banco.tabelas[0].colunas[0].gerada.as_ref().map(|g| g.expressao.as_str()),
            Some(r"concat(_latin1\'x\')")
        );
    }

    #[test]
    fn banco_de_sistema_e_erro_claro() {
        assert!(erro_banco_de_sistema("mysql").to_string().contains("`mysql`"));
        assert!(erro_banco_de_sistema("mysql").to_string().contains("sistema"));
    }

    #[test]
    fn erros_do_show_create_viram_motivo() {
        let err = |code: u16| {
            DbError::from(mysql::Error::MySqlError(mysql::MySqlError {
                state: "42000".into(),
                code,
                message: "erro".into(),
            }))
        };
        assert_eq!(motivo_do_erro(&err(1142)), Some(MotivoFalha::SemPermissao));
        assert_eq!(motivo_do_erro(&err(1370)), Some(MotivoFalha::SemPermissao));
        assert_eq!(motivo_do_erro(&err(1305)), Some(MotivoFalha::Sumiu));
        assert_eq!(motivo_do_erro(&err(1356)), Some(MotivoFalha::Ilegivel));
        assert_eq!(motivo_do_erro(&err(1064)), None);
    }

    #[test]
    fn charset_vem_da_collation_e_tipo_rtree_vira_spatial() {
        assert_eq!(charset_de_collation("utf8mb4_0900_ai_ci"), "utf8mb4");
        assert_eq!(charset_de_collation("latin1_swedish_ci"), "latin1");
        assert_eq!(charset_de_collation("binary"), "binary");
        assert_eq!(charset_de_collation(""), "");
        assert_eq!(normalizar_tipo_indice("rtree"), "SPATIAL");
        assert_eq!(normalizar_tipo_indice("btree"), "BTREE");
    }

    #[test]
    fn view_com_qualificador_ambiguo_nos_dois_lados_mostra_a_diferenca_real() {
        let lido = |definicao: &str| {
            montar_banco(
                "app",
                false,
                DadosDoBanco {
                    tabelas: vec![tabela("app", "v", "VIEW")],
                    definicoes: vec![DefinicaoBruta {
                        tipo: TipoCodigo::View,
                        nome: "v".into(),
                        resultado: Ok(definicao.into()),
                    }],
                    ..Default::default()
                },
            )
        };
        // `app.id` no SELECT é ambíguo: fica como está e avisa; a view não sai da comparação
        let origem = lido("CREATE VIEW `app`.`v` AS select `app`.`id` AS `id` from `app`.`t`");
        let destino = lido("CREATE VIEW `app`.`v` AS select `app`.`id` AS `id`, 1 AS `x` from `app`.`t`");
        assert!(origem.avisos.iter().all(|a| a.efeito == Efeito::Nada), "{:?}", origem.avisos);
        let c = mygui_core::schema_compare::comparar(origem.banco, &origem.avisos, destino.banco, &destino.avisos);
        assert!(
            c.dif
                .codigo
                .iter()
                .any(|d| matches!(d, mygui_core::schema_diff::Delta::Alterado { antes, .. } if antes.nome == "v")),
            "{:?}",
            c.dif
        );
        assert!(c.script.contains("`v`"), "{}", c.script);
        assert!(!c.incompleta());
    }

    #[test]
    fn aviso_de_escape_nao_esconde_remocao_de_tabela() {
        let escape = |tabelas: Vec<&str>, com_gerada: bool| {
            let mut colunas = Vec::new();
            if com_gerada {
                let mut g = coluna("app", "a", "g");
                g.tipo = "varchar(80)".into();
                g.extra = "VIRTUAL GENERATED".into();
                g.geracao = Some(r"concat(_latin1\'x\')".into());
                colunas.push(g);
            }
            montar_banco(
                "app",
                false,
                DadosDoBanco {
                    tabelas: tabelas.into_iter().map(|t| tabela("app", t, "BASE TABLE")).collect(),
                    colunas,
                    ..Default::default()
                },
            )
        };
        // a origem tem o escape desfeito (aviso que não tira nada); o destino tem uma tabela a mais
        let origem = escape(vec!["a"], true);
        let destino = escape(vec!["a", "sumiu"], false);
        assert!(
            origem.avisos.iter().any(|a| a.efeito == Efeito::Nada && a.texto.contains("escape")),
            "{:?}",
            origem.avisos
        );
        let c = mygui_core::schema_compare::comparar(origem.banco, &origem.avisos, destino.banco, &destino.avisos);
        assert!(!c.sem_removidos, "{:?}", c.avisos);
        assert!(
            c.dif
                .tabelas
                .iter()
                .any(|d| matches!(d, mygui_core::schema_diff::Delta::Removido { item, .. } if item.nome == "sumiu")),
            "{:?}",
            c.dif
        );
        assert!(c.script.contains("DROP TABLE `sumiu`"), "{}", c.script);
    }

    #[test]
    fn padrao_binario_vem_do_literal_do_show_create() {
        // hex de quantidade par é o literal, em maiúsculas; `00` não é cortado
        assert_eq!(padrao_binario_show_create("0x0A41", true), Some(Padrao::Expressao("0x0A41".into())));
        assert_eq!(padrao_binario_show_create("0x0a41", true), Some(Padrao::Expressao("0x0A41".into())));
        assert_eq!(padrao_binario_show_create("0x00", true), Some(Padrao::Expressao("0x00".into())));
        assert_eq!(padrao_binario_show_create("0xFF00FE", true), Some(Padrao::Expressao("0xFF00FE".into())));
        // texto: `''` é texto vazio; o que tem bytes vira hex (`'ab'` são 6162, e `'0x0A'` é o texto)
        assert_eq!(padrao_binario_show_create("''", true), Some(Padrao::Texto(String::new())));
        assert_eq!(padrao_binario_show_create("'ab'", true), Some(Padrao::Expressao("0x6162".into())));
        assert_eq!(padrao_binario_show_create("'\\0\\0'", true), Some(Padrao::Expressao("0x0000".into())));
        assert_eq!(padrao_binario_show_create("'\\n\\0'", true), Some(Padrao::Expressao("0x0A00".into())));
        assert_eq!(padrao_binario_show_create("'0x0A'", true), Some(Padrao::Expressao("0x30783041".into())));
        // `_binary` antes do texto é aceito
        assert_eq!(padrao_binario_show_create("_binary 'ab'", true), Some(Padrao::Expressao("0x6162".into())));
        assert_eq!(padrao_binario_show_create("_BINARY'ab'", true), Some(Padrao::Expressao("0x6162".into())));
    }

    #[test]
    fn padrao_binario_com_escapes_do_mysql_e_bytes_crus() {
        // texto da coluna `d` do SHOW CREATE: `\\`, `''`, `\r`, `\n`, `\0`, e o byte 1A e o tab crus
        let d = "'a\\\\''\\r\\n\\0\u{1A}\t\"z'";
        assert_eq!(padrao_binario_show_create(d, true), Some(Padrao::Expressao("0x615C270D0A001A09227A".into())));
        // os outros escapes que o `desfazer_escape_mysql` conhece: `\Z`, `\b`, `\t`, `\"` e `\'`
        assert_eq!(
            padrao_binario_show_create("'\\Z\\b\\t\\\"\\''", true),
            Some(Padrao::Expressao("0x1A08092227".into()))
        );
        // escape que o MySQL não conhece não se lê (o `\%` do LIKE, por exemplo, fica com a barra)
        assert_eq!(padrao_binario_show_create("'\\q'", true), None);
        assert_eq!(padrao_binario_show_create("'\\%'", true), None);
    }

    #[test]
    fn literal_binario_de_forma_invalida_nao_vira_padrao() {
        for ruim in [
            "0x0A4",
            "0x",
            "0X0A",
            "0xZZ",
            "X'0A'",
            "b'0'",
            "_utf8mb4'x'",
            "_binary",
            "_binary 0x0A4",
            "_binary /*x*/ 'ab'",
            "NULL",
            "5",
            "\"ab\"",
            "'abc",
            "'a''",
            "'a'b'",
            "'a\\'",
            "",
        ] {
            assert_eq!(padrao_binario_show_create(ruim, true), None, "{ruim}");
        }
    }

    #[test]
    fn barra_invertida_com_no_backslash_escapes_nao_se_le() {
        // com `NO_BACKSLASH_ESCAPES` a barra não escapa, então o texto com barra fica ambíguo
        assert_eq!(padrao_binario_show_create("'a\\\\b'", false), None);
        assert_eq!(padrao_binario_show_create("'a\\nb'", false), None);
        // sem barra, o mesmo vale nos dois modos
        assert_eq!(padrao_binario_show_create("'ab'", false), Some(Padrao::Expressao("0x6162".into())));
        assert_eq!(padrao_binario_show_create("0x5C", false), Some(Padrao::Expressao("0x5C".into())));
        assert_eq!(padrao_binario_show_create("''", false), Some(Padrao::Texto(String::new())));
    }

    #[test]
    fn literal_do_default_vem_do_lex_e_nao_do_texto() {
        // texto do SHOW CREATE do MySQL 8.4 (a coluna `d` tem o byte 1A e o tab crus)
        let create = "CREATE TABLE `t` (\n\
                      `a` varbinary(4) DEFAULT 0xFF00FE,\n\
                      `b` varbinary(8) NOT NULL DEFAULT 0xFF00FE,\n\
                      `c` binary(2) NOT NULL DEFAULT 'ab',\n\
                      `d` varbinary(20) NOT NULL DEFAULT 'a\\\\''\\r\\n\\0\u{1A}\t\"z',\n\
                      `e` binary(2) NOT NULL DEFAULT '\\0\\0',\n\
                      `f` varbinary(4) NOT NULL DEFAULT '',\n\
                      `g` varbinary(4) DEFAULT '\\n\\0',\n\
                      `default` binary(2) NOT NULL DEFAULT _binary 'ab',\n\
                      `h` binary(2) NOT NULL COMMENT 'DEFAULT ''x''',\n\
                      `i` int NOT NULL DEFAULT 5,\n\
                      PRIMARY KEY (`a`)\n\
                      ) ENGINE=InnoDB";
        let exp = extrair_expressoes_show_create(create).expect("parse");
        let padrao = |c: &str| {
            let literal = exp[c].literal.clone().expect("literal");
            padrao_binario_show_create(&literal, true)
        };
        assert_eq!(padrao("a"), Some(Padrao::Expressao("0xFF00FE".into())));
        assert_eq!(padrao("b"), Some(Padrao::Expressao("0xFF00FE".into())));
        assert_eq!(padrao("c"), Some(Padrao::Expressao("0x6162".into())));
        assert_eq!(padrao("d"), Some(Padrao::Expressao("0x615C270D0A001A09227A".into())));
        assert_eq!(padrao("e"), Some(Padrao::Expressao("0x0000".into())));
        assert_eq!(padrao("f"), Some(Padrao::Texto(String::new())));
        assert_eq!(padrao("g"), Some(Padrao::Expressao("0x0A00".into())));
        // coluna chamada `default`, com `_binary` antes do texto
        assert_eq!(padrao("default"), Some(Padrao::Expressao("0x6162".into())));
        // `DEFAULT 'x'` dentro de comentário não é padrão; número não é literal binário
        assert_eq!(exp["h"].literal, None);
        assert_eq!(exp["i"].literal.as_deref(), Some("5"));
        assert_eq!(padrao_binario_show_create("5", true), None);
    }

    #[test]
    fn padrao_binario_lido_entra_e_o_nao_lido_fica_sem_padrao() {
        let binaria =
            |nome: &str| ColunaBruta { tipo: "varbinary(4)".into(), binario_literal: true, ..coluna("app", "t", nome) };
        let mut padroes = PadroesBinarios::new();
        padroes.insert(("t".into(), "a".into()), Padrao::Expressao("0x0A41".into()));
        let dados = DadosDoBanco {
            tabelas: vec![tabela("app", "t", "BASE TABLE")],
            colunas: vec![binaria("a"), binaria("b")],
            padroes_binarios: padroes,
            ..Default::default()
        };
        let leitura = montar_banco("app", false, dados);
        let t = &leitura.banco.tabelas[0];
        assert_eq!(t.colunas[0].padrao, Some(Padrao::Expressao("0x0A41".into())));
        // sem entrada no mapa, o `information_schema` (que cortou o valor) não é usado
        assert_eq!(t.colunas[1].padrao, None);
    }

    #[test]
    fn padrao_binario_nao_lido_tira_a_tabela_na_comparacao_e_so_a_coluna_no_editor() {
        let nao_lidos = vec![("t".to_string(), "b".to_string())];
        // comparação: a tabela sai, com aviso; as sobras do editor não mudam
        let mut leitura = Leitura::default();
        let mut sobras: HashMap<String, Option<Vec<Sobra>>> = HashMap::new();
        sobras.insert("t".into(), Some(Vec::new()));
        padroes_nao_lidos(&nao_lidos, false, &mut leitura, &mut sobras);
        assert_eq!(leitura.avisos.len(), 1);
        assert_eq!(leitura.avisos[0].efeito, Efeito::Fora(Alvo::Tabela("t".into())));
        assert_eq!(sobras["t"], Some(Vec::new()));

        // editor: nenhum aviso (bloquearia a tabela inteira); a sobra bloqueia só a coluna
        let mut leitura = Leitura::default();
        padroes_nao_lidos(&nao_lidos, true, &mut leitura, &mut sobras);
        assert!(leitura.avisos.is_empty(), "{:?}", leitura.avisos);
        assert_eq!(
            sobras["t"],
            Some(vec![Sobra {
                item: Item::Coluna("b".into()),
                texto: "o padrão binário não pôde ser lido do servidor".into(),
            }])
        );

        // o bloqueio de fato: recriar a coluna não lida é recusado; a que se leu segue
        let bloqueia =
            |coluna: &str| mygui_core::table_edit::perdas(&[Item::Coluna(coluna.into())], sobras["t"].as_deref());
        assert_eq!(bloqueia("b").len(), 1, "{:?}", bloqueia("b"));
        assert!(bloqueia("a").is_empty(), "{:?}", bloqueia("a"));

        // sem `SHOW CREATE` lido a tabela não tem sobras (`None`): continua não garantida, sem virar `Some`
        let mut sem_create: HashMap<String, Option<Vec<Sobra>>> = HashMap::new();
        sem_create.insert("t".into(), None);
        padroes_nao_lidos(&nao_lidos, true, &mut leitura, &mut sem_create);
        assert_eq!(sem_create["t"], None);
    }

    #[test]
    fn padrao_binario_nao_lido_nao_vira_sql_na_comparacao() {
        // origem com `b` sem padrão lido: a tabela sai da comparação, e o destino vazio não ganha `t`
        let origem = || {
            let binaria = |nome: &str| ColunaBruta {
                tipo: "varbinary(4)".into(),
                binario_literal: true,
                ..coluna("app", "t", nome)
            };
            let padroes: PadroesBinarios =
                [(("t".to_string(), "a".to_string()), Padrao::Expressao("0x0A41".into()))].into_iter().collect();
            montar_banco(
                "app",
                false,
                DadosDoBanco {
                    tabelas: vec![tabela("app", "t", "BASE TABLE")],
                    colunas: vec![binaria("a"), binaria("b")],
                    padroes_binarios: padroes,
                    ..Default::default()
                },
            )
        };
        // controle: sem o desvio, a tabela iria para o script (o teste não passa por acidente)
        let controle = origem();
        let destino = montar_banco("app", false, DadosDoBanco::default());
        let c = mygui_core::schema_compare::comparar(controle.banco, &controle.avisos, destino.banco, &destino.avisos);
        assert!(c.script.contains("CREATE TABLE `t`"), "{}", c.script);

        let mut com_desvio = origem();
        padroes_nao_lidos(&[("t".into(), "b".into())], false, &mut com_desvio, &mut HashMap::new());
        let destino = montar_banco("app", false, DadosDoBanco::default());
        let c =
            mygui_core::schema_compare::comparar(com_desvio.banco, &com_desvio.avisos, destino.banco, &destino.avisos);
        assert!(!c.script.contains("`t`"), "{}", c.script);
        assert!(!c.script.contains("0x"), "{}", c.script);
    }

    #[test]
    fn texto_sem_perda_ida_e_volta_dos_256_bytes() {
        // cada byte sozinho e os 256 juntos, no literal como o servidor escreve (aspa e barra dobradas)
        let todos: Vec<u8> = (0..=255).collect();
        for bytes in std::iter::once(todos).chain((0..=255u8).map(|b| vec![b])) {
            let texto = texto_sem_perda(&bytes).expect("original sem caractere reservado");
            let literal = format!("'{}'", texto.replace('\\', "\\\\").replace('\'', "''"));
            assert_eq!(bytes_do_literal_show_create(&literal, true), Some(bytes.clone()), "{bytes:02X?}");
        }
    }

    #[test]
    fn literal_com_byte_invalido_no_meio_e_escapes_do_pipeline() {
        // `\n` e `\0` são escapes do MySQL; 0xFF e a UTF-8 truncada (E2 82) vêm crus, antes da aspa final
        let texto = texto_sem_perda(b"'a\\n\xFFb\\0\xE2\x82'").expect("legível");
        assert_eq!(bytes_do_literal_show_create(&texto, true), Some(vec![b'a', b'\n', 0xFF, b'b', 0, 0xE2, 0x82]));
    }

    #[test]
    fn texto_original_com_caractere_reservado_nao_se_le() {
        // o próprio texto usa o uso privado U+10FF41: ilegível, mesmo que todo seja UTF-8 válido
        assert_eq!(texto_sem_perda("a\u{10FF41}".as_bytes()), None);
        // e também misturado com byte que não é UTF-8
        let mut misturado = b"a\xFF".to_vec();
        misturado.extend_from_slice("\u{10FF41}".as_bytes());
        assert_eq!(texto_sem_perda(&misturado), None);
        // sem caractere reservado, UTF-8 válido sai igual
        assert_eq!(texto_sem_perda("pão 'x'".as_bytes()).as_deref(), Some("pão 'x'"));
    }

    #[test]
    fn padrao_binario_com_byte_invalido_ao_lado_de_0x0a41_le_as_duas() {
        // o caso do MariaDB (#35): `'\xFF\0\xFE'` cru no SHOW CREATE não pode derrubar a coluna `0x0A41`
        let create = texto_sem_perda(
            b"CREATE TABLE `t` (\n`a` varbinary(4) NULL DEFAULT 0x0A41,\n`b` varbinary(4) NULL DEFAULT '\xFF\0\xFE'\n) ENGINE=InnoDB",
        )
        .expect("legível");
        let exp = extrair_expressoes_show_create(&create).expect("parse");
        let padrao = |c: &str| padrao_binario_show_create(exp[c].literal.as_deref().expect("literal"), true);
        assert_eq!(padrao("a"), Some(Padrao::Expressao("0x0A41".into())));
        assert_eq!(padrao("b"), Some(Padrao::Expressao("0xFF00FE".into())));
    }

    #[test]
    fn expressao_com_byte_invalido_nao_se_le_e_a_coluna_vizinha_segue() {
        let create = texto_sem_perda(
            b"CREATE TABLE `t` (\n`a` varbinary(4) NULL DEFAULT 0x0A41,\n`g` int GENERATED ALWAYS AS (concat('\xFF')) VIRTUAL,\n`d` varbinary(4) NULL DEFAULT (concat('\xFE')),\n`ts` datetime NULL DEFAULT CURRENT_TIMESTAMP\n) ENGINE=InnoDB",
        )
        .expect("legível");
        let exp = extrair_expressoes_show_create(&create).expect("parse");
        // expressão gerada e `DEFAULT (...)` com caractere reservado: não lidas
        assert_eq!(exp["g"].gerada, None);
        assert_eq!(exp["d"].padrao, None);
        // a vizinha segue lida: o literal binário e o CURRENT_TIMESTAMP
        assert_eq!(exp["a"].literal.as_deref(), Some("0x0A41"));
        assert_eq!(exp["ts"].padrao.as_deref(), Some("CURRENT_TIMESTAMP"));
    }

    #[test]
    fn nome_de_coluna_com_byte_invalido_tira_as_expressoes_da_tabela() {
        // sem o nome não se sabe de que coluna é cada expressão: a tabela inteira fica sem expressões lidas
        let create = texto_sem_perda(
            b"CREATE TABLE `t` (\n`a` int NULL,\n`\xFF` varbinary(4) NULL DEFAULT 0x0A41\n) ENGINE=InnoDB",
        )
        .expect("legível");
        assert!(extrair_expressoes_show_create(&create).is_none());
    }

    #[test]
    fn definicao_com_byte_invalido_fora_do_literal_bloqueia_so_a_coluna_no_editor() {
        // `g` (gerada) e `d` (`DEFAULT (...)`) têm byte que não é UTF-8; `a` e `b` só no literal de `DEFAULT`
        let create = texto_sem_perda(
            b"CREATE TABLE `t` (\n`a` varbinary(4) NULL DEFAULT 0x0A41,\n`b` varbinary(4) NULL DEFAULT '\xFF',\n`g` int GENERATED ALWAYS AS (concat('\xFF')) VIRTUAL,\n`d` varbinary(4) NULL DEFAULT (concat('\xFE'))\n) ENGINE=InnoDB",
        )
        .expect("legível");
        let exp = extrair_expressoes_show_create(&create).expect("parse");
        assert!(exp["g"].ilegivel && exp["d"].ilegivel);
        assert!(!exp["a"].ilegivel && !exp["b"].ilegivel);
        let nao_lidos = vec![("t".to_string(), "g".to_string()), ("t".to_string(), "d".to_string())];
        // editor: as duas colunas ganham sobra, e `perdas` bloqueia só elas
        let mut leitura = Leitura::default();
        let mut sobras: HashMap<String, Option<Vec<Sobra>>> = HashMap::new();
        sobras.insert("t".into(), Some(Vec::new()));
        expressoes_nao_lidas(&nao_lidos, true, &mut leitura, &mut sobras);
        assert!(leitura.avisos.is_empty(), "{:?}", leitura.avisos);
        let bloqueia = |c: &str| mygui_core::table_edit::perdas(&[Item::Coluna(c.into())], sobras["t"].as_deref());
        assert_eq!(bloqueia("g").len(), 1, "{:?}", bloqueia("g"));
        assert_eq!(bloqueia("d").len(), 1, "{:?}", bloqueia("d"));
        assert!(bloqueia("a").is_empty(), "{:?}", bloqueia("a"));
        assert!(bloqueia("b").is_empty(), "{:?}", bloqueia("b"));
        // comparação: a tabela sai, com um aviso por coluna
        let mut leitura = Leitura::default();
        expressoes_nao_lidas(&nao_lidos, false, &mut leitura, &mut HashMap::new());
        assert_eq!(leitura.avisos.len(), 2, "{:?}", leitura.avisos);
        assert!(leitura.avisos.iter().all(|a| a.efeito == Efeito::Fora(Alvo::Tabela("t".into()))));
    }

    #[test]
    fn sobra_com_byte_invalido_mostra_escape_e_nome_com_byte_nao_se_le() {
        // comentário de índice com 0xFF cru: a sobra segue (bloqueia), e o texto mostra `\xFF`
        let create =
            texto_sem_perda(b"CREATE TABLE `t` (\n`a` int NULL,\nKEY `ix` (`a`) COMMENT 'x\xFF'\n) ENGINE=InnoDB")
                .expect("legível");
        let lista = sobras_lidas(&create).expect("legível");
        assert_eq!(lista, vec![Sobra { item: Item::Indice("ix".into()), texto: "COMMENT 'x\\xFF'".into() }]);
        // nome do índice com byte inválido: não se lê, então a tabela fica sem sobras garantidas
        let nome =
            texto_sem_perda(b"CREATE TABLE `t` (\n`a` int NULL,\nKEY `ix\xFF` (`a`) COMMENT 'x'\n) ENGINE=InnoDB")
                .expect("legível");
        assert_eq!(sobras_lidas(&nome), None);
    }
}
