//! Leitura do modelo de um banco para comparar schemas (#37): tabelas, colunas, índices, FKs,
//! views e rotinas, com avisos do que o modelo não representa.
//!
//! As consultas ao `information_schema` são uma por tipo para o banco inteiro; só as definições
//! de view e rotina pedem um `SHOW CREATE` por objeto. Nada é escrito no servidor.
use mygui_core::schema_diff::{
    Banco, ChaveEstrangeira, Codigo, Coluna, ColunaGerada, ColunaIndice, Indice, Padrao, Tabela, TipoCodigo,
};
use mysql::Conn;
use mysql::prelude::Queryable;

use crate::edit::ident;
use crate::objects::{ObjectKind, show_create_sql};
use crate::{DbError, DbResult, ServerInfo, Session};

/// Modelo de um banco e os avisos do que ficou de fora (sem permissão, outro banco ou recurso
/// que o modelo não representa).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Leitura {
    pub banco: Banco,
    pub avisos: Vec<String>,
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
}

fn capacidades(server: &ServerInfo) -> Capacidades {
    let n = server.numbers();
    if server.is_mariadb() {
        Capacidades { generation_expression: n >= [10, 2, 0], expression: false, is_visible: false }
    } else {
        Capacidades { generation_expression: n >= [5, 7, 6], expression: n >= [8, 0, 13], is_visible: n >= [8, 0, 0] }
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
}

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

impl Session {
    /// Lê um banco inteiro para o modelo de comparação (`mygui_core::schema_diff`). Só consulta;
    /// banco inexistente ou sem permissão é erro, não um banco vazio.
    pub fn ler_banco(&mut self, db: &str) -> DbResult<Leitura> {
        if db.is_empty() || db.contains('\0') {
            return Err(DbError::Edit("Nome de banco inválido.".into()));
        }
        let server = self.server_info()?;
        let mariadb = server.is_mariadb();
        let caps = capacidades(&server);
        let conn = self.conn()?;

        let existe: Option<String> = conn.exec_first(
            "SELECT schema_name FROM information_schema.schemata \
             WHERE schema_name = ? AND BINARY schema_name = ?",
            (db, db),
        )?;
        if existe.is_none() {
            return Err(erro_banco_indisponivel(db));
        }

        let rows: Vec<TabelaRow> = conn.exec(
            "SELECT table_schema, table_name, table_type, engine, table_collation, table_comment \
                 FROM information_schema.tables \
                 WHERE table_schema = ? AND BINARY table_schema = ? \
                 ORDER BY table_name, BINARY table_name",
            (db, db),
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
            confirmar_acesso_a_banco_vazio(conn, db)?;
        }

        let vistas: Vec<String> = tabelas
            .iter()
            .filter(|r| r.schema == db && !banco_de_sistema(&r.schema) && r.tipo.eq_ignore_ascii_case("VIEW"))
            .map(|r| r.nome.clone())
            .collect();

        let geracao = if caps.generation_expression { "`GENERATION_EXPRESSION`" } else { "NULL" };
        let sql = format!(
            "SELECT table_schema, table_name, column_name, column_type, is_nullable, column_default, \
                    extra, column_comment, collation_name, {geracao} \
             FROM information_schema.columns \
             WHERE table_schema = ? AND BINARY table_schema = ? \
             ORDER BY table_name, BINARY table_name, ordinal_position"
        );
        let rows: Vec<ColunaRow> = conn.exec(&sql, (db, db))?;
        let colunas: Vec<ColunaBruta> = rows
            .into_iter()
            .filter_map(|(schema, tabela, nome, tipo, is_nullable, padrao, extra, comentario, collation, geracao)| {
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
                })
            })
            .collect();

        let expressao = if caps.expression { "`EXPRESSION`" } else { "NULL" };
        let visivel = if caps.is_visible { "`IS_VISIBLE`" } else { "NULL" };
        let sql = format!(
            "SELECT table_schema, table_name, index_name, non_unique, seq_in_index, column_name, \
                    collation, sub_part, index_type, {expressao}, {visivel} \
             FROM information_schema.statistics \
             WHERE table_schema = ? AND BINARY table_schema = ? \
             ORDER BY table_name, BINARY table_name, index_name, BINARY index_name, seq_in_index"
        );
        let rows: Vec<IndiceRow> = conn.exec(&sql, (db, db))?;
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
                    is_visible,
                )| {
                    Some(IndiceBruto {
                        schema: schema?,
                        tabela: tabela?,
                        nome: nome?,
                        unico: non_unique.is_some_and(|n| n == 0),
                        seq: seq.unwrap_or(0).max(0) as u64,
                        coluna,
                        collation,
                        prefixo: sub_part.and_then(|p| u32::try_from(p).ok()).filter(|p| *p > 0),
                        tipo: index_type.unwrap_or_default(),
                        expressao,
                        invisivel: is_visible.is_some_and(|v| v.eq_ignore_ascii_case("NO")),
                    })
                },
            )
            .collect();

        let rows: Vec<FkRow> = conn.exec(
            "SELECT k.table_schema, k.table_name, k.constraint_name, k.column_name, k.ordinal_position, \
                    k.referenced_table_schema, k.referenced_table_name, k.referenced_column_name, \
                    r.delete_rule, r.update_rule \
             FROM information_schema.key_column_usage k \
             LEFT JOIN information_schema.referential_constraints r \
               ON r.constraint_schema = k.constraint_schema \
              AND r.constraint_name = k.constraint_name \
              AND r.table_name = k.table_name \
             WHERE k.table_schema = ? AND BINARY k.table_schema = ? AND k.referenced_table_name IS NOT NULL \
             ORDER BY k.table_name, BINARY k.table_name, k.constraint_name, BINARY k.constraint_name, \
                      k.ordinal_position",
            (db, db),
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

        let rows: Vec<ParRow> = conn.exec(
            "SELECT DISTINCT table_schema, table_name FROM information_schema.partitions \
             WHERE table_schema = ? AND BINARY table_schema = ? AND partition_name IS NOT NULL \
             ORDER BY table_name",
            (db, db),
        )?;
        let particoes: Vec<ParticaoBruta> = rows
            .into_iter()
            .filter_map(|(schema, tabela)| Some(ParticaoBruta { schema: schema?, tabela: tabela? }))
            .collect();

        let rows: Vec<TriplaRow> = conn.exec(
            "SELECT table_schema, table_name, constraint_name FROM information_schema.table_constraints \
             WHERE table_schema = ? AND BINARY table_schema = ? AND constraint_type = 'CHECK' \
             ORDER BY table_name, BINARY table_name, constraint_name, BINARY constraint_name",
            (db, db),
        )?;
        let checks: Vec<CheckBruto> = rows
            .into_iter()
            .filter_map(|(schema, tabela, nome)| Some(CheckBruto { schema: schema?, tabela: tabela?, nome: nome? }))
            .collect();

        let rows: Vec<TriplaRow> = conn.exec(
            "SELECT trigger_schema, event_object_table, trigger_name FROM information_schema.triggers \
             WHERE trigger_schema = ? AND BINARY trigger_schema = ? \
             ORDER BY event_object_table, BINARY event_object_table, trigger_name, BINARY trigger_name",
            (db, db),
        )?;
        let triggers: Vec<TriggerBruto> = rows
            .into_iter()
            .filter_map(|(schema, tabela, nome)| Some(TriggerBruto { schema: schema?, tabela: tabela?, nome: nome? }))
            .collect();

        let rows: Vec<ParRow> = conn.exec(
            "SELECT event_schema, event_name FROM information_schema.events \
             WHERE event_schema = ? AND BINARY event_schema = ? \
             ORDER BY event_name, BINARY event_name",
            (db, db),
        )?;
        let eventos: Vec<EventoBruto> =
            rows.into_iter().filter_map(|(schema, nome)| Some(EventoBruto { schema: schema?, nome: nome? })).collect();

        let mut definicoes = Vec::new();
        for nome in vistas {
            let resultado = ler_definicao(conn, db, TipoCodigo::View, &nome)?;
            definicoes.push(DefinicaoBruta { tipo: TipoCodigo::View, nome, resultado });
        }
        let rows: Vec<TriplaRow> = conn.exec(
            "SELECT routine_schema, routine_name, routine_type FROM information_schema.routines \
             WHERE routine_schema = ? AND BINARY routine_schema = ? \
               AND routine_type IN ('PROCEDURE', 'FUNCTION') \
             ORDER BY routine_name, BINARY routine_name, routine_type",
            (db, db),
        )?;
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
            let resultado = ler_definicao(conn, db, tipo, &nome)?;
            definicoes.push(DefinicaoBruta { tipo, nome, resultado });
        }

        let dados =
            DadosDoBanco { tabelas, colunas, indices, chaves, particoes, checks, triggers, eventos, definicoes };
        Ok(montar_banco(db, mariadb, dados))
    }
}

