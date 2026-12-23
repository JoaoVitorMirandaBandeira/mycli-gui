//! O último deadlock do InnoDB (#36) como dados: quando foi, as transações, a trava que cada uma segura
//! e a que espera, e a transação que o servidor desfez. Função pura: recebe o texto da seção
//! `LATEST DETECTED DEADLOCK` (`secao_deadlock`, no `mygui-db`) e não fala com o servidor. Lê o formato do
//! MySQL 8.0/8.4 e o do MariaDB. O que o texto não traz (cortado, vazio, de outro formato) fica de fora:
//! nunca é chutado.

/// Uma trava de registro ou de tabela. Cada campo é o que o texto trouxe; o que faltou fica `None` ou vazio.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Trava {
    /// `banco.tabela`, sem crases.
    pub tabela: Option<String>,
    /// O índice (`PRIMARY`, `ix_...`). Trava de tabela não tem índice.
    pub indice: Option<String>,
    /// O modo como o servidor escreveu (`X`, `IX`, `X locks rec but not gap`), sem o `waiting` do fim.
    pub modo: Option<String>,
    /// Espaço e página do registro (`space id`, `page no`): desempata quando há mais de um dono.
    pub pagina: Option<(u64, u64)>,
    /// Os `heap no` dos registros travados (uma linha `Record lock, heap no N` depois de cada trava).
    pub heaps: Vec<u64>,
}

impl Trava {
    /// A mesma tabela e o mesmo índice: o critério para ligar a espera de uma transação à trava de outra.
    fn mesma(&self, outra: &Trava) -> bool {
        self.tabela.is_some() && self.tabela == outra.tabela && self.indice == outra.indice
    }
}

/// Uma transação do deadlock, como a seção `(n)` do servidor a descreve.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Transacao {
    /// O número da seção do servidor: o `(1)` e o `(2)` do texto.
    pub numero: u32,
    /// O `thread id` da conexão.
    pub thread: Option<u64>,
    /// Há quantos segundos a transação estava ativa (`ACTIVE 5 sec`).
    pub ativa_s: Option<u64>,
    /// O SQL em curso, como o servidor escreveu (pode ter várias linhas), sem as linhas em branco das pontas.
    pub sql: Option<String>,
    /// As travas que a transação segura.
    pub segura: Vec<Trava>,
    /// A trava que a transação espera.
    pub espera: Option<Trava>,
    /// O id interno da transação (`TRANSACTION 421`). Por ele a trava em conflito acha o seu dono.
    trx_id: Option<u64>,
}

/// O deadlock inteiro: quando foi, as transações (duas ou mais) e a que foi desfeita.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Deadlock {
    /// Data e hora do cabeçalho, como vieram (`2026-12-22 10:00:00`).
    pub quando: Option<String>,
    /// As transações, na ordem do texto.
    pub transacoes: Vec<Transacao>,
    /// O número da transação desfeita (`WE ROLL BACK TRANSACTION (n)`).
    pub desfeita: Option<u32>,
}

impl Deadlock {
    /// A transação de número `numero`, se o texto a trouxe.
    pub fn transacao(&self, numero: u32) -> Option<&Transacao> {
        self.transacoes.iter().find(|t| t.numero == numero)
    }

    /// A transação que segura a trava que `numero` espera. Liga só quando a trava esperada é da mesma tabela
    /// e do mesmo índice que uma trava segurada por outra transação. Havendo mais de um dono, desempata pela
    /// página do registro e, se ainda sobrar mais de um, pelo `heap no`. Se mesmo assim sobrar, não liga.
    pub fn quem_segura(&self, numero: u32) -> Option<u32> {
        let espera = self.transacao(numero)?.espera.as_ref()?;
        let donos = self.donos(numero, |s| s.mesma(espera));
        match donos.as_slice() {
            [] => None,
            [um] => Some(*um),
            _ => {
                let pagina = espera.pagina?;
                let na_pagina = self.donos(numero, |s| s.mesma(espera) && s.pagina == Some(pagina));
                match na_pagina.as_slice() {
                    [um] => Some(*um),
                    _ if espera.heaps.is_empty() => None,
                    _ => {
                        let no_registro = self.donos(numero, |s| {
                            s.mesma(espera)
                                && s.pagina == Some(pagina)
                                && s.heaps.iter().any(|h| espera.heaps.contains(h))
                        });
                        match no_registro.as_slice() {
                            [um] => Some(*um),
                            _ => None,
                        }
                    }
                }
            }
        }
    }

    /// Os números das outras transações que seguram alguma trava que `cai` aceita.
    fn donos(&self, numero: u32, cai: impl Fn(&Trava) -> bool) -> Vec<u32> {
        self.transacoes.iter().filter(|t| t.numero != numero && t.segura.iter().any(&cai)).map(|t| t.numero).collect()
    }
}

