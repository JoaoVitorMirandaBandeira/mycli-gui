//! Cursor de leitura que consome um único resultado do protocolo MySQL sob demanda.
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Seek, Write};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Instant;

use async_channel::{Receiver, Sender};
use mysql::prelude::Queryable as _;

use crate::{ConnInfo, DbError, DbResult, ResultSet, Row, Session, kill_query};

const PAGE_ROWS: usize = 500;
const PAGE_BYTES: usize = 2 * 1024 * 1024;

fn io_error(error: impl std::fmt::Display) -> DbError {
    DbError::Edit(format!("Não foi possível armazenar o resultado temporário: {error}"))
}

#[derive(Clone)]
pub(crate) struct Cancel {
    info: Arc<ConnInfo>,
    state: Arc<Mutex<CancelState>>,
}

#[derive(Default)]
struct CancelState {
    cancelled: bool,
    running: Option<u32>,
}

impl Cancel {
    pub(crate) fn new(info: Arc<ConnInfo>) -> Self {
        Self { info, state: Arc::default() }
    }

    pub(crate) fn begin(&self, id: u32) -> DbResult<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.cancelled {
            return Err(DbError::Cancelled);
        }
        state.running = Some(id);
        Ok(())
    }

    pub(crate) fn end(&self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).running = None;
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).cancelled
    }

    pub(crate) fn stop(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.cancelled = true;
        if let Some(id) = state.running.take() {
            let info = self.info.clone();
            _ = std::thread::Builder::new().name("mygui-cancel-query".into()).spawn(move || {
                _ = kill_query(&info, id);
            });
        }
    }
}

#[derive(Debug)]
pub struct Page {
    pub offsets: Vec<u64>,
    pub more: bool,
}

pub struct OpenedPage {
    pub set: ResultSet,
    pub first: Page,
    pub rows: RowFile,
}

/// Arquivo anônimo por resultado. O cursor tem um descritor só para escrever e a grade tem
/// outro caminho de acesso, serializado pelo lock. Cada offset aponta para uma linha JSON.
pub struct RowFile {
    file: BufReader<File>,
}

impl RowFile {
    pub fn read(&mut self, offset: u64) -> DbResult<Row> {
        let position = self.file.stream_position().map_err(io_error)?;
        let delta = i64::try_from(i128::from(offset) - i128::from(position)).map_err(io_error)?;
        self.file.seek_relative(delta).map_err(io_error)?;
        let mut line = Vec::new();
        self.file.read_until(b'\n', &mut line).map_err(io_error)?;
        serde_json::from_slice(&line).map_err(io_error)
    }
}

type PageRequest = Sender<DbResult<Page>>;

pub struct PagedQuery {
    requests: mpsc::Sender<PageRequest>,
    cancel: Cancel,
    sql: String,
}

impl PagedQuery {
    pub fn open(info: Arc<ConnInfo>, sql: String) -> DbResult<(Self, Receiver<DbResult<OpenedPage>>)> {
        if !can_page(&sql) {
            return Err(DbError::Edit("Use Sob demanda com um SELECT de leitura, executado sozinho.".into()));
        }
        let (requests, pending) = mpsc::channel();
        let (initial, ready) = async_channel::bounded(1);
        let cancel = Cancel::new(info);
        let worker = cancel.clone();
        let query = sql.clone();
        std::thread::Builder::new()
            .name("mygui-result-cursor".into())
            .spawn(move || {
                let result = run_cursor(&worker, &query, &pending, &initial);
                worker.end();
                if let Err(error) = result {
                    _ = initial.try_send(Err(error));
                }
            })
            .map_err(io_error)?;
        Ok((Self { requests, cancel, sql }, ready))
    }

    pub fn next(&self) -> Receiver<DbResult<Page>> {
        let (reply, result) = async_channel::bounded(1);
        _ = self.requests.send(reply);
        result
    }

    pub fn count(&self) -> DbResult<(CountQuery, Receiver<DbResult<u64>>)> {
        CountQuery::start(self.cancel.info.clone(), &self.sql)
    }
}

impl Drop for PagedQuery {
    fn drop(&mut self) {
        self.cancel.stop();
    }
}

pub fn can_page(sql: &str) -> bool {
    mygui_core::sql::is_single_read_only(sql)
        && matches!(mygui_core::sql::production::verb(sql).as_deref(), Some("SELECT" | "TABLE" | "VALUES"))
}

