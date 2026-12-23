//! Dados da aba "Servidor" (#36): processos, bloqueios, último deadlock, pulsação, réplica, top
//! consultas, variáveis e o `KILL`. Cada item é uma consulta própria: se um falha (sem permissão,
//! recurso ausente), os outros seguem. Só [`kill_processo`] muda algo no servidor, e só quando é chamada.
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use mysql::prelude::Queryable;

use crate::{ConnInfo, DbError, DbResult, ResultSet, Row, ServerInfo, Session};

/// Tamanho máximo, em caracteres, do SQL que o painel traz (o texto inteiro pode ser enorme).
const SQL_MAX_CHARS: usize = 1000;

/// Picossegundos por milissegundo (as tabelas `performance_schema` usam picossegundos).
const PS_POR_MS: f64 = 1e9;

/// Falha de um item do painel. O `Display` é o motivo para o usuário.
#[derive(Debug, thiserror::Error)]
pub enum PainelError {
    /// O servidor não traz este dado (Performance Schema desligado, versão sem a tabela, consumidor off).
    #[error("não disponível: {0}")]
    Indisponivel(String),
    #[error("O id do processo precisa ser maior que zero.")]
    IdInvalido,
    #[error(transparent)]
    Db(#[from] DbError),
}

pub type PainelResult<T> = Result<T, PainelError>;

/// Um processo (conexão) do servidor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Processo {
    pub id: u64,
    pub usuario: String,
    pub host: String,
    pub banco: Option<String>,
    pub comando: String,
    pub tempo_s: u64,
    pub estado: Option<String>,
    /// A instrução em curso, cortada em `SQL_MAX_CHARS` (a lista não traz o texto inteiro).
    pub sql: Option<String>,
    /// Tamanho, em caracteres, da instrução inteira (`CHAR_LENGTH(INFO)`).
    pub sql_tamanho: Option<u64>,
    /// MD5 da instrução inteira (`MD5(INFO)`): com o tamanho, reconfere o alvo de `KILL QUERY` depois do corte.
    pub sql_md5: Option<String>,
}

/// Uma espera de bloqueio: `bloqueado` espera pelo `bloqueador` (ids de processo, os mesmos do `KILL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bloqueio {
    pub bloqueado: u64,
    pub bloqueador: u64,
    /// `banco.tabela` do bloqueio pedido, se o servidor souber.
    pub tabela: Option<String>,
    /// A instrução do bloqueado, cortada em `SQL_MAX_CHARS`.
    pub sql: Option<String>,
}

/// As cadeias de espera montadas a partir dos bloqueios (ver [`cadeias`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cadeias {
    /// Cada cadeia vai de um processo que bloqueia até o último que espera por ele. A cadeia termina
    /// num processo que não bloqueia mais ninguém, ou ao fechar um ciclo.
    pub cadeias: Vec<Vec<u64>>,
    /// Processos que esperam em círculo, cada ciclo começando pelo menor id.
    pub ciclos: Vec<Vec<u64>>,
    /// A busca parou pelo limite de trabalho (grafo muito grande): as listas podem estar incompletas.
    pub truncado: bool,
}

/// Uma leitura de `SHOW GLOBAL STATUS`, com o instante do relógio monotônico do cliente.
#[derive(Debug, Clone)]
pub struct Amostra {
    pub em: Instant,
    pub status: BTreeMap<String, String>,
}

/// As taxas entre duas amostras. `None` = não dá para afirmar (sem intervalo, contador reiniciado, sem leitura).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pulso {
    /// O servidor reiniciou entre as amostras (o `Uptime` diminuiu): as taxas ficam sem valor.
    pub reiniciou: bool,
    /// Consultas por segundo (`Questions`).
    pub qps: Option<f64>,
    /// Conexões novas por segundo (`Connections`).
    pub conexoes_por_s: Option<f64>,
    /// Valor atual, não é delta.
    pub threads_conectadas: Option<u64>,
    /// Valor atual, não é delta.
    pub threads_ativas: Option<u64>,
    /// Acerto do buffer pool do InnoDB, em %, só com leituras no intervalo.
    pub acerto_buffer_pool: Option<f64>,
}

/// Um canal de replicação (o servidor pode ter vários).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replica {
    pub canal: String,
    /// Atraso em segundos. `None` (NULL) = replicação parada ou sem como medir, não é zero.
    pub atraso_s: Option<u64>,
    pub io_rodando: String,
    pub sql_rodando: String,
}

/// Uma consulta do ranking do `performance_schema`.
#[derive(Debug, Clone, PartialEq)]
pub struct TopConsulta {
    /// O texto normalizado da consulta (o digest), cortado em `SQL_MAX_CHARS`.
    pub digest: String,
    pub banco: Option<String>,
    pub execucoes: u64,
    pub total_ms: f64,
    pub media_ms: f64,
    pub linhas_examinadas: u64,
}

/// Ranking e aviso quando a coleta parou, preservando os números já registrados.
#[derive(Debug, Clone, PartialEq)]
pub struct TopConsultas {
    pub consultas: Vec<TopConsulta>,
    pub aviso: Option<String>,
}