/// Em que parte do bloco de uma transação estamos: as linhas de trava caem na seção certa.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Parte {
    Nenhuma,
    /// O cabeçalho `TRANSACTION`, o `thread id` e o SQL.
    Info,
    /// `HOLDS THE LOCK(S)`: travas seguradas pela transação do bloco.
    Segura,
    /// `WAITING FOR THIS LOCK TO BE GRANTED`: a trava que o bloco espera.
    Espera,
    /// `CONFLICTING WITH` (MariaDB): a trava que o bloco espera está com outra transação.
    Conflito,
}

/// A trava lida por último, para a linha `Record lock, heap no N` que vem logo depois dela.
#[derive(Clone, Copy)]
enum Ultima {
    Nenhuma,
    /// Uma trava ainda sem dono, pelo índice em `sem_dono`.
    Sem(usize),
    /// A espera de um bloco, pelo índice em `transacoes`.
    Espera(usize),
}

/// Lê a seção `LATEST DETECTED DEADLOCK`. `None` quando não há nenhuma transação no texto (vazio, cortado
/// antes da primeira, ou de outro formato). Com transações, devolve o que deu para ler.
pub fn le_deadlock(texto: &str) -> Option<Deadlock> {
    let mut d = Deadlock::default();
    // o bloco aberto, como posição em `d.transacoes`
    let mut atual: Option<usize> = None;
    let mut parte = Parte::Nenhuma;
    // depois do `thread id`, as linhas são o SQL, até o próximo cabeçalho
    let mut sql_aberto = false;
    let mut ultima = Ultima::Nenhuma;
    // travas sem dono ainda: (trx id da linha, número da seção de reserva, trava). O dono sai do `trx id`
    // da linha, que pode vir só depois no texto; na falta dele, a seção `HOLDS` diz de quem é.
    let mut sem_dono: Vec<(Option<u64>, Option<u32>, Trava)> = vec![];
    let linhas: Vec<&str> = texto.lines().collect();
    for (i, &linha) in linhas.iter().enumerate() {
        let l = linha.trim();
        // o corte só mexe na última linha: ela só vale se o texto terminar em quebra de linha ou se for um
        // cabeçalho inteiro. Assim um número cortado (`thread id 1` de `12`) não vira dado.
        if i + 1 == linhas.len() && !texto.ends_with('\n') && !cabecalho_completo(l) {
            break;
        }
        if let Some(resto) = l.strip_prefix("***") {
            let resto = resto.trim();
            // dentro do SQL, um `***` que não é cabeçalho (um comentário, por exemplo) é SQL
            if sql_aberto && !e_cabecalho(resto) {
                if let Some(j) = atual {
                    acrescenta_sql(&mut d.transacoes[j], linha);
                }
                continue;
            }
            sql_aberto = false;
            ultima = Ultima::Nenhuma;
            if let Some((n, depois)) = entre_parenteses(resto) {
                parte = match depois {
                    "TRANSACTION:" => {
                        atual = Some(indice_de(&mut d.transacoes, n));
                        Parte::Info
                    }
                    "HOLDS THE LOCK(S):" => {
                        atual = Some(indice_de(&mut d.transacoes, n));
                        Parte::Segura
                    }
                    "WAITING FOR THIS LOCK TO BE GRANTED:" => {
                        atual = Some(indice_de(&mut d.transacoes, n));
                        Parte::Espera
                    }
                    _ => Parte::Nenhuma,
                };
            } else if let Some(depois) = resto.strip_prefix("WE ROLL BACK TRANSACTION") {
                d.desfeita = entre_parenteses(depois.trim()).map(|(n, _)| n);
                parte = Parte::Nenhuma;
            } else if resto == "WAITING FOR THIS LOCK TO BE GRANTED:" {
                // MariaDB: sem número, a espera é do bloco aberto
                parte = if atual.is_some() { Parte::Espera } else { Parte::Nenhuma };
            } else if resto == "CONFLICTING WITH:" {
                parte = Parte::Conflito;
            } else {
                parte = Parte::Nenhuma;
            }
            continue;
        }
        // antes da primeira transação, a linha pode ser o cabeçalho com data e hora
        if d.transacoes.is_empty() {
            if d.quando.is_none() {
                d.quando = data_hora(l);
            }
            continue;
        }
        match (parte, atual) {
            (Parte::Info, Some(i)) => {
                let t = &mut d.transacoes[i];
                if sql_aberto {
                    acrescenta_sql(t, linha);
                } else if let Some(resto) = l.split("thread id ").nth(1) {
                    // `MySQL thread id 12, OS thread handle ...`: o SQL vem nas linhas seguintes
                    t.thread = digitos(resto);
                    sql_aberto = true;
                } else if let Some(resto) = l.strip_prefix("TRANSACTION ") {
                    let (trx, ativa) = info_transacao(resto);
                    t.trx_id = trx;
                    t.ativa_s = ativa;
                }
            }
            (Parte::Segura | Parte::Espera | Parte::Conflito, _)
                if l.starts_with("RECORD LOCKS") || l.starts_with("TABLE LOCK") =>
            {
                let (trava, trx) = le_trava(l);
                ultima = match (parte, atual) {
                    (Parte::Segura, Some(j)) => {
                        sem_dono.push((trx, Some(d.transacoes[j].numero), trava));
                        Ultima::Sem(sem_dono.len() - 1)
                    }
                    (Parte::Espera, Some(j)) if d.transacoes[j].espera.is_none() => {
                        d.transacoes[j].espera = Some(trava);
                        Ultima::Espera(j)
                    }
                    (Parte::Conflito, _) => {
                        sem_dono.push((trx, None, trava));
                        Ultima::Sem(sem_dono.len() - 1)
                    }
                    _ => Ultima::Nenhuma,
                };
            }
            (Parte::Segura | Parte::Espera | Parte::Conflito, _) if l.starts_with("Record lock, heap no") => {
                if let Some(heap) = l.strip_prefix("Record lock, heap no").and_then(digitos) {
                    match ultima {
                        Ultima::Sem(k) => sem_dono[k].2.heaps.push(heap),
                        Ultima::Espera(j) => {
                            if let Some(espera) = d.transacoes[j].espera.as_mut() {
                                espera.heaps.push(heap);
                            }
                        }
                        Ultima::Nenhuma => {}
                    }
                }
            }
            _ => {}
        }
    }
    for (trx, numero, trava) in sem_dono {
        let dono = match (trx, numero) {
            (Some(id), _) => d.transacoes.iter_mut().find(|t| t.trx_id == Some(id)),
            (None, Some(n)) => d.transacoes.iter_mut().find(|t| t.numero == n),
            (None, None) => None,
        };
        if let Some(t) = dono {
            t.segura.push(trava);
        }
    }
    if d.transacoes.is_empty() {
        return None;
    }
    for t in &mut d.transacoes {
        t.sql = t.sql.take().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    }
    Some(d)
}