fn run_cursor(
    control: &Cancel,
    sql: &str,
    requests: &mpsc::Receiver<PageRequest>,
    initial: &Sender<DbResult<OpenedPage>>,
) -> DbResult<()> {
    let start = Instant::now();
    let file = tempfile::NamedTempFile::new().map_err(io_error)?;
    let read = file.reopen().map_err(io_error)?;
    // Mantém só os descritores abertos. O nome some mesmo se o processo sair abruptamente.
    let write = file.into_file();
    let mut writer = BufWriter::new(write);
    let rows = RowFile { file: BufReader::new(read) };
    let mut session = Session::connect(&control.info)?;
    session.set_transaction_read_only()?;
    control.begin(session.connection_id())?;
    let id = session.connection_id();
    let mut result = session.conn()?.query_iter(sql)?;
    let Some(mut set) = result.iter() else { return Err(DbError::EmptyPlan) };
    let mut meta = ResultSet::from_columns(set.columns().as_ref());
    let mut offset = 0;
    let mut finished = false;
    let mut read_page = || -> DbResult<Page> {
        let mut offsets = Vec::with_capacity(PAGE_ROWS);
        let start = offset;
        while offsets.len() < PAGE_ROWS && offset - start < PAGE_BYTES as u64 {
            if control.cancelled() {
                return Err(DbError::Cancelled);
            }
            let Some(row) = set.next() else {
                finished = true;
                break;
            };
            let row = crate::value::row_cells(row?);
            let payload = serde_json::to_vec(&row).map_err(io_error)?;
            writer.write_all(&payload).and_then(|()| writer.write_all(b"\n")).map_err(io_error)?;
            offsets.push(offset);
            offset += payload.len() as u64 + 1;
        }
        writer.flush().map_err(io_error)?;
        Ok(Page { offsets, more: !finished })
    };
    let first = read_page();
    control.end();
    let mut more = first.as_ref().is_ok_and(|page| page.more);
    let sent = initial
        .send_blocking(first.map(|first| {
            meta.elapsed = start.elapsed();
            OpenedPage { set: meta, first, rows }
        }))
        .is_ok();
    if sent {
        while more {
            let Ok(reply) = requests.recv() else { break };
            let page = control.begin(id).and_then(|()| read_page());
            control.end();
            more = page.as_ref().is_ok_and(|page| page.more);
            if reply.send_blocking(page).is_err() {
                break;
            }
        }
    }
    // O Drop do driver drena a consulta inteira. O socket é descartado para terminar o
    // cursor sem buscar as páginas que o usuário não pediu.
    if !finished && kill_query(&control.info, id).is_err() {
        std::mem::forget(set);
        std::mem::forget(result);
    }
    Ok(())
}

pub struct CountQuery(Cancel);

impl CountQuery {
    fn start(info: Arc<ConnInfo>, sql: &str) -> DbResult<(Self, Receiver<DbResult<u64>>)> {
        let sql = mygui_core::sql::explain_target(sql).map_err(|error| DbError::Edit(error.0))?;
        let count_sql = format!("SELECT COUNT(*) FROM (\n{sql}\n) AS mygui_count");
        let cancel = Cancel::new(info);
        let worker = cancel.clone();
        let (reply, result) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("mygui-count-result".into())
            .spawn(move || {
                let total = (|| {
                    let mut session = Session::connect(&worker.info)?;
                    session.set_transaction_read_only()?;
                    worker.begin(session.connection_id())?;
                    session.conn()?.query_first(count_sql)?.ok_or(DbError::EmptyPlan)
                })();
                worker.end();
                _ = reply.try_send(total);
            })
            .map_err(io_error)?;
        Ok((Self(cancel), result))
    }
}

impl Drop for CountQuery {
    fn drop(&mut self) {
        self.0.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cursor_reads_until_requested_and_keeps_full_cells() {
        let Ok(dsn) = std::env::var("MYGUI_TEST_DSN") else { return };
        let info = Arc::new(ConnInfo::from_url(&dsn).unwrap());
        let sql = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000) \
                   SELECT i, REPEAT('é', 2000) AS full_text, NULL AS nil FROM n ORDER BY i LIMIT 1000";
        let (cursor, ready) = PagedQuery::open(info, sql.to_string()).unwrap();
        let mut first = ready.recv_blocking().unwrap().unwrap();
        assert!(!first.first.offsets.is_empty() && first.first.offsets.len() <= PAGE_ROWS);
        assert!(first.first.more);
        let row = first.rows.read(first.first.offsets[0]).unwrap();
        assert_eq!(row[0].as_deref(), Some("1"));
        assert_eq!(row[1].as_deref(), Some("é".repeat(2000).as_str()));
        assert_eq!(row[2], None);
        let (_count, total) = cursor.count().unwrap();
        assert_eq!(total.recv_blocking().unwrap().unwrap(), 1000);
        let mut seen = first.first.offsets.len();
        loop {
            let page = cursor.next().recv_blocking().unwrap().unwrap();
            for offset in page.offsets {
                seen += 1;
                let row = first.rows.read(offset).unwrap();
                assert_eq!(row[0].as_deref(), Some(seen.to_string().as_str()));
            }
            if !page.more {
                break;
            }
        }
        assert_eq!(seen, 1000);
        assert_eq!(first.rows.read(first.first.offsets[0]).unwrap()[0].as_deref(), Some("1"));
    }

    #[test]
    fn dropping_count_interrupts_the_server_statement() {
        let Ok(dsn) = std::env::var("MYGUI_TEST_DSN") else { return };
        let info = Arc::new(ConnInfo::from_url(&dsn).unwrap());
        let mut admin = Session::connect(&info).unwrap();
        let (count, answer) = CountQuery::start(info, "SELECT 1 WHERE SLEEP(30)=0").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let running: Option<u64> = admin.conn().unwrap().query_first(
                "SELECT COUNT(*) FROM information_schema.processlist WHERE id <> CONNECTION_ID() AND info LIKE '%SLEEP(30)%'",
            ).unwrap();
            if running == Some(1) {
                break;
            }
            assert!(Instant::now() < deadline, "a contagem não chegou ao servidor");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(count);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if answer.try_recv().is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "o servidor não interrompeu a contagem");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
