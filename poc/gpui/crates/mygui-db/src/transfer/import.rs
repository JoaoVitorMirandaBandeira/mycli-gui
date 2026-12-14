use std::collections::HashSet;
use std::fs::File;
use std::path::Path;

use csv::{Reader, ReaderBuilder, StringRecord};
use mysql::{Conn, Params, Value, prelude::Queryable as _};

use super::{Progress, io_error};
use crate::{
    ConnInfo, DbError, DbResult, InsertField,
    edit::{check_insert, check_warnings, ident, insert_fields, read_insert_fields, writer},
};

#[derive(Clone, Copy)]
pub struct CsvOptions {
    pub delimiter: u8,
    pub header: bool,
}

pub struct CsvPreview {
    pub db: String,
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub fields: Vec<InsertField>,
}

fn open(path: &Path, options: CsvOptions) -> DbResult<Reader<File>> {
    ReaderBuilder::new()
        .delimiter(options.delimiter)
        .has_headers(options.header)
        .flexible(true)
        .from_path(path)
        .map_err(io_error)
}

pub fn preview_csv(
    info: &ConnInfo,
    db: String,
    table: String,
    path: &Path,
    options: CsvOptions,
) -> DbResult<CsvPreview> {
    let mut reader = open(path, options)?;
    let first = reader.headers().map_err(io_error)?;
    if first.is_empty() {
        return Err(DbError::Edit("O CSV está vazio.".into()));
    }
    let columns = if options.header {
        first.iter().map(str::to_owned).collect()
    } else {
        (1..=first.len()).map(|i| format!("Coluna {i}")).collect()
    };
    let rows = reader
        .records()
        .take(20)
        .map(|r| Ok(r?.iter().map(str::to_owned).collect()))
        .collect::<Result<_, csv::Error>>()
        .map_err(io_error)?;
    let fields = insert_fields(info, &db, &table)?;
    Ok(CsvPreview { db, table, columns, rows, fields })
}

pub fn import_csv(
    info: &ConnInfo,
    preview: &CsvPreview,
    path: &Path,
    options: CsvOptions,
    mapping: &[Option<String>],
    progress: &Progress,
) -> DbResult<u64> {
    let mut reader = open(path, options)?;
    let header = reader.headers().map_err(io_error)?;
    let width = header.len();
    if width != preview.columns.len()
        || (options.header && !header.iter().eq(preview.columns.iter().map(String::as_str)))
    {
        return Err(DbError::Edit("O cabeçalho do CSV mudou. Carregue a prévia novamente.".into()));
    }
    let positions = mapping.iter().enumerate().filter_map(|(i, name)| Some((i, name.as_deref()?))).collect::<Vec<_>>();
    let unique = positions.iter().map(|(_, name)| *name).collect::<HashSet<_>>();
    if mapping.len() != width || positions.is_empty() || unique.len() != positions.len() {
        return Err(DbError::Edit("Associe pelo menos uma coluna, sem repetir as colunas de destino.".into()));
    }
    progress.check()?;
    let mut conn = writer(info)?;
    let target = format!("{}.{}", ident(&preview.db), ident(&preview.table));
    conn.query_drop("START TRANSACTION")?;
    let imported = (|| {
        conn.query_drop(format!("SELECT * FROM {target} LIMIT 0"))?;
        let fields = read_insert_fields(&mut conn, &preview.db, &preview.table)?;
        let column_sql = positions.iter().map(|(_, name)| ident(name)).collect::<Vec<_>>().join(", ");
        let prefix = format!("INSERT INTO {target} ({column_sql}) VALUES ");
        let placeholder = format!("({})", vec!["?"; positions.len()].join(","));
        let mut batch = Vec::new();
        let mut bytes = 0;
        let mut count = 0;
        let mut errors = Vec::new();
        for record in reader.records() {
            progress.check()?;
            count += 1;
            progress.update(count);
            let record = match record {
                Ok(record) => record,
                Err(error) if error.is_io_error() => return Err(io_error(error)),
                Err(error) => {
                    let line = error.position().map_or(count, csv::Position::line);
                    errors.push(format!("Linha {line}: {error}"));
                    continue;
                }
            };
            let line = record.position().map_or(count, csv::Position::line);
            if record.len() != width {
                errors.push(format!("Linha {line}: esperava {width} campos, encontrou {}.", record.len()));
                continue;
            }
            let values = mapped_values(&record, &positions);
            if let Err(error) = check_insert(&fields, &values) {
                errors.push(format!("Linha {line}: {error}"));
                continue;
            }
            let row_bytes =
                values.iter().map(|(_, value)| value.as_ref().map_or(1, |value| value.len() + 9)).sum::<usize>();
            if !batch.is_empty() && (batch.len() >= 100 || bytes + row_bytes > 1024 * 1024) {
                apply_batch(&mut conn, &prefix, &placeholder, &mut batch, &mut errors, progress)?;
                bytes = 0;
            }
            bytes += row_bytes;
            batch.push((
                line,
                values
                    .into_iter()
                    .map(|(_, value)| value.map_or(Value::NULL, |v| Value::Bytes(v.into_bytes())))
                    .collect(),
            ));
        }
        if !batch.is_empty() {
            apply_batch(&mut conn, &prefix, &placeholder, &mut batch, &mut errors, progress)?;
        }
        if !errors.is_empty() {
            return Err(DbError::Edit(format!(
                "Importação revertida. {} linha(s) com erro.\n{}",
                errors.len(),
                errors.join("\n")
            )));
        }
        progress.check()?;
        Ok(count)
    })();
    match imported {
        Ok(count) => {
            conn.query_drop("COMMIT").map_err(|error| DbError::ConnectionLost(error.to_string()))?;
            Ok(count)
        }
        Err(error) => {
            _ = conn.query_drop("ROLLBACK");
            Err(error)
        }
    }
}

fn mapped_values(record: &StringRecord, positions: &[(usize, &str)]) -> Vec<(String, Option<String>)> {
    positions
        .iter()
        .map(|&(i, name)| {
            let value = &record[i];
            (name.to_string(), (value != r"\N").then(|| value.to_string()))
        })
        .collect()
}

fn apply_batch(
    conn: &mut Conn,
    prefix: &str,
    placeholder: &str,
    batch: &mut Vec<(u64, Vec<Value>)>,
    errors: &mut Vec<String>,
    progress: &Progress,
) -> DbResult<()> {
    progress.check()?;
    conn.query_drop("SAVEPOINT mygui_csv_batch")?;
    let sql = format!("{prefix}{}", vec![placeholder; batch.len()].join(","));
    let args = batch.iter().flat_map(|(_, row)| row.iter().cloned()).collect();
    if conn.exec_drop(sql, Params::Positional(args)).map_err(DbError::from).and_then(|()| check_warnings(conn)).is_err()
    {
        conn.query_drop("ROLLBACK TO SAVEPOINT mygui_csv_batch")?;
        let sql = format!("{prefix}{placeholder}");
        for (line, row) in batch.drain(..) {
            progress.check()?;
            conn.query_drop("SAVEPOINT mygui_csv_row")?;
            if let Err(error) =
                conn.exec_drop(&sql, Params::Positional(row)).map_err(DbError::from).and_then(|()| check_warnings(conn))
            {
                conn.query_drop("ROLLBACK TO SAVEPOINT mygui_csv_row")?;
                errors.push(format!("Linha {line}: {error}"));
            }
            conn.query_drop("RELEASE SAVEPOINT mygui_csv_row")?;
        }
    } else {
        batch.clear();
    }
    conn.query_drop("RELEASE SAVEPOINT mygui_csv_batch")?;
    Ok(())
}