/// A posição do bloco `numero` em `transacoes`; cria o bloco se o texto ainda não o trouxe.
fn indice_de(transacoes: &mut Vec<Transacao>, numero: u32) -> usize {
    match transacoes.iter().position(|t| t.numero == numero) {
        Some(i) => i,
        None => {
            transacoes.push(Transacao { numero, ..Transacao::default() });
            transacoes.len() - 1
        }
    }
}

/// Acrescenta uma linha ao SQL do bloco, sem o espaço do fim.
fn acrescenta_sql(t: &mut Transacao, linha: &str) {
    t.sql = Some(match t.sql.take() {
        Some(sql) => format!("{sql}\n{}", linha.trim_end()),
        None => linha.trim_end().to_string(),
    });
}

/// Um dos cabeçalhos do servidor, sem o `***` (`(1) TRANSACTION:`, `CONFLICTING WITH:`...). Um `***` que
/// não é um destes é SQL ou comentário.
fn e_cabecalho(resto: &str) -> bool {
    if matches!(resto, "WAITING FOR THIS LOCK TO BE GRANTED:" | "CONFLICTING WITH:") {
        return true;
    }
    if let Some((_, depois)) = entre_parenteses(resto) {
        return matches!(depois, "TRANSACTION:" | "HOLDS THE LOCK(S):" | "WAITING FOR THIS LOCK TO BE GRANTED:");
    }
    resto.strip_prefix("WE ROLL BACK TRANSACTION").is_some_and(|d| entre_parenteses(d.trim()).is_some())
}

/// Uma linha `*** …` que é um cabeçalho inteiro (não um pedaço cortado nem um comentário).
fn cabecalho_completo(l: &str) -> bool {
    l.strip_prefix("***").is_some_and(|resto| e_cabecalho(resto.trim()))
}

/// `(2) resto`: o número entre parênteses e o que vem depois dele.
fn entre_parenteses(s: &str) -> Option<(u32, &str)> {
    let (numero, depois) = s.strip_prefix('(')?.split_once(')')?;
    Some((numero.trim().parse().ok()?, depois.trim()))
}

/// Os dígitos no começo de `s` (depois de espaços), como número. `None` se não começam com dígito.
fn digitos(s: &str) -> Option<u64> {
    let d: String = s.trim_start().chars().take_while(char::is_ascii_digit).collect();
    d.parse().ok()
}

/// O número que vem depois de `marca` em `s`, como `space id 58` ou `page no 3`.
fn numero_depois(s: &str, marca: &str) -> Option<u64> {
    let i = s.find(marca)?;
    digitos(&s[i + marca.len()..])
}