fn erro_banco_indisponivel(db: &str) -> DbError {
    DbError::Edit(format!("Banco `{db}` não existe ou o usuário não tem permissão para lê-lo."))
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
    let DadosDoBanco { tabelas, colunas, indices, chaves, particoes, checks, triggers, eventos, definicoes } = dados;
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
                chaves_estrangeiras: Vec::new(),
            });
        } else if row.tipo.eq_ignore_ascii_case("VIEW")
            || row.tipo.eq_ignore_ascii_case("SYSTEM VIEW")
            || row.tipo.eq_ignore_ascii_case("TEMPORARY")
        {
            // views entram em `codigo`; views de sistema e temporárias ficam de fora
        } else {
            avisos.push(format!("Objeto `{}` do tipo `{}` não é representado no modelo.", row.nome, row.tipo));
        }
    }

    for row in colunas {
        if row.schema != db || banco_de_sistema(&row.schema) {
            continue;
        }
        let (gerada, faltou_gerada) = gerada_da_linha(&row.extra, row.geracao.as_deref());
        if faltou_gerada {
            avisos.push(format!(
                "A expressão da coluna gerada `{}`.`{}` não pôde ser lida: atributo gerado ignorado.",
                row.tabela, row.nome
            ));
        }
        let Some(tabela) = banco.tabelas.iter_mut().find(|t| t.nome == row.tabela) else { continue };
        let padrao = Padrao::do_servidor(row.padrao.as_deref(), &row.extra, &row.tipo, mariadb);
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

fn gerada_da_linha(extra: &str, expressao: Option<&str>) -> (Option<ColunaGerada>, bool) {
    let tokens: Vec<&str> = extra.split_whitespace().collect();
    let eh_gerada = tokens.iter().any(|t| {
        t.eq_ignore_ascii_case("VIRTUAL") || t.eq_ignore_ascii_case("STORED") || t.eq_ignore_ascii_case("PERSISTENT")
    });
    if !eh_gerada {
        return (None, false);
    }
    let armazenada = tokens.iter().any(|t| t.eq_ignore_ascii_case("STORED") || t.eq_ignore_ascii_case("PERSISTENT"));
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

fn montar_indices(db: &str, banco: &mut Banco, indices: Vec<IndiceBruto>, avisos: &mut Vec<String>) {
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
        if expressao {
            avisos.push(format!(
                "O índice `{}` da tabela `{}` usa expressão, que não é representada no modelo: índice ignorado.",
                grupo.nome, grupo.tabela
            ));
        }
        if invisivel {
            avisos.push(format!(
                "O índice `{}` da tabela `{}` é invisível, que não é representado no modelo: índice ignorado.",
                grupo.nome, grupo.tabela
            ));
        }
        if expressao || invisivel {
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
                Some(ColunaIndice { nome, prefixo: r.prefixo, desc })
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

fn montar_chaves(db: &str, banco: &mut Banco, chaves: Vec<FkBruta>, avisos: &mut Vec<String>) {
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
            avisos.push(format!(
                "A chave estrangeira `{}` da tabela `{}` aponta para outro ({alvo}) e não é representada no modelo.",
                grupo.nome, grupo.tabela
            ));
            continue;
        }
        let Some(tabela_ref) = primeira.ref_tabela.clone() else {
            avisos.push(format!(
                "A chave estrangeira `{}` da tabela `{}` não tem tabela referenciada e foi ignorada.",
                grupo.nome, grupo.tabela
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
            avisos.push(format!(
                "A chave estrangeira `{}` da tabela `{}` tem metadados incompletos e foi ignorada.",
                grupo.nome, grupo.tabela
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
    avisos: &mut Vec<String>,
) {
    let mut particoes_vistas: Vec<String> = Vec::new();
    for p in particoes {
        if p.schema != db || banco_de_sistema(&p.schema) || particoes_vistas.contains(&p.tabela) {
            continue;
        }
        if banco.tabelas.iter().any(|t| t.nome == p.tabela) {
            particoes_vistas.push(p.tabela.clone());
            avisos.push(format!("A tabela `{}` tem partição, recurso que o modelo não representa.", p.tabela));
        }
    }
    for c in checks {
        if c.schema != db || banco_de_sistema(&c.schema) {
            continue;
        }
        if banco.tabelas.iter().any(|t| t.nome == c.tabela) {
            avisos
                .push(format!("A restrição CHECK `{}` da tabela `{}` não é representada no modelo.", c.nome, c.tabela));
        }
    }
    for t in triggers {
        if t.schema != db || banco_de_sistema(&t.schema) {
            continue;
        }
        if banco.tabelas.iter().any(|tab| tab.nome == t.tabela) {
            avisos.push(format!("O trigger `{}` da tabela `{}` não é representado no modelo.", t.nome, t.tabela));
        }
    }
    for e in eventos {
        if e.schema != db || banco_de_sistema(&e.schema) {
            continue;
        }
        avisos.push(format!("O event `{}` não é representado no modelo.", e.nome));
    }
}

fn montar_definicoes(db: &str, banco: &mut Banco, definicoes: Vec<DefinicaoBruta>, avisos: &mut Vec<String>) {
    for definicao in definicoes {
        match definicao.resultado {
            Ok(texto) => {
                let (limpo, tirou_definer) = limpar_definicao(db, &texto);
                if tirou_definer {
                    avisos.push(format!(
                        "A definição da {} `{}` usava DEFINER; o DEFINER foi removido.",
                        nome_tipo(definicao.tipo),
                        definicao.nome
                    ));
                }
                banco.codigo.push(Codigo { tipo: definicao.tipo, nome: definicao.nome, definicao: limpo });
            }
            Err(MotivoFalha::SemPermissao) => avisos.push(format!(
                "Sem permissão para ver a definição da {} `{}`: objeto ignorado.",
                nome_tipo(definicao.tipo),
                definicao.nome
            )),
            Err(MotivoFalha::Sumiu) => avisos.push(format!(
                "A {} `{}` sumiu entre a listagem e o SHOW CREATE: objeto ignorado.",
                nome_tipo(definicao.tipo),
                definicao.nome
            )),
            Err(MotivoFalha::Ilegivel) => avisos.push(format!(
                "Não foi possível ler a definição da {} `{}`: objeto ignorado.",
                nome_tipo(definicao.tipo),
                definicao.nome
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TipoPeca {
    Espaco,
    Comentario,
    Texto,
    Identificador { valor: String, citado: bool },
    Pontuacao(char),
    Outro,
}

#[derive(Debug, Clone)]
struct Peca {
    tipo: TipoPeca,
    texto: String,
    apagada: bool,
}

fn pecas_sql(s: &str) -> Vec<Peca> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < s.len() {
        let Some(c) = s[i..].chars().next() else { break };
        let len = c.len_utf8();

        if c.is_whitespace() {
            let start = i;
            i += len;
            while i < s.len() {
                let Some(n) = s[i..].chars().next() else { break };
                if n.is_whitespace() {
                    i += n.len_utf8();
                } else {
                    break;
                }
            }
            out.push(Peca { tipo: TipoPeca::Espaco, texto: s[start..i].into(), apagada: false });
            continue;
        }

        if c == '-' && s[i..].starts_with("--") {
            let depois = i + 2;
            let branco = s[depois..].chars().next().is_none_or(|n| n.is_whitespace() || n.is_control());
            if branco {
                let start = i;
                i = depois;
                while i < s.len() {
                    let Some(n) = s[i..].chars().next() else { break };
                    if n == '\n' || n == '\r' {
                        break;
                    }
                    i += n.len_utf8();
                }
                out.push(Peca { tipo: TipoPeca::Comentario, texto: s[start..i].into(), apagada: false });
                continue;
            }
        }

        if c == '#' {
            let start = i;
            i += len;
            while i < s.len() {
                let Some(n) = s[i..].chars().next() else { break };
                if n == '\n' || n == '\r' {
                    break;
                }
                i += n.len_utf8();
            }
            out.push(Peca { tipo: TipoPeca::Comentario, texto: s[start..i].into(), apagada: false });
            continue;
        }

        if c == '/' && s[i..].starts_with("/*") {
            let start = i;
            i += 2;
            match s[i..].find("*/") {
                Some(rel) => i += rel + 2,
                None => i = s.len(),
            }
            out.push(Peca { tipo: TipoPeca::Comentario, texto: s[start..i].into(), apagada: false });
            continue;
        }

        if c == '\'' || c == '"' {
            let aspas = c;
            let start = i;
            i += len;
            while i < s.len() {
                let Some(n) = s[i..].chars().next() else { break };
                if n == '\\' {
                    i += n.len_utf8();
                    if let Some(esc) = s[i..].chars().next() {
                        i += esc.len_utf8();
                    }
                    continue;
                }
                if n == aspas {
                    i += n.len_utf8();
                    if s[i..].starts_with(aspas) {
                        i += aspas.len_utf8();
                        continue;
                    }
                    break;
                }
                i += n.len_utf8();
            }
            out.push(Peca { tipo: TipoPeca::Texto, texto: s[start..i].into(), apagada: false });
            continue;
        }

        if c == '`' {
            let start = i;
            i += len;
            let mut valor = String::new();
            while i < s.len() {
                let Some(n) = s[i..].chars().next() else { break };
                if n == '`' {
                    i += 1;
                    if s[i..].starts_with('`') {
                        valor.push('`');
                        i += 1;
                        continue;
                    }
                    break;
                }
                valor.push(n);
                i += n.len_utf8();
            }
            out.push(Peca {
                tipo: TipoPeca::Identificador { valor, citado: true },
                texto: s[start..i].into(),
                apagada: false,
            });
            continue;
        }

        if c.is_alphanumeric() || c == '_' || c == '$' {
            let start = i;
            i += len;
            while i < s.len() {
                let Some(n) = s[i..].chars().next() else { break };
                if n.is_alphanumeric() || n == '_' || n == '$' {
                    i += n.len_utf8();
                } else {
                    break;
                }
            }
            let texto = &s[start..i];
            out.push(Peca {
                tipo: TipoPeca::Identificador { valor: texto.into(), citado: false },
                texto: texto.into(),
                apagada: false,
            });
            continue;
        }

        let tipo = match c {
            '.' | '=' | '@' | '(' | ')' | ',' | ';' => TipoPeca::Pontuacao(c),
            _ => TipoPeca::Outro,
        };
        out.push(Peca { tipo, texto: s[i..i + len].into(), apagada: false });
        i += len;
    }
    out
}

fn significativa(pecas: &[Peca], indice: usize) -> bool {
    !pecas[indice].apagada && !matches!(pecas[indice].tipo, TipoPeca::Espaco | TipoPeca::Comentario)
}

fn proxima_significativa(pecas: &[Peca], mut i: usize) -> Option<usize> {
    while i < pecas.len() {
        if significativa(pecas, i) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn anterior_significativa(pecas: &[Peca], mut i: usize) -> Option<usize> {
    while i > 0 {
        i -= 1;
        if significativa(pecas, i) {
            return Some(i);
        }
    }
    None
}

fn eh_palavra(pecas: &[Peca], i: usize, palavra: &str) -> bool {
    matches!(
        &pecas[i].tipo,
        TipoPeca::Identificador { valor, citado: false } if valor.eq_ignore_ascii_case(palavra)
    )
}

fn eh_conta(pecas: &[Peca], i: usize) -> bool {
    matches!(pecas[i].tipo, TipoPeca::Texto | TipoPeca::Identificador { .. })
}

/// Tira o `DEFINER = usuario@host` do cabeçalho (`CREATE ... VIEW`/`PROCEDURE`/`FUNCTION`), sem
/// tocar em `SQL SECURITY DEFINER` nem no corpo.
fn remover_definer(pecas: &mut [Peca]) -> bool {
    let limite = (0..pecas.len())
        .find(|&i| {
            !pecas[i].apagada
                && (eh_palavra(pecas, i, "VIEW")
                    || eh_palavra(pecas, i, "PROCEDURE")
                    || eh_palavra(pecas, i, "FUNCTION"))
        })
        .unwrap_or(pecas.len());
    let mut removeu = false;
    let mut i = 0usize;
    while i < limite && i < pecas.len() {
        if !eh_palavra(pecas, i, "DEFINER") {
            i += 1;
            continue;
        }
        let Some(igual) = proxima_significativa(pecas, i + 1) else { break };
        if !matches!(pecas[igual].tipo, TipoPeca::Pontuacao('=')) {
            i += 1;
            continue;
        }
        pecas[i].apagada = true;
        pecas[igual].apagada = true;
        let mut ultimo = igual;
        if let Some(conta) = proxima_significativa(pecas, igual + 1) {
            if eh_palavra(pecas, conta, "CURRENT_USER") {
                pecas[conta].apagada = true;
                ultimo = conta;
                if let Some(abre) = proxima_significativa(pecas, conta + 1)
                    && matches!(pecas[abre].tipo, TipoPeca::Pontuacao('('))
                {
                    pecas[abre].apagada = true;
                    ultimo = abre;
                    if let Some(fecha) = proxima_significativa(pecas, abre + 1)
                        && matches!(pecas[fecha].tipo, TipoPeca::Pontuacao(')'))
                    {
                        pecas[fecha].apagada = true;
                        ultimo = fecha;
                    }
                }
            } else if eh_conta(pecas, conta) {
                pecas[conta].apagada = true;
                ultimo = conta;
                if let Some(arroba) = proxima_significativa(pecas, conta + 1)
                    && matches!(pecas[arroba].tipo, TipoPeca::Pontuacao('@'))
                {
                    pecas[arroba].apagada = true;
                    ultimo = arroba;
                    if let Some(host) = proxima_significativa(pecas, arroba + 1)
                        && eh_conta(pecas, host)
                    {
                        pecas[host].apagada = true;
                        ultimo = host;
                    }
                }
            }
        }
        // Espaços dentro do trecho e o logo depois do fim não precisam ficar; comentários ficam.
        for peca in &mut pecas[i..=ultimo] {
            if matches!(peca.tipo, TipoPeca::Espaco) {
                peca.apagada = true;
            }
        }
        if let Some(seguinte) = pecas.get_mut(ultimo + 1)
            && matches!(seguinte.tipo, TipoPeca::Espaco)
        {
            seguinte.apagada = true;
        }
        removeu = true;
        i = ultimo + 1;
    }
    removeu
}

/// Tira o qualificador do próprio banco (`db`.`objeto`) fora de textos e comentários.
fn remover_qualificador(pecas: &mut [Peca], db: &str) {
    let mut i = 0usize;
    while i < pecas.len() {
        if pecas[i].apagada {
            i += 1;
            continue;
        }
        let eh_banco = matches!(
            &pecas[i].tipo,
            TipoPeca::Identificador { valor, .. } if valor == db
        );
        if eh_banco {
            let anterior_ponto =
                anterior_significativa(pecas, i).is_some_and(|a| matches!(pecas[a].tipo, TipoPeca::Pontuacao('.')));
            if !anterior_ponto
                && let Some(ponto) = proxima_significativa(pecas, i + 1)
                && matches!(pecas[ponto].tipo, TipoPeca::Pontuacao('.'))
            {
                pecas[i].apagada = true;
                pecas[ponto].apagada = true;
                i = ponto;
            }
        }
        i += 1;
    }
}

fn limpar_definicao(db: &str, definicao: &str) -> (String, bool) {
    let mut pecas = pecas_sql(definicao);
    let removeu_definer = remover_definer(&mut pecas);
    remover_qualificador(&mut pecas, db);
    let mut texto = String::with_capacity(definicao.len());
    for peca in &pecas {
        if !peca.apagada {
            texto.push_str(&peca.texto);
        }
    }
    (texto, removeu_definer)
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
            Capacidades { generation_expression: true, expression: false, is_visible: false }
        );
        assert_eq!(
            c("MySQL", "8.0.12"),
            Capacidades { generation_expression: true, expression: false, is_visible: true }
        );
        assert_eq!(
            c("MySQL", "8.0.13"),
            Capacidades { generation_expression: true, expression: true, is_visible: true }
        );
        assert_eq!(
            c("MySQL", "8.4.0"),
            Capacidades { generation_expression: true, expression: true, is_visible: true }
        );
        assert_eq!(
            c("MariaDB", "10.11.6"),
            Capacidades { generation_expression: true, expression: false, is_visible: false }
        );
        assert_eq!(
            c("MariaDB", "11.4.2"),
            Capacidades { generation_expression: true, expression: false, is_visible: false }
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
        let mut ix_spatial = indice("app", "clientes", "ix_sp", "id", 1);
        ix_spatial.tipo = "RTREE".into();
        let indices = vec![ix_comp1, ix_comp, ix_primary, ix_expr, ix_inv, ix_spatial];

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
        let dados =
            DadosDoBanco { tabelas, colunas, indices, chaves, particoes, checks, triggers, eventos, definicoes };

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

        let avisos = leitura.avisos.join("\n");
        for trecho in [
            "sequencia",
            "falta",
            "ix_expr",
            "ix_inv",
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
        assert_eq!(leitura.avisos.iter().filter(|a| a.contains("partição")).count(), 1);
        assert!(!avisos.contains("v_sistema") && !avisos.contains("temporaria"));
    }

    #[test]
    fn definicao_tira_qualificador_e_definer_so_fora_de_texto_e_comentario() {
        let def = "CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`localhost` SQL SECURITY DEFINER \
                   VIEW `app`.`v` AS select `app`.`t`.`id` AS `id`, 'app.t' AS `texto` \
                   /* `app`.`t` */ from `app`.`t` join `outro`.`u` on `outro`.`u`.`id` = `app`.`t`.`id`";
        let (limpa, removeu) = limpar_definicao("app", def);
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
        let (limpa, removeu) = limpar_definicao("app", proc);
        assert!(removeu);
        assert!(limpa.starts_with("CREATE PROCEDURE `p`()"), "{limpa}");
        assert!(limpa.contains("SET definer = 1"), "{limpa}");
        assert!(limpa.contains("'`app`.`t` DEFINER=root'"), "{limpa}");

        let sem = "CREATE VIEW `app`.`v` AS SELECT 1 -- DEFINER=x\n";
        let (limpa, removeu) = limpar_definicao("app", sem);
        assert!(!removeu);
        assert_eq!(limpa, "CREATE VIEW `v` AS SELECT 1 -- DEFINER=x\n");

        let conta = "CREATE DEFINER = 'u'@'h' FUNCTION `f`() RETURNS INT DETERMINISTIC RETURN 1";
        let (limpa, removeu) = limpar_definicao("app", conta);
        assert!(removeu);
        assert_eq!(limpa, "CREATE FUNCTION `f`() RETURNS INT DETERMINISTIC RETURN 1");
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
}