impl Session {
    /// Processos do servidor. MySQL 8.0.22+ lê `performance_schema.processlist`; se ele não existir,
    /// ou vier vazio (o Performance Schema desligado), cai para `information_schema.processlist`.
    pub fn processos(&mut self, info: &ServerInfo) -> PainelResult<Vec<Processo>> {
        let colunas = colunas_processos();
        if !info.is_mariadb() && info.numbers() >= [8, 0, 22] {
            let sql = format!("SELECT {colunas} FROM performance_schema.processlist");
            match self.query(&sql, usize::MAX) {
                Ok(sets) => {
                    let lista = processos_de(&primeiro(sets));
                    if !lista.is_empty() {
                        return Ok(lista);
                    }
                }
                Err(e) if !deve_parar(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let sql = format!("SELECT {colunas} FROM information_schema.processlist");
        Ok(processos_de(&primeiro(self.query(&sql, usize::MAX)?)))
    }

    /// Esperas de bloqueio entre processos. MySQL 8.0.1+ usa `performance_schema.data_lock_waits`
    /// (com o Performance Schema ligado, senão a lista viria vazia e pareceria "sem bloqueios");
    /// MySQL 5.7 e MariaDB usam `information_schema.innodb_lock_waits`.
    pub fn bloqueios(&mut self, info: &ServerInfo) -> PainelResult<Vec<Bloqueio>> {
        if !info.is_mariadb() && info.numbers() >= [8, 0, 1] {
            if !self.performance_schema_ligado()? {
                return Err(indisponivel_sem_performance_schema());
            }
            // `*_THREAD_ID` é quem criou o lock, não necessariamente o dono da transação (lock implícito):
            // por isso a junção é pela transação, como na view `sys.innodb_lock_waits`
            let sql = format!(
                "SELECT r.trx_mysql_thread_id, b.trx_mysql_thread_id, \
                 CONCAT_WS('.', dl.OBJECT_SCHEMA, dl.OBJECT_NAME), LEFT(r.trx_query, {SQL_MAX_CHARS}) \
                 FROM performance_schema.data_lock_waits w \
                 JOIN information_schema.innodb_trx r ON r.trx_id = w.REQUESTING_ENGINE_TRANSACTION_ID \
                 JOIN information_schema.innodb_trx b ON b.trx_id = w.BLOCKING_ENGINE_TRANSACTION_ID \
                 LEFT JOIN performance_schema.data_locks dl ON dl.ENGINE_LOCK_ID = w.REQUESTING_ENGINE_LOCK_ID"
            );
            return Ok(bloqueios_de(&primeiro(self.query(&sql, usize::MAX)?)));
        }
        // o id do processo de cada transação é `trx_mysql_thread_id`; `lock_table` vem com crases
        let sql = format!(
            "SELECT r.trx_mysql_thread_id, b.trx_mysql_thread_id, REPLACE(l.lock_table, '`', ''), \
             LEFT(r.trx_query, {SQL_MAX_CHARS}) \
             FROM information_schema.innodb_lock_waits w \
             JOIN information_schema.innodb_trx r ON r.trx_id = w.requesting_trx_id \
             JOIN information_schema.innodb_trx b ON b.trx_id = w.blocking_trx_id \
             LEFT JOIN information_schema.innodb_locks l ON l.lock_id = w.requested_lock_id"
        );
        Ok(bloqueios_de(&primeiro(self.query(&sql, usize::MAX)?)))
    }

    /// A seção `LATEST DETECTED DEADLOCK` de `SHOW ENGINE INNODB STATUS`. `None`: nenhum deadlock registrado.
    pub fn ultimo_deadlock(&mut self) -> PainelResult<Option<String>> {
        let set = primeiro(self.query("SHOW ENGINE INNODB STATUS", usize::MAX)?);
        let Some(coluna) = indice(&set, "Status") else {
            return Err(PainelError::Indisponivel("SHOW ENGINE INNODB STATUS não trouxe o texto".into()));
        };
        let status = set.rows.first().and_then(|row| texto(row, coluna)).unwrap_or_default();
        Ok(secao_deadlock(&status))
    }

    /// Uma leitura de `SHOW GLOBAL STATUS`, com o instante em que foi feita. Duas delas viram um [`Pulso`].
    pub fn amostra_status(&mut self) -> PainelResult<Amostra> {
        let em = Instant::now();
        Ok(Amostra { em, status: self.status_global()? })
    }

    /// `SHOW GLOBAL STATUS` inteiro, com nome e valor.
    pub fn status_global(&mut self) -> PainelResult<BTreeMap<String, String>> {
        Ok(self.pares("SHOW GLOBAL STATUS")?)
    }

    /// `SHOW GLOBAL VARIABLES` com nome e valor. Valores de variáveis com `password` saem mascarados.
    pub fn variaveis(&mut self) -> PainelResult<BTreeMap<String, String>> {
        let mut variaveis = self.pares("SHOW GLOBAL VARIABLES")?;
        for (nome, valor) in variaveis.iter_mut() {
            *valor = oculta_senha(nome, std::mem::take(valor));
        }
        Ok(variaveis)
    }

    /// Atraso da replicação, por canal. Servidor sem réplica: lista vazia, não erro.
    /// MySQL 8.0.22+ usa `SHOW REPLICA STATUS`; o resto (MySQL antigo e MariaDB), `SHOW SLAVE STATUS`.
    pub fn replicacao(&mut self, info: &ServerInfo) -> PainelResult<Vec<Replica>> {
        let sql = if !info.is_mariadb() && info.numbers() >= [8, 0, 22] {
            "SHOW REPLICA STATUS"
        } else {
            "SHOW SLAVE STATUS"
        };
        replicas_de(&primeiro(self.query(sql, usize::MAX)?))
    }

    /// As `limite` consultas que mais tempo somaram, pelo `performance_schema`. Consumidor desligado
    /// preserva os dados com aviso; sem dados, o motivo vem em `Indisponivel`.
    pub fn top_consultas(&mut self, limite: usize) -> PainelResult<TopConsultas> {
        if !self.performance_schema_ligado()? {
            return Err(indisponivel_sem_performance_schema());
        }
        let sql = format!(
            "SELECT d.*, c.ligado FROM \
             (SELECT EXISTS(SELECT 1 FROM performance_schema.setup_consumers \
              WHERE NAME = 'statements_digest' AND ENABLED = 'YES') AS ligado) c \
             LEFT JOIN (SELECT LEFT(DIGEST_TEXT, {SQL_MAX_CHARS}), SCHEMA_NAME, COUNT_STAR, \
              SUM_TIMER_WAIT, AVG_TIMER_WAIT, SUM_ROWS_EXAMINED \
              FROM performance_schema.events_statements_summary_by_digest \
              WHERE DIGEST_TEXT IS NOT NULL ORDER BY SUM_TIMER_WAIT DESC LIMIT {limite}) d ON TRUE \
             ORDER BY d.SUM_TIMER_WAIT DESC"
        );
        // tabela ausente ou sem permissão: o motivo do servidor vai como "não disponível";
        // conexão caída e consulta cancelada são outra coisa e seguem como erro de banco
        let set =
            primeiro(self.query(&sql, usize::MAX).map_err(|e| {
                if deve_parar(&e) { PainelError::Db(e) } else { PainelError::Indisponivel(e.to_string()) }
            })?);
        ranking_de(&set)
    }

    fn performance_schema_ligado(&mut self) -> DbResult<bool> {
        let set = primeiro(self.query("SELECT @@performance_schema", usize::MAX)?);
        Ok(set.rows.first().and_then(|row| texto(row, 0)).is_some_and(|v| v == "1"))
    }

    /// Duas colunas `nome`/`valor` de um `SHOW` como mapa.
    fn pares(&mut self, sql: &str) -> DbResult<BTreeMap<String, String>> {
        let set = primeiro(self.query(sql, usize::MAX)?);
        let (Some(nome), Some(valor)) = (indice(&set, "Variable_name"), indice(&set, "Value")) else {
            return Ok(BTreeMap::new());
        };
        Ok(set.rows.iter().filter_map(|row| Some((texto(row, nome)?, texto(row, valor).unwrap_or_default()))).collect())
    }
}

/// Encerra o processo `id` (ou só a consulta em curso, com `so_consulta`) por uma conexão própria, sem
/// banco. É a única função deste módulo que muda o servidor, e só roda quando alguém a chama.
pub fn kill_processo(info: &ConnInfo, id: u64, so_consulta: bool) -> PainelResult<()> {
    if id == 0 {
        return Err(PainelError::IdInvalido);
    }
    let mut conn = info.connect_kill()?;
    conn.query_drop(kill_sql(id, so_consulta)).map_err(DbError::from)?;
    Ok(())
}

/// O texto do `KILL <id>` (ou `KILL QUERY <id>`) para um id numérico do processo.
pub fn kill_sql(id: u64, so_consulta: bool) -> String {
    if so_consulta { format!("KILL QUERY {id}") } else { format!("KILL {id}") }
}

/// A seção `LATEST DETECTED DEADLOCK` de `SHOW ENGINE INNODB STATUS`, sem os traços das pontas.
/// A seção acaba na próxima linha de traços seguida de um título e de mais traços. `None` quando a
/// seção não existe ou vem vazia.
pub fn secao_deadlock(status: &str) -> Option<String> {
    let linhas: Vec<&str> = status.lines().collect();
    let inicio = linhas.iter().position(|l| l.trim() == "LATEST DETECTED DEADLOCK")? + 1;
    let mut secao: Vec<&str> = vec![];
    for i in inicio..linhas.len() {
        if e_quebra_de_secao(&linhas, i) {
            break;
        }
        secao.push(linhas[i]);
    }
    // o traço logo abaixo do título e as linhas em branco não fazem parte do texto
    let apos_pontas = secao.iter().position(|l| !(e_traco(l) || l.trim().is_empty())).unwrap_or(secao.len());
    let texto = secao[apos_pontas..].join("\n");
    let texto = texto.trim();
    (!texto.is_empty()).then(|| texto.to_string())
}

fn e_traco(linha: &str) -> bool {
    let t = linha.trim();
    t.len() >= 3 && t.bytes().all(|b| b == b'-')
}

fn e_titulo(linha: &str) -> bool {
    let t = linha.trim();
    !t.is_empty() && t.chars().any(char::is_alphabetic) && !t.chars().any(char::is_lowercase)
}

/// Traço, título e traço começando em `i`: o padrão de cabeçalho de seção do `SHOW ENGINE INNODB STATUS`.
fn e_quebra_de_secao(linhas: &[&str], i: usize) -> bool {
    e_traco(linhas[i])
        && linhas.get(i + 1).is_some_and(|t| e_titulo(t))
        && linhas.get(i + 2).is_some_and(|t| e_traco(t))
}

/// Passos máximos da busca de cadeias: um grafo enorme não pode travar a tela. Se estourar, `truncado`.
const PASSOS_MAX: usize = 100_000;

/// Monta as cadeias de espera e os ciclos a partir das esperas. Função pura: não fala com o servidor.
/// A busca sai das raízes (processos que bloqueiam e não esperam por ninguém) e enumera os caminhos
/// simples; depois cobre o que ainda não foi alcançado, que são ciclos sem raiz.
pub fn cadeias(bloqueios: &[Bloqueio]) -> Cadeias {
    // quem bloqueia → quem espera por ele
    let mut espera_por: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    let mut esperando: BTreeSet<u64> = BTreeSet::new();
    for b in bloqueios {
        espera_por.entry(b.bloqueador).or_default().insert(b.bloqueado);
        esperando.insert(b.bloqueado);
    }
    let nos: BTreeSet<u64> = espera_por.keys().chain(&esperando).copied().collect();
    let raizes: Vec<u64> = espera_por.keys().filter(|n| !esperando.contains(*n)).copied().collect();
    let ordem: Vec<u64> = raizes.into_iter().chain(nos).collect();
    let mut busca = Busca {
        espera_por: &espera_por,
        esperando: &esperando,
        caminho: vec![],
        alcancados: BTreeSet::new(),
        passos: PASSOS_MAX,
        truncado: false,
        cadeias: vec![],
        ciclos: vec![],
    };
    for inicio in ordem {
        if busca.passos == 0 {
            busca.truncado = true;
            break;
        }
        // o que outra busca já alcançou sai como parte dela: não começa de novo
        if !busca.alcancados.contains(&inicio) {
            busca.percorre(inicio);
        }
    }
    Cadeias { cadeias: busca.cadeias, ciclos: busca.ciclos, truncado: busca.truncado }
}

struct Busca<'a> {
    espera_por: &'a BTreeMap<u64, BTreeSet<u64>>,
    esperando: &'a BTreeSet<u64>,
    /// O caminho em curso, do início até o nó atual.
    caminho: Vec<u64>,
    /// Todo nó que alguma busca já alcançou.
    alcancados: BTreeSet<u64>,
    passos: usize,
    truncado: bool,
    cadeias: Vec<Vec<u64>>,
    ciclos: Vec<Vec<u64>>,
}

impl Busca<'_> {
    /// Enumera os caminhos simples a partir de `no` (sem repetir nó no caminho). Vira cadeia quando o
    /// caminho termina num processo sem filhos, ou quando fecha um ciclo e começou numa raiz.
    fn percorre(&mut self, no: u64) {
        if self.passos == 0 {
            self.truncado = true;
            return;
        }
        self.passos -= 1;
        self.caminho.push(no);
        self.alcancados.insert(no);
        // cópia dos filhos: a recursão precisa de `self` livre
        let filhos: Vec<u64> = self.espera_por.get(&no).into_iter().flatten().copied().collect();
        let mut estende = false;
        let mut fecha = false;
        for filho in &filhos {
            match self.caminho.iter().position(|x| x == filho) {
                Some(pos) => {
                    fecha = true;
                    let ciclo = menor_primeiro(&self.caminho[pos..]);
                    if !self.ciclos.contains(&ciclo) {
                        self.ciclos.push(ciclo);
                    }
                }
                None => {
                    estende = true;
                    self.percorre(*filho);
                }
            }
        }
        let de_raiz = !self.esperando.contains(&self.caminho[0]);
        let termina = (filhos.is_empty() && self.caminho.len() > 1) || (fecha && !estende && de_raiz);
        if termina {
            self.cadeias.push(self.caminho.clone());
        }
        self.caminho.pop();
    }
}

/// Gira o ciclo para começar pelo menor id, assim o mesmo ciclo visto de outro ponto fica igual.
fn menor_primeiro(ciclo: &[u64]) -> Vec<u64> {
    let Some(&menor) = ciclo.iter().min() else { return vec![] };
    let pos = ciclo.iter().position(|&v| v == menor).unwrap_or(0);
    let mut girado = ciclo[pos..].to_vec();
    girado.extend_from_slice(&ciclo[..pos]);
    girado
}

/// Taxas entre duas amostras. Contador que diminuiu (servidor reiniciado ou zerado) não vira número negativo.
pub fn pulso(antes: &Amostra, depois: &Amostra) -> Pulso {
    let reiniciou = match (contador(&antes.status, "Uptime"), contador(&depois.status, "Uptime")) {
        (Some(a), Some(d)) => d < a,
        _ => false,
    };
    let segundos = depois.em.checked_duration_since(antes.em).map(|d| d.as_secs_f64()).filter(|s| *s > 0.0);
    let taxa = |nome: &str| -> Option<f64> {
        if reiniciou {
            return None;
        }
        let variacao = delta(antes, depois, nome)?;
        Some(variacao as f64 / segundos?)
    };
    let acerto = if reiniciou {
        None
    } else {
        acerto_buffer_pool(
            delta(antes, depois, "Innodb_buffer_pool_read_requests"),
            delta(antes, depois, "Innodb_buffer_pool_reads"),
        )
    };
    Pulso {
        reiniciou,
        qps: taxa("Questions"),
        conexoes_por_s: taxa("Connections"),
        threads_conectadas: contador(&depois.status, "Threads_connected"),
        threads_ativas: contador(&depois.status, "Threads_running"),
        acerto_buffer_pool: acerto,
    }
}

/// `(leituras que não foram ao disco) / (pedidos)` em %. Sem pedidos no intervalo, não há taxa.
fn acerto_buffer_pool(pedidos: Option<u64>, leituras: Option<u64>) -> Option<f64> {
    let (p, l) = (pedidos?, leituras?);
    (p > 0 && l <= p).then(|| (p - l) as f64 * 100.0 / p as f64)
}

fn delta(antes: &Amostra, depois: &Amostra, nome: &str) -> Option<u64> {
    contador(&depois.status, nome)?.checked_sub(contador(&antes.status, nome)?)
}

fn contador(status: &BTreeMap<String, String>, nome: &str) -> Option<u64> {
    status.get(nome)?.parse().ok()
}

/// Valor de variável cujo nome termina em `password` (`report_password`, `masterpassword`) sai como `***`.
/// Os nomes que só mencionam a palavra (`validate_password.policy`, `old_passwords`) seguem visíveis.
pub fn oculta_senha(nome: &str, valor: String) -> String {
    if nome.to_ascii_lowercase().ends_with("password") && !valor.is_empty() { "***".into() } else { valor }
}

/// Monta os canais de replicação. Sem linhas, não há réplica: lista vazia.
fn replicas_de(set: &ResultSet) -> PainelResult<Vec<Replica>> {
    if set.rows.is_empty() {
        return Ok(vec![]);
    }
    let (Some(io), Some(sql), Some(atraso)) = (
        indice_de(set, &["Replica_IO_Running", "Slave_IO_Running"]),
        indice_de(set, &["Replica_SQL_Running", "Slave_SQL_Running"]),
        indice_de(set, &["Seconds_Behind_Source", "Seconds_Behind_Master"]),
    ) else {
        return Err(PainelError::Indisponivel("o SHOW de replicação trouxe colunas que não reconheço".into()));
    };
    let canal = indice(set, "Channel_Name");
    Ok(set
        .rows
        .iter()
        .map(|row| Replica {
            canal: canal.and_then(|i| texto(row, i)).unwrap_or_default(),
            atraso_s: texto(row, atraso).and_then(|t| t.parse().ok()),
            io_rodando: texto(row, io).unwrap_or_default(),
            sql_rodando: texto(row, sql).unwrap_or_default(),
        })
        .collect())
}

/// As colunas de `processlist` que o painel lê, nas duas fontes (mesmos nomes). O `INFO` vem cortado, com o
/// tamanho e o MD5 do texto inteiro: a lista não traz a consulta completa a cada tique.
fn colunas_processos() -> String {
    format!("ID, USER, HOST, DB, COMMAND, TIME, STATE, LEFT(INFO, {SQL_MAX_CHARS}), CHAR_LENGTH(INFO), MD5(INFO)")
}

/// Processos das colunas de [`colunas_processos`] (ou as do `performance_schema`, na mesma ordem).
fn processos_de(set: &ResultSet) -> Vec<Processo> {
    set.rows
        .iter()
        .filter_map(|row| {
            Some(Processo {
                id: id(row, 0)?,
                usuario: texto(row, 1).unwrap_or_default(),
                host: texto(row, 2).unwrap_or_default(),
                banco: texto(row, 3).filter(|s| !s.is_empty()),
                comando: texto(row, 4).unwrap_or_default(),
                tempo_s: texto(row, 5).and_then(|t| t.parse().ok()).unwrap_or(0),
                estado: texto(row, 6).filter(|s| !s.is_empty()),
                sql: texto(row, 7).filter(|s| !s.is_empty()),
                sql_tamanho: texto(row, 8).and_then(|t| t.parse().ok()),
                sql_md5: texto(row, 9).filter(|s| !s.is_empty()),
            })
        })
        .collect()
}

/// Esperas (id bloqueado, id bloqueador, tabela, SQL). Pares repetidos entram uma vez.
fn bloqueios_de(set: &ResultSet) -> Vec<Bloqueio> {
    let mut out: Vec<Bloqueio> = vec![];
    for row in &set.rows {
        let (Some(bloqueado), Some(bloqueador)) = (id(row, 0), id(row, 1)) else { continue };
        if out.iter().any(|b| b.bloqueado == bloqueado && b.bloqueador == bloqueador) {
            continue;
        }
        out.push(Bloqueio {
            bloqueado,
            bloqueador,
            tabela: texto(row, 2).filter(|s| !s.is_empty()),
            sql: texto(row, 3).filter(|s| !s.is_empty()),
        });
    }
    out
}

/// O ranking e a situação do consumidor, inclusive na linha vazia da junção.
fn ranking_de(set: &ResultSet) -> PainelResult<TopConsultas> {
    let consultas = top_de(set);
    let ligado = set.rows.first().and_then(|r| texto(r, 6)).is_some_and(|v| v == "1");
    if !ligado && consultas.is_empty() {
        return Err(PainelError::Indisponivel("o consumidor statements_digest está desligado ou ausente".into()));
    }
    let aviso =
        (!ligado).then(|| "O consumidor statements_digest está desligado: os números pararam de atualizar.".into());
    Ok(TopConsultas { consultas, aviso })
}

/// Ranking das colunas `digest, banco, execuções, soma (ps), média (ps), linhas examinadas`.
fn top_de(set: &ResultSet) -> Vec<TopConsulta> {
    set.rows
        .iter()
        .filter_map(|row| {
            Some(TopConsulta {
                digest: texto(row, 0)?,
                banco: texto(row, 1).filter(|s| !s.is_empty()),
                execucoes: texto(row, 2).and_then(|t| t.parse().ok()).unwrap_or(0),
                total_ms: real(row, 3).unwrap_or(0.0) / PS_POR_MS,
                media_ms: real(row, 4).unwrap_or(0.0) / PS_POR_MS,
                linhas_examinadas: texto(row, 5).and_then(|t| t.parse().ok()).unwrap_or(0),
            })
        })
        .collect()
}

/// Erro de `fallback`: conexão caída ou consulta cancelada não passam para a próxima fonte.
fn deve_parar(e: &DbError) -> bool {
    e.is_connectivity_error() || matches!(e, DbError::Cancelled)
}

fn indisponivel_sem_performance_schema() -> PainelError {
    PainelError::Indisponivel("o Performance Schema está desligado (performance_schema = OFF)".into())
}

/// Primeiro resultado da consulta (vazio se não veio nenhum).
fn primeiro(sets: Vec<ResultSet>) -> ResultSet {
    sets.into_iter().next().unwrap_or_default()
}

/// Posição da coluna pelo nome (sem diferença de caixa).
fn indice(set: &ResultSet, nome: &str) -> Option<usize> {
    set.columns.iter().position(|c| c.eq_ignore_ascii_case(nome))
}

/// A primeira coluna de `nomes` que existir (versões antigas e novas do mesmo `SHOW`).
fn indice_de(set: &ResultSet, nomes: &[&str]) -> Option<usize> {
    nomes.iter().find_map(|n| indice(set, n))
}

/// Célula como texto; `None` = NULL ou coluna que não existe.
fn texto(row: &Row, i: usize) -> Option<String> {
    row.get(i)?.as_deref().map(str::to_string)
}

fn id(row: &Row, i: usize) -> Option<u64> {
    texto(row, i)?.parse().ok()
}

fn real(row: &Row, i: usize) -> Option<f64> {
    texto(row, i)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn bl(bloqueado: u64, bloqueador: u64) -> Bloqueio {
        Bloqueio { bloqueado, bloqueador, tabela: None, sql: None }
    }

    fn linha(vals: &[Option<&str>]) -> Row {
        vals.iter().map(|v| v.map(Into::into)).collect()
    }

    fn set(colunas: &[&str], rows: Vec<Row>) -> ResultSet {
        ResultSet { columns: colunas.iter().map(|c| c.to_string()).collect(), rows, ..Default::default() }
    }

    fn amostra(em: Instant, pares: &[(&str, &str)]) -> Amostra {
        Amostra { em, status: pares.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    #[test]
    fn ranking_avisa_coleta_parada_e_preserva_numeros() {
        for ligado in ["0", "1"] {
            let vazio = set(&[], vec![linha(&[None, None, None, None, None, None, Some(ligado)])]);
            let r = ranking_de(&vazio);
            if ligado == "0" {
                assert!(r.unwrap_err().to_string().contains("statements_digest está desligado ou ausente"));
            } else {
                let r = r.unwrap();
                assert!(r.consultas.is_empty());
                assert!(r.aviso.is_none());
            }
            let antigo = set(
                &[],
                vec![linha(&[
                    Some("SELECT ?"),
                    None,
                    Some("4"),
                    Some("10000000000"),
                    Some("2500000000"),
                    Some("12"),
                    Some(ligado),
                ])],
            );
            let r = ranking_de(&antigo).unwrap();
            assert_eq!(r.consultas[0].execucoes, 4);
            assert_eq!(r.aviso.is_some(), ligado == "0");
            if let Some(aviso) = r.aviso {
                assert!(aviso.contains("os números pararam de atualizar"));
            }
        }
    }

    #[test]
    fn processo_traz_o_corte_o_tamanho_e_o_md5_do_sql_inteiro() {
        // a consulta tem 1500 caracteres: o servidor devolve os 1000 primeiros, o tamanho e o MD5 do todo
        let corte = "é".repeat(1000);
        let s = set(
            &[],
            vec![linha(&[
                Some("7"),
                Some("app"),
                Some("h"),
                None,
                Some("Query"),
                Some("1"),
                None,
                Some(&corte),
                Some("1500"),
                Some("0123456789abcdef0123456789abcdef"),
            ])],
        );
        let p = &processos_de(&s)[0];
        assert_eq!(p.sql.as_deref(), Some(corte.as_str()));
        assert_eq!(p.sql_tamanho, Some(1500));
        assert_eq!(p.sql_md5.as_deref(), Some("0123456789abcdef0123456789abcdef"));
    }

    #[test]
    fn processlist_nao_traz_o_info_inteiro() {
        let colunas = colunas_processos();
        assert!(colunas.contains("LEFT(INFO, 1000)"), "{colunas}");
        assert!(colunas.contains("CHAR_LENGTH(INFO)") && colunas.contains("MD5(INFO)"), "{colunas}");
        // o INFO só aparece dentro de uma função: nenhum `INFO` solto pede o texto inteiro
        assert_eq!(colunas.matches("INFO").count(), colunas.matches("(INFO").count(), "{colunas}");
    }

    #[test]
    fn processo_sem_info_fica_sem_sql_tamanho_nem_md5() {
        // INFO NULL (conexão ociosa): nada disso existe, e a conferência do KILL QUERY recusa
        let s = set(
            &[],
            vec![linha(&[Some("7"), Some("app"), Some("h"), None, Some("Sleep"), None, None, None, None, None])],
        );
        let p = &processos_de(&s)[0];
        assert_eq!((p.sql.as_deref(), p.sql_tamanho, p.sql_md5.as_deref()), (None, None, None));
    }

    #[test]
    fn cadeia_de_tres_sai_da_raiz_ate_a_ponta() {
        // 1 bloqueia 2, e 2 bloqueia 3
        let c = cadeias(&[bl(2, 1), bl(3, 2)]);
        assert_eq!(c.cadeias, [vec![1, 2, 3]]);
        assert!(c.ciclos.is_empty());
    }

    #[test]
    fn dois_bloqueadores_para_o_mesmo_bloqueado() {
        // 3 espera por 1 e por 2: duas cadeias, uma por raiz
        let c = cadeias(&[bl(3, 1), bl(3, 2)]);
        assert_eq!(c.cadeias, [vec![1, 3], vec![2, 3]]);
    }

    #[test]
    fn par_repetido_nao_duplica_a_cadeia() {
        let c = cadeias(&[bl(2, 1), bl(2, 1)]);
        assert_eq!(c.cadeias, [vec![1, 2]]);
    }

    #[test]
    fn ciclo_puro_sem_raiz_aparece_comeca_pelo_menor() {
        // 2 espera por 5, 5 espera por 3, 3 espera por 2: não há raiz
        let c = cadeias(&[bl(5, 2), bl(3, 5), bl(2, 3)]);
        assert!(c.cadeias.is_empty());
        assert_eq!(c.ciclos, [vec![2, 5, 3]]);
    }

    #[test]
    fn ciclo_com_cauda_da_raiz_ate_o_fechamento() {
        // 9 bloqueia 1; 1 e 2 esperam um pelo outro
        let c = cadeias(&[bl(1, 9), bl(2, 1), bl(1, 2)]);
        assert_eq!(c.cadeias, [vec![9, 1, 2]]);
        assert_eq!(c.ciclos, [vec![1, 2]]);
    }

    #[test]
    fn ciclo_sem_raiz_com_quem_espera_por_um_de_seus_membros() {
        // 1 e 2 esperam um pelo outro; 3 espera por 2
        let c = cadeias(&[bl(2, 1), bl(1, 2), bl(3, 2)]);
        assert_eq!(c.cadeias, [vec![1, 2, 3]]);
        assert_eq!(c.ciclos, [vec![1, 2]]);
    }

    #[test]
    fn losango_mantem_os_dois_caminhos() {
        // 1 bloqueia 2 e 3; 2 e 3 bloqueiam 4
        let c = cadeias(&[bl(2, 1), bl(3, 1), bl(4, 2), bl(4, 3)]);
        assert_eq!(c.cadeias, [vec![1, 2, 4], vec![1, 3, 4]]);
        assert!(c.ciclos.is_empty() && !c.truncado);
    }

    #[test]
    fn grafo_que_estoura_o_limite_avisa_truncado() {
        // 20 camadas de 2 processos, todos ligados à camada seguinte: 2^20 caminhos
        let mut esperas = vec![];
        let camada = |k: u64| [2 * k - 1, 2 * k];
        for k in 1..20u64 {
            for &a in &camada(k) {
                for &b in &camada(k + 1) {
                    esperas.push(bl(b, a));
                }
            }
        }
        esperas.push(bl(1, 0));
        esperas.push(bl(2, 0));
        let c = cadeias(&esperas);
        assert!(c.truncado);
        assert!(!c.cadeias.is_empty());
    }

    #[test]
    fn sem_esperas_nao_ha_cadeia() {
        assert_eq!(cadeias(&[]), Cadeias::default());
    }

    #[test]
    fn secao_deadlock_para_no_proximo_titulo() {
        let status = "\
=====================================
2026-12-22 10:00:00 INNODB MONITOR OUTPUT
=====================================
-----------------------------------
LATEST DETECTED DEADLOCK
-----------------------------------
2026-12-22 10:00:00
*** (1) TRANSACTION:
TRANSACTION 1001, ACTIVE 3 sec starting index read
*** WE ROLL BACK TRANSACTION (2)
------------
TRANSACTIONS
------------
Trx id counter 2000
";
        let got = secao_deadlock(status).unwrap();
        assert!(got.starts_with("2026-12-22 10:00:00"), "{got}");
        assert!(got.contains("WE ROLL BACK TRANSACTION (2)"), "{got}");
        assert!(!got.contains("TRANSACTIONS"), "{got}");
        assert!(!got.contains("Trx id counter"), "{got}");
        assert!(!got.starts_with('-'), "{got}");
    }

    #[test]
    fn secao_deadlock_no_fim_do_texto_e_ausente() {
        let com_fim = "LATEST DETECTED DEADLOCK\n-----\n*** (1) TRANSACTION:\nx";
        assert_eq!(secao_deadlock(com_fim).as_deref(), Some("*** (1) TRANSACTION:\nx"));
        // sem a seção, ou com a seção vazia, não há deadlock
        assert_eq!(secao_deadlock("------\nTRANSACTIONS\n------\n"), None);
        assert_eq!(secao_deadlock("LATEST DETECTED DEADLOCK\n------\n------\nTRANSACTIONS\n------"), None);
    }

    #[test]
    fn traco_dentro_do_deadlock_nao_encerra_a_secao() {
        // um traço solto, sem título e traço em seguida, continua na seção
        let status = "LATEST DETECTED DEADLOCK\n---\nlinha A\n---\nlinha B\n";
        assert_eq!(secao_deadlock(status).as_deref(), Some("linha A\n---\nlinha B"));
    }

    #[test]
    fn kill_texto_para_conexao_e_para_consulta() {
        assert_eq!(kill_sql(42, false), "KILL 42");
        assert_eq!(kill_sql(42, true), "KILL QUERY 42");
        assert_eq!(kill_sql(u64::MAX, false), format!("KILL {}", u64::MAX));
    }

    #[test]
    fn kill_recusa_id_zero_sem_conectar() {
        let info = ConnInfo::from_url("mysql://u@127.0.0.1:1/").unwrap();
        assert!(matches!(kill_processo(&info, 0, false), Err(PainelError::IdInvalido)));
    }

    #[test]
    fn pulso_calcula_taxas_entre_duas_amostras() {
        let t0 = Instant::now();
        let antes = amostra(
            t0,
            &[
                ("Uptime", "1000"),
                ("Questions", "1000"),
                ("Connections", "10"),
                ("Threads_connected", "5"),
                ("Threads_running", "2"),
                ("Innodb_buffer_pool_read_requests", "10000"),
                ("Innodb_buffer_pool_reads", "100"),
            ],
        );
        let depois = amostra(
            t0 + Duration::from_secs(10),
            &[
                ("Uptime", "1010"),
                ("Questions", "1600"),
                ("Connections", "14"),
                ("Threads_connected", "6"),
                ("Threads_running", "3"),
                ("Innodb_buffer_pool_read_requests", "12000"),
                ("Innodb_buffer_pool_reads", "150"),
            ],
        );
        let p = pulso(&antes, &depois);
        assert!(!p.reiniciou);
        assert_eq!(p.qps, Some(60.0));
        assert_eq!(p.conexoes_por_s, Some(0.4));
        assert_eq!((p.threads_conectadas, p.threads_ativas), (Some(6), Some(3)));
        assert_eq!(p.acerto_buffer_pool, Some(97.5));
    }

    #[test]
    fn pulso_com_servidor_reiniciado_nao_da_numero_negativo() {
        let t0 = Instant::now();
        let antes = amostra(t0, &[("Uptime", "5000"), ("Questions", "9000"), ("Connections", "40")]);
        let depois =
            amostra(t0 + Duration::from_secs(10), &[("Uptime", "4"), ("Questions", "20"), ("Connections", "2")]);
        let p = pulso(&antes, &depois);
        assert!(p.reiniciou);
        assert_eq!((p.qps, p.conexoes_por_s, p.acerto_buffer_pool), (None, None, None));
    }

    #[test]
    fn contador_zerado_sem_reinicio_fica_sem_taxa() {
        let t0 = Instant::now();
        let antes = amostra(t0, &[("Uptime", "100"), ("Questions", "500"), ("Connections", "3")]);
        let depois =
            amostra(t0 + Duration::from_secs(5), &[("Uptime", "105"), ("Questions", "0"), ("Connections", "5")]);
        let p = pulso(&antes, &depois);
        assert!(!p.reiniciou);
        assert_eq!(p.qps, None);
        assert_eq!(p.conexoes_por_s, Some(0.4));
    }

    #[test]
    fn intervalo_zero_ou_sem_leitura_nao_da_taxa() {
        let t0 = Instant::now();
        let antes = amostra(t0, &[("Questions", "1"), ("Innodb_buffer_pool_read_requests", "7")]);
        let mesmo_instante = amostra(t0, &[("Questions", "9"), ("Innodb_buffer_pool_read_requests", "7")]);
        let p = pulso(&antes, &mesmo_instante);
        assert_eq!(p.qps, None);
        // nenhum pedido novo ao buffer pool: a taxa não existe (nem 0%, nem NaN)
        let depois =
            amostra(t0 + Duration::from_secs(1), &[("Questions", "9"), ("Innodb_buffer_pool_read_requests", "7")]);
        assert_eq!(pulso(&antes, &depois).acerto_buffer_pool, None);
        assert_eq!(pulso(&antes, &depois).qps, Some(8.0));
    }

    #[test]
    fn variavel_de_senha_sai_mascarada() {
        assert_eq!(oculta_senha("report_password", "s3nha".into()), "***");
        assert_eq!(oculta_senha("report_password", String::new()), "");
        assert_eq!(oculta_senha("version", "8.4.0".into()), "8.4.0");
        // nomes que só mencionam a palavra não são senha: seguem visíveis
        assert_eq!(oculta_senha("validate_password.policy", "MEDIUM".into()), "MEDIUM");
        assert_eq!(oculta_senha("old_passwords", "5".into()), "5");
        assert_eq!(oculta_senha("default_password_lifetime", "0".into()), "0");
    }

    #[test]
    fn replicacao_sem_linhas_e_sem_erro() {
        assert_eq!(replicas_de(&set(&["Replica_IO_Running"], vec![])).unwrap(), vec![]);
    }

    #[test]
    fn replicacao_le_atraso_e_threads_nos_nomes_novos_e_antigos() {
        let novo = set(
            &["Channel_Name", "Replica_IO_Running", "Replica_SQL_Running", "Seconds_Behind_Source"],
            vec![linha(&[Some(""), Some("Yes"), Some("Yes"), Some("3")])],
        );
        assert_eq!(
            replicas_de(&novo).unwrap(),
            [Replica { canal: String::new(), atraso_s: Some(3), io_rodando: "Yes".into(), sql_rodando: "Yes".into() }]
        );
        // NULL no atraso é "desconhecido", não zero
        let antigo = set(
            &["Slave_IO_Running", "Slave_SQL_Running", "Seconds_Behind_Master"],
            vec![linha(&[Some("No"), Some("Yes"), None])],
        );
        let r = replicas_de(&antigo).unwrap();
        assert_eq!((r[0].atraso_s, r[0].io_rodando.as_str()), (None, "No"));
    }

    #[test]
    fn replicacao_com_colunas_estranhas_e_indisponivel() {
        let estranho = set(&["Outra"], vec![linha(&[Some("x")])]);
        assert!(matches!(replicas_de(&estranho), Err(PainelError::Indisponivel(_))));
    }

    #[test]
    fn processos_ignoram_id_invalido_e_aceitam_nulos() {
        let s = set(
            &["ID", "USER", "HOST", "DB", "COMMAND", "TIME", "STATE", "INFO"],
            vec![
                linha(&[
                    Some("7"),
                    Some("app"),
                    Some("10.0.0.5"),
                    Some("demo"),
                    Some("Query"),
                    Some("3"),
                    Some("executing"),
                    Some("SELECT 1"),
                ]),
                linha(&[Some("x"), Some("app"), Some("h"), None, None, None, None, None]),
                linha(&[Some("8"), Some("app"), Some("h"), None, Some("Sleep"), None, None, None]),
            ],
        );
        let lista = processos_de(&s);
        assert_eq!(lista.len(), 2);
        assert_eq!(lista[0].id, 7);
        assert_eq!(lista[0].sql.as_deref(), Some("SELECT 1"));
        assert_eq!((lista[1].id, lista[1].banco.clone(), lista[1].tempo_s), (8, None, 0));
    }

    #[test]
    fn bloqueios_de_linhas_repetidas_entram_uma_vez() {
        let s = set(
            &["bloqueado", "bloqueador", "tabela", "sql"],
            vec![
                linha(&[Some("2"), Some("1"), Some("demo.t"), Some("UPDATE t SET a = 1")]),
                linha(&[Some("2"), Some("1"), Some("demo.u"), None]),
                linha(&[None, Some("1"), None, None]),
            ],
        );
        let got = bloqueios_de(&s);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].bloqueado, got[0].bloqueador), (2, 1));
        assert_eq!(got[0].tabela.as_deref(), Some("demo.t"));
    }

    #[test]
    fn top_converte_picossegundos_em_milissegundos() {
        let s = set(
            &["d", "b", "n", "soma", "media", "linhas"],
            vec![linha(&[Some("SELECT ?"), None, Some("4"), Some("10000000000"), Some("2500000000"), Some("12")])],
        );
        let t = top_de(&s);
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].execucoes, t[0].linhas_examinadas), (4, 12));
        assert_eq!((t[0].total_ms, t[0].media_ms), (10.0, 2.5));
        assert_eq!(t[0].banco, None);
    }

    #[test]
    fn ciclo_normalizado_comeca_pelo_menor() {
        assert_eq!(menor_primeiro(&[4, 2, 9]), [2, 9, 4]);
        assert_eq!(menor_primeiro(&[]), Vec::<u64>::new());
    }
}