/// `421, ACTIVE 5 sec starting index read` (sem o `TRANSACTION `): o id da transação e há quantos
/// segundos ela está ativa. `ACTIVE (PREPARED) 5 sec` também conta.
fn info_transacao(resto: &str) -> (Option<u64>, Option<u64>) {
    let (id, depois) = resto.split_once(',').unwrap_or((resto, ""));
    let ativa = depois.trim().strip_prefix("ACTIVE ").map(|r| r.trim_start_matches("(PREPARED)").trim_start());
    let ativa = ativa.and_then(|r| {
        let mut partes = r.split_whitespace();
        let segundos = partes.next()?.parse().ok()?;
        (partes.next()? == "sec").then_some(segundos)
    });
    (id.trim().parse().ok(), ativa)
}

/// Uma linha de trava: `RECORD LOCKS space id 58 page no 3 n bits 72 index PRIMARY of table `demo`.`conta`
/// trx id 422 lock_mode X waiting`, ou `TABLE LOCK table `demo`.`conta` trx id 422 lock mode IX`. Devolve a
/// trava e o `trx id` do dono. Um pedaço que faltar na linha fica `None`.
fn le_trava(l: &str) -> (Trava, Option<u64>) {
    let (antes, depois) = l.split_once("trx id ").unwrap_or((l, ""));
    let mut trava = Trava::default();
    if let Some(i) = antes.find("index ") {
        let resto = &antes[i + "index ".len()..];
        let nome = resto.find(" of ").map_or(resto, |j| &resto[..j]).trim().trim_matches('`');
        trava.indice = (!nome.is_empty()).then(|| nome.to_string());
    }
    if let Some(i) = antes.find("table `") {
        trava.tabela = nome_tabela(&antes[i + "table ".len()..]);
    }
    trava.pagina = numero_depois(antes, "space id ").zip(numero_depois(antes, "page no "));
    let modo = depois.split_once("lock_mode ").or_else(|| depois.split_once("lock mode ")).map(|(_, m)| m);
    trava.modo = modo
        .map(|m| m.trim().strip_suffix("waiting").unwrap_or(m).trim())
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    (trava, digitos(depois))
}

/// `` `banco`.`tabela` `` (com crases, como no texto) vira `banco.tabela`.
fn nome_tabela(s: &str) -> Option<String> {
    let (banco, resto) = identificador(s)?;
    let (tabela, _) = identificador(resto.strip_prefix('.')?)?;
    Some(format!("{banco}.{tabela}"))
}

/// Um identificador entre crases: `` `a``b` `` é `a`b`. Devolve o nome e o que vem depois da crase final.
fn identificador(s: &str) -> Option<(String, &str)> {
    let s = s.strip_prefix('`')?;
    let mut nome = String::new();
    let mut indices = s.char_indices();
    while let Some((i, c)) = indices.next() {
        if c != '`' {
            nome.push(c);
        } else if s[i + 1..].starts_with('`') {
            nome.push('`');
            indices.next();
        } else {
            return Some((nome, &s[i + 1..]));
        }
    }
    None
}

