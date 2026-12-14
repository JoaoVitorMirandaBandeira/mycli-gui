use std::io::BufWriter;
use std::path::Path;

use mygui_core::export::{Format, Sheet, UpdateSpec, Writer};
use mysql::prelude::Queryable as _;

use super::{Progress, io_error, output_file};
use crate::{ConnInfo, DbError, DbResult, ResultSet, Session, kill_query, paging, value::row_cells};

pub struct QueryExport {
    pub sql: String,
    pub format: Format,
    pub table: String,
    pub column: usize,
    pub update: Option<UpdateSpec>,
    pub expected_columns: Vec<String>,
}

pub fn export_query(info: &ConnInfo, request: &QueryExport, path: &Path, progress: &Progress) -> DbResult<u64> {
    if !paging::can_page(&request.sql) {
        return Err(DbError::Edit("A exportação integral exige uma única consulta de leitura.".into()));
    }
    progress.check()?;
    let distinct = if request.format == Format::InList { Some(distinct_index()?) } else { None };
    let mut file = output_file(path).map_err(io_error)?;
    let mut session = Session::connect(info)?;
    session.set_transaction_read_only()?;
    let id = session.connection_id();
    progress.cancel.begin(id)?;
    let written = (|| {
        let mut result = session.conn()?.query_iter(&request.sql)?;
        let exported = (|| {
            let mut set = result.iter().ok_or(DbError::EmptyPlan)?;
            let written = (|| -> DbResult<u64> {
                let meta = ResultSet::from_columns(set.columns().as_ref());
                if let Some(spec) = &request.update
                    && (meta.columns != request.expected_columns
                        || meta
                            .origins
                            .iter()
                            .any(|col| col.db != spec.db || col.org_table != spec.table || col.name != col.org_name))
                {
                    return Err(DbError::Edit("As colunas da consulta mudaram. Execute a consulta novamente.".into()));
                }
                let sheet = Sheet {
                    columns: &meta.columns,
                    numeric: &meta.numeric,
                    table: &request.table,
                    column: request.column,
                };
                let mut seen = distinct
                    .as_ref()
                    .map(|db| db.prepare("INSERT OR IGNORE INTO seen VALUES (?)"))
                    .transpose()
                    .map_err(io_error)?;
                let mut count = 0;
                let mut writer = Writer::new(
                    BufWriter::new(file.as_file_mut()),
                    request.format,
                    &sheet,
                    request.update.as_ref(),
                    false,
                )
                .map_err(io_error)?;
                for row in set.by_ref() {
                    progress.check()?;
                    let row = row_cells(row?);
                    let cells = row.iter().map(|value| value.as_deref()).collect::<Vec<_>>();
                    if let Some(seen) = &mut seen {
                        if let Some(Some(value)) = cells.get(request.column)
                            && seen.execute([value]).map_err(io_error)? != 0
                        {
                            writer.row(&cells).map_err(io_error)?;
                        }
                    } else {
                        writer.row(&cells).map_err(io_error)?;
                    }
                    count += 1;
                    progress.update(count);
                }
                writer.finish().map_err(io_error)?;
                Ok(count)
            })();
            if written.is_err() && kill_query(info, id).is_err() {
                // Evita que o Drop drene um resultado que não será mais usado.
                std::mem::forget(set);
            }
            written
        })();
        if exported.is_err() {
            // A sessão e o socket são descartados logo abaixo.
            std::mem::forget(result);
        }
        exported
    })();
    progress.cancel.end();
    let count = written?;
    progress.check()?;
    file.persist(path).map_err(io_error)?;
    Ok(count)
}

// Base SQLite temporária para a lista IN integral. O cache é limitado e o índice pode
// crescer em disco, mantendo apenas uma linha da consulta na memória.
fn distinct_index() -> DbResult<rusqlite::Connection> {
    let db = rusqlite::Connection::open("").map_err(io_error)?;
    db.execute_batch(
        "PRAGMA temp_store = FILE; PRAGMA cache_size = -1024; PRAGMA journal_mode = OFF;
         CREATE TABLE seen (value TEXT PRIMARY KEY) WITHOUT ROWID; BEGIN;",
    )
    .map_err(io_error)?;
    Ok(db)
}