/// Data e hora do cabeçalho do deadlock (`2026-12-22 10:00:00`); a hora pode ter um dígito só.
fn data_hora(l: &str) -> Option<String> {
    let mut partes = l.split_whitespace();
    let (data, hora) = (partes.next()?, partes.next()?);
    let data_ok = {
        let p: Vec<&str> = data.split('-').collect();
        p.len() == 3 && p[0].len() == 4 && p.iter().all(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit()))
    };
    let hora_ok = {
        let p: Vec<&str> = hora.split(':').collect();
        p.len() == 3 && p.iter().all(|x| (1..=2).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit()))
    };
    (data_ok && hora_ok).then(|| format!("{data} {hora}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MySQL 8.0 (o 8.4 escreve igual): duas transações que esperam uma pela trava da outra. Dados sintéticos.
    const MYSQL: &str = "2026-12-22 10:00:00 0x7f3a1c0b8700
*** (1) TRANSACTION:
TRANSACTION 421, ACTIVE 5 sec starting index read
mysql tables in use 1, locked 1
LOCK WAIT 2 lock struct(s), heap size 1128, 1 row lock(s)
MySQL thread id 12, OS thread handle 139871234567, query id 345 localhost app updating
UPDATE conta SET saldo = saldo - 10 WHERE id = 1
*** (1) HOLDS THE LOCK(S):
RECORD LOCKS space id 58 page no 3 n bits 72 index ix_conta_cliente of table `demo`.`conta` trx id 421 lock_mode X
Record lock, heap no 2 PHYSICAL RECORD: n_fields 3; compact format; info bits 0
*** (1) WAITING FOR THIS LOCK TO BE GRANTED:
RECORD LOCKS space id 58 page no 4 n bits 80 index PRIMARY of table `demo`.`conta` trx id 421 lock_mode X locks rec but not gap waiting
Record lock, heap no 5 PHYSICAL RECORD: n_fields 6; compact format; info bits 0
*** (2) TRANSACTION:
TRANSACTION 422, ACTIVE 3 sec starting index read
mysql tables in use 1, locked 1
3 lock struct(s), heap size 1128, 2 row lock(s)
MySQL thread id 13, OS thread handle 139871234999, query id 346 localhost app updating
UPDATE conta SET saldo = saldo + 5 WHERE id = 2
*** (2) HOLDS THE LOCK(S):
RECORD LOCKS space id 58 page no 4 n bits 80 index PRIMARY of table `demo`.`conta` trx id 422 lock_mode X locks rec but not gap
*** (2) WAITING FOR THIS LOCK TO BE GRANTED:
RECORD LOCKS space id 58 page no 3 n bits 72 index ix_conta_cliente of table `demo`.`conta` trx id 422 lock_mode X waiting
*** WE ROLL BACK TRANSACTION (2)
";

    /// MariaDB: a espera do bloco (1) vem sem número, e a trava que ela espera aparece em `CONFLICTING WITH`
    /// com o `trx id` de quem a segura. O bloco (2) faz o mesmo ao contrário: a trava que ele espera está com
    /// a (1). Dados sintéticos.
    const MARIADB: &str = "2026-12-22 11:30:00 0x7f00aa10
*** (1) TRANSACTION:
TRANSACTION 1234, ACTIVE 4 sec starting index read
mysql tables in use 1, locked 1
2 lock struct(s), heap size 1128, 1 row lock(s), undo log entries 1
MariaDB thread id 5, OS thread handle 140000, query id 40 localhost app Updating
UPDATE pedido SET status = 2 WHERE id = 7
*** WAITING FOR THIS LOCK TO BE GRANTED:
RECORD LOCKS space id 12 page no 4 n bits 72 index PRIMARY of table `demo`.`pedido` trx id 1234 lock_mode X locks rec but not gap waiting
Record lock, heap no 2 PHYSICAL RECORD: n_fields 7; compact format; info bits 0
*** CONFLICTING WITH:
RECORD LOCKS space id 12 page no 4 n bits 72 index PRIMARY of table `demo`.`pedido` trx id 1235 lock_mode S locks rec but not gap
Record lock, heap no 2 PHYSICAL RECORD: n_fields 7; compact format; info bits 0
*** (2) TRANSACTION:
TRANSACTION 1235, ACTIVE 2 sec starting index read
mysql tables in use 1, locked 1
2 lock struct(s), heap size 1128, 1 row lock(s), undo log entries 1
MariaDB thread id 6, OS thread handle 140001, query id 41 localhost app Updating
UPDATE pedido SET status = 3 WHERE id = 7
*** WAITING FOR THIS LOCK TO BE GRANTED:
RECORD LOCKS space id 12 page no 4 n bits 72 index PRIMARY of table `demo`.`pedido` trx id 1235 lock_mode X locks rec but not gap waiting
Record lock, heap no 2 PHYSICAL RECORD: n_fields 7; compact format; info bits 0
*** CONFLICTING WITH:
RECORD LOCKS space id 12 page no 4 n bits 72 index PRIMARY of table `demo`.`pedido` trx id 1234 lock_mode S locks rec but not gap
Record lock, heap no 2 PHYSICAL RECORD: n_fields 7; compact format; info bits 0
*** WE ROLL BACK TRANSACTION (1)
";

    fn sem_erro(texto: &str) -> Deadlock {
        le_deadlock(texto).expect("o texto tem transações")
    }

    fn trava(tabela: &str, indice: Option<&str>, modo: &str) -> Trava {
        Trava {
            tabela: Some(tabela.into()),
            indice: indice.map(String::from),
            modo: Some(modo.into()),
            ..Trava::default()
        }
    }

    /// Um bloco de transação: `TRANSACTION`, o SQL e, se vier, a trava que ela segura (`pagina`, `heap`).
    fn bloco(numero: u32, trx: u32, segura: Option<(u32, u32)>) -> String {
        let segurada = match segura {
            Some((pagina, heap)) => format!(
                "*** ({numero}) HOLDS THE LOCK(S):\nRECORD LOCKS space id 9 page no {pagina} n bits 8 index PRIMARY of table `demo`.`t` trx id {trx} lock_mode X\nRecord lock, heap no {heap} PHYSICAL RECORD: n_fields 2; compact format; info bits 0\n"
            ),
            None => String::new(),
        };
        format!(
            "*** ({numero}) TRANSACTION:\nTRANSACTION {trx}, ACTIVE 1 sec\nMySQL thread id {numero}, query id 1 h app updating\nUPDATE t SET a = 1\n{segurada}"
        )
    }

    /// A espera de um bloco: o registro (`pagina`, `heap`) do PRIMARY da tabela `demo`.`t`.
    fn espera(numero: u32, trx: u32, pagina: u32, heap: u32) -> String {
        format!(
            "*** ({numero}) WAITING FOR THIS LOCK TO BE GRANTED:\nRECORD LOCKS space id 9 page no {pagina} n bits 8 index PRIMARY of table `demo`.`t` trx id {trx} lock_mode X waiting\nRecord lock, heap no {heap} PHYSICAL RECORD: n_fields 2; compact format; info bits 0\n"
        )
    }

    #[test]
    fn mysql_le_cabecalho_transacoes_travas_e_desfeita() {
        let d = sem_erro(MYSQL);
        assert_eq!(d.quando.as_deref(), Some("2026-12-22 10:00:00"));
        assert_eq!(d.desfeita, Some(2));
        assert_eq!(d.transacoes.len(), 2);
        let um = d.transacao(1).unwrap();
        assert_eq!((um.thread, um.ativa_s), (Some(12), Some(5)));
        assert_eq!(um.sql.as_deref(), Some("UPDATE conta SET saldo = saldo - 10 WHERE id = 1"));
        assert_eq!(
            um.segura,
            [Trava { pagina: Some((58, 3)), heaps: vec![2], ..trava("demo.conta", Some("ix_conta_cliente"), "X") }]
        );
        assert_eq!(
            um.espera,
            Some(Trava {
                pagina: Some((58, 4)),
                heaps: vec![5],
                ..trava("demo.conta", Some("PRIMARY"), "X locks rec but not gap")
            })
        );
        let dois = d.transacao(2).unwrap();
        assert_eq!((dois.thread, dois.ativa_s), (Some(13), Some(3)));
        assert_eq!(dois.segura.len(), 1);
        assert_eq!(dois.segura[0].indice.as_deref(), Some("PRIMARY"));
    }

    #[test]
    fn mysql_liga_so_quem_segura_a_trava_esperada() {
        let d = sem_erro(MYSQL);
        // (1) espera o PRIMARY, que (2) segura; (2) espera o ix_conta_cliente, que (1) segura
        assert_eq!(d.quem_segura(1), Some(2));
        assert_eq!(d.quem_segura(2), Some(1));
        assert_eq!(d.quem_segura(3), None);
    }

    #[test]
    fn mariadb_atribui_a_trava_em_conflito_ao_dono_pelo_trx_id() {
        let d = sem_erro(MARIADB);
        assert_eq!(d.quando.as_deref(), Some("2026-12-22 11:30:00"));
        assert_eq!(d.desfeita, Some(1));
        // a trava de cada `CONFLICTING WITH` é da transação cujo trx id ela traz, e não do bloco em que aparece
        let segura_um = [Trava {
            pagina: Some((12, 4)),
            heaps: vec![2],
            ..trava("demo.pedido", Some("PRIMARY"), "S locks rec but not gap")
        }];
        assert_eq!(d.transacao(1).unwrap().segura, segura_um);
        assert_eq!(d.transacao(2).unwrap().segura, segura_um);
        let espera_um = d.transacao(1).unwrap().espera.as_ref().unwrap();
        assert_eq!(espera_um.indice.as_deref(), Some("PRIMARY"));
        assert_eq!(espera_um.heaps, [2]);
        // as duas esperam uma pela outra: cada uma liga à que segura a trava que espera
        assert_eq!(d.quem_segura(1), Some(2));
        assert_eq!(d.quem_segura(2), Some(1));
    }

    #[test]
    fn trava_em_conflito_sem_dono_conhecido_e_descartada() {
        // o `trx id` 9999 não é de nenhuma transação do texto: a trava não vai para lugar nenhum
        let texto = MARIADB.replace(
            "trx id 1235 lock_mode S locks rec but not gap\n",
            "trx id 9999 lock_mode S locks rec but not gap\n",
        );
        let d = sem_erro(&texto);
        assert!(d.transacao(2).unwrap().segura.is_empty());
        // a trava que o bloco (2) recebeu em conflito, com o trx id 1234, continua com a (1)
        assert_eq!(d.transacao(1).unwrap().segura.len(), 1);
        assert_eq!(d.quem_segura(1), None);
    }

    #[test]
    fn tres_transacoes_desempatam_pela_pagina_e_pelo_heap() {
        // (2) e (3) seguram o PRIMARY da mesma página; (1) espera o registro de heap 3, que só (2) segura
        let texto = format!(
            "{}{}{}{}",
            bloco(1, 10, None),
            espera(1, 10, 4, 3),
            bloco(2, 11, Some((4, 3))),
            bloco(3, 12, Some((4, 9)))
        );
        assert_eq!(sem_erro(&texto).quem_segura(1), Some(2));
        // o mesmo, com (3) em outra página: a página sozinha já decide
        let outra_pagina = format!(
            "{}{}{}{}",
            bloco(1, 10, None),
            espera(1, 10, 4, 3),
            bloco(2, 11, Some((4, 3))),
            bloco(3, 12, Some((9, 3)))
        );
        assert_eq!(sem_erro(&outra_pagina).quem_segura(1), Some(2));
    }

    #[test]
    fn dois_donos_do_mesmo_registro_nao_ligam() {
        // dois segurando S no mesmo registro (página e heap iguais): a espera não sabe de quem é
        let texto = format!(
            "{}{}{}{}",
            bloco(1, 10, None),
            espera(1, 10, 4, 3),
            bloco(2, 11, Some((4, 3))),
            bloco(3, 12, Some((4, 3)))
        );
        let d = sem_erro(&texto);
        assert_eq!(d.quem_segura(1), None);
        assert_eq!(d.transacao(1).unwrap().espera.as_ref().unwrap().heaps, [3]);
    }

    #[test]
    fn ciclo_de_tres_na_mesma_pagina_liga_cada_espera_pelo_heap() {
        // A (heap 3), B (heap 5) e C (heap 7), todos na mesma página do PRIMARY:
        // (1) segura A e espera B; (2) segura B e espera C; (3) segura C e espera A
        let texto = format!(
            "{}{}{}{}{}{}",
            bloco(1, 10, Some((4, 3))),
            espera(1, 10, 4, 5),
            bloco(2, 11, Some((4, 5))),
            espera(2, 11, 4, 7),
            bloco(3, 12, Some((4, 7))),
            espera(3, 12, 4, 3)
        );
        let d = sem_erro(&texto);
        assert_eq!(d.quem_segura(1), Some(2));
        assert_eq!(d.quem_segura(2), Some(3));
        assert_eq!(d.quem_segura(3), Some(1));
    }

    #[test]
    fn espera_sem_quem_segura_nao_liga() {
        // (1) não tem `HOLDS`: a trava que (2) espera pode estar com (1), mas o texto não diz
        let texto = "*** (1) TRANSACTION:\nTRANSACTION 1, ACTIVE 1 sec\n*** (2) TRANSACTION:\nTRANSACTION 2, ACTIVE 1 sec\n*** (2) WAITING FOR THIS LOCK TO BE GRANTED:\nRECORD LOCKS space id 1 page no 1 n bits 8 index PRIMARY of table `demo`.`t` trx id 2 lock_mode X waiting\n";
        let d = sem_erro(texto);
        assert!(d.transacao(2).unwrap().espera.is_some());
        assert_eq!(d.quem_segura(2), None);
    }

    #[test]
    fn trava_de_tabela_nao_tem_indice() {
        let texto = "*** (1) TRANSACTION:\nTRANSACTION 1, ACTIVE 1 sec\n*** (1) WAITING FOR THIS LOCK TO BE GRANTED:\nTABLE LOCK table `demo`.`conta` trx id 1 lock mode IX waiting\n";
        let espera = sem_erro(texto).transacao(1).unwrap().espera.clone();
        assert_eq!(
            espera,
            Some(Trava { tabela: Some("demo.conta".into()), modo: Some("IX".into()), ..Trava::default() })
        );
    }

    #[test]
    fn tabela_ou_indice_diferentes_nao_ligam() {
        let texto = "*** (1) TRANSACTION:\nTRANSACTION 1, ACTIVE 1 sec\n*** (1) WAITING FOR THIS LOCK TO BE GRANTED:\nRECORD LOCKS space id 1 page no 1 n bits 8 index PRIMARY of table `demo`.`a` trx id 1 lock_mode X waiting\n*** (2) TRANSACTION:\nTRANSACTION 2, ACTIVE 1 sec\n*** (2) HOLDS THE LOCK(S):\nRECORD LOCKS space id 1 page no 1 n bits 8 index ix_outro of table `demo`.`a` trx id 2 lock_mode X\nRECORD LOCKS space id 1 page no 1 n bits 8 index PRIMARY of table `demo`.`b` trx id 2 lock_mode X\n";
        assert_eq!(sem_erro(texto).quem_segura(1), None);
    }

    #[test]
    fn sql_com_varias_linhas_acentos_e_linha_em_branco() {
        let texto = "*** (1) TRANSACTION:\nTRANSACTION 1, ACTIVE 1 sec\nMySQL thread id 7, query id 9 h app updating\nSELECT nome   \n\nFROM clientes\nWHERE nome = 'José'\n*** WE ROLL BACK TRANSACTION (1)\n";
        let d = sem_erro(texto);
        assert_eq!(d.transacao(1).unwrap().sql.as_deref(), Some("SELECT nome\n\nFROM clientes\nWHERE nome = 'José'"));
        assert_eq!(d.desfeita, Some(1));
    }

    #[test]
    fn asteriscos_dentro_do_sql_nao_fecham_a_instrucao() {
        // um comentário com `***` no começo da linha é SQL; só um cabeçalho do servidor fecha o SQL
        let texto = "*** (1) TRANSACTION:\nTRANSACTION 1, ACTIVE 1 sec\nMySQL thread id 7, query id 9 h app updating\n/*****\n * nota\n *****/\nUPDATE t SET a = 1\n*** WE ROLL BACK TRANSACTION (1)\n";
        let d = sem_erro(texto);
        assert_eq!(d.transacao(1).unwrap().sql.as_deref(), Some("/*****\n * nota\n *****/\nUPDATE t SET a = 1"));
        assert_eq!(d.desfeita, Some(1));
    }

    #[test]
    fn sem_transacao_nao_ha_deadlock() {
        assert_eq!(le_deadlock(""), None);
        assert_eq!(le_deadlock("texto qualquer\nsem marcas do servidor\n"), None);
        // só o cabeçalho, sem transação: nada a desenhar
        assert_eq!(le_deadlock("2026-12-22 10:00:00 0x1\n"), None);
    }

    #[test]
    fn cabecalho_so_com_o_bloco_devolve_o_que_deu_para_ler() {
        let d = sem_erro("*** (1) TRANSACTION:\n");
        assert_eq!(d.transacoes, [Transacao { numero: 1, ..Transacao::default() }]);
        assert_eq!((d.quando, d.desfeita), (None, None));
    }

    #[test]
    fn formatos_de_cabecalho_e_de_modo_toleram_variacoes() {
        let texto = "2026-12-22 9:05:00 0x1\n*** (1) TRANSACTION:\nTRANSACTION 1, ACTIVE (PREPARED) 3 sec\nMySQL thread id 4, query id 2 h app\nSELECT 1\n*** (1) WAITING FOR THIS LOCK TO BE GRANTED:\nRECORD LOCKS space id 2 page no 3 n bits 8 index `PRIMARY` of table `demo`.`t` trx id 1 lock mode S waiting\n";
        let d = sem_erro(texto);
        assert_eq!(d.quando.as_deref(), Some("2026-12-22 9:05:00"));
        let um = d.transacao(1).unwrap();
        assert_eq!(um.ativa_s, Some(3));
        assert_eq!(um.sql.as_deref(), Some("SELECT 1"));
        let espera = um.espera.as_ref().unwrap();
        assert_eq!((espera.indice.as_deref(), espera.modo.as_deref()), (Some("PRIMARY"), Some("S")));
    }

    #[test]
    fn crase_dentro_do_nome_da_tabela() {
        assert_eq!(nome_tabela("`pedido``x`.`t`").as_deref(), Some("pedido`x.t"));
        assert_eq!(nome_tabela("`demo`"), None);
        assert_eq!(nome_tabela("demo.t"), None);
    }

    #[test]
    fn texto_cortado_so_mostra_o_que_esta_inteiro() {
        // em qualquer corte, o que sobra é igual ao do texto inteiro ou não existe: nada é chutado
        for texto in [MYSQL, MARIADB] {
            let completo = sem_erro(texto);
            for (i, _) in texto.char_indices() {
                let Some(parcial) = le_deadlock(&texto[..i]) else { continue };
                assert!(parcial.quando.is_none() || parcial.quando == completo.quando, "corte {i}");
                assert!(parcial.desfeita.is_none() || parcial.desfeita == completo.desfeita, "corte {i}");
                for t in &parcial.transacoes {
                    let inteira = completo.transacao(t.numero).expect("transação do texto inteiro");
                    assert!(t.thread.is_none() || t.thread == inteira.thread, "corte {i}: {t:?}");
                    assert!(t.ativa_s.is_none() || t.ativa_s == inteira.ativa_s, "corte {i}: {t:?}");
                    let sql_ok = t.sql.as_ref().is_none_or(|sql| {
                        inteira.sql.as_ref().is_some_and(|inteiro| inteiro.starts_with(sql.as_str()))
                    });
                    assert!(sql_ok, "corte {i}: SQL inventado {t:?}");
                    let todas: Vec<&Trava> = inteira.segura.iter().chain(inteira.espera.iter()).collect();
                    for trava in t.segura.iter().chain(t.espera.iter()) {
                        let existe = todas
                            .iter()
                            .any(|b| trava.tabela == b.tabela && trava.indice == b.indice && trava.modo == b.modo);
                        assert!(existe, "corte {i}: trava inventada {trava:?}");
                    }
                }
            }
        }
        // sem a linha do rollback, a desfeita não é chutada
        let sem_desfeita = MYSQL.replace("*** WE ROLL BACK TRANSACTION (2)\n", "");
        assert_eq!(sem_erro(&sem_desfeita).desfeita, None);
    }

    #[test]
    fn thread_cortado_no_meio_do_numero_nao_vira_outro_numero() {
        // o texto termina em `thread id 1`: o 2 de `12` não existe, então o thread fica vazio
        let texto = "*** (1) TRANSACTION:\nTRANSACTION 1, ACTIVE 1 sec\nMySQL thread id 1";
        assert_eq!(sem_erro(texto).transacao(1).unwrap().thread, None);
        // com a quebra de linha, o número está inteiro
        let inteiro = format!("{texto}2, query id 1\n");
        assert_eq!(sem_erro(&inteiro).transacao(1).unwrap().thread, Some(12));
    }
}
