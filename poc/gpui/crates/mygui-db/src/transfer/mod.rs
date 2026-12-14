use std::io;
use std::path::Path;
use std::process::Child;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};

use crate::{ConnInfo, DbError, paging::Cancel};

mod backup;
mod import;
mod stream;

pub use backup::{Backup, backup};
pub use import::{CsvOptions, CsvPreview, import_csv, preview_csv};
pub use stream::{QueryExport, export_query};

#[derive(Clone)]
pub struct Progress {
    cancel: Cancel,
    count: Arc<AtomicU64>,
    child: Arc<ChildSlot>,
}

#[derive(Default)]
struct ChildSlot(Mutex<Option<Child>>);

impl ChildSlot {
    fn stop(&self) {
        if let Some(mut child) = self.0.lock().unwrap_or_else(PoisonError::into_inner).take() {
            _ = child.kill();
            _ = child.wait();
        }
    }
}

impl Drop for ChildSlot {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Progress {
    pub fn new(info: Arc<ConnInfo>) -> Self {
        Self { cancel: Cancel::new(info), count: Arc::default(), child: Arc::default() }
    }

    pub fn stop(&self) {
        self.cancel.stop();
        self.child.stop();
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.cancelled()
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    fn update(&self, count: u64) {
        self.count.store(count, Ordering::Relaxed);
    }

    fn check(&self) -> crate::DbResult<()> {
        if self.cancel.cancelled() { Err(DbError::Cancelled) } else { Ok(()) }
    }
}

fn io_error(error: impl std::fmt::Display) -> DbError {
    DbError::Edit(error.to_string())
}

pub fn output_file(path: &Path) -> io::Result<tempfile::NamedTempFile> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    tempfile::NamedTempFile::new_in(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_core::export::Format;
    use mysql::prelude::Queryable as _;
    use std::time::{Duration, Instant};

    fn test_info() -> Option<Arc<ConnInfo>> {
        Some(Arc::new(ConnInfo::from_url(&std::env::var("MYGUI_TEST_DSN").ok()?).unwrap()))
    }

    #[test]
    fn csv_batches_rollback_and_report_physical_lines() {
        let Some(info) = test_info() else { return };
        let db = info.db.as_ref().unwrap();
        let mut conn = info.connect().unwrap();
        let table = format!("issue32_import_{}", std::process::id());
        conn.query_drop(format!("CREATE TABLE {table} (id INT NOT NULL PRIMARY KEY, note VARCHAR(100)) ENGINE=InnoDB"))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entrada.csv");
        let options = CsvOptions { delimiter: b';', header: true };
        let rows = (1..=102).map(|i| format!("{i};linha {i}\n")).collect::<String>();
        std::fs::write(&path, "texto;id\n").unwrap();
        let preview = preview_csv(&info, db.clone(), table.clone(), &path, options).unwrap();
        let mapping = [Some("note".into()), Some("id".into())];
        let original = "texto;id\n\"Olá\n\";\"1\"\n\\N;2\n";
        std::fs::write(&path, original).unwrap();
        assert_eq!(import_csv(&info, &preview, &path, options, &mapping, &Progress::new(info.clone())).unwrap(), 2);
        let stored =
            conn.query::<(i32, Option<String>), _>(format!("SELECT id, note FROM {table} ORDER BY id")).unwrap();
        assert_eq!(stored, vec![(1, Some("Olá\n".into())), (2, None)]);

        std::fs::write(&path, format!("id;texto\n{rows}111;extra\n")).unwrap();
        let preview = preview_csv(&info, db.clone(), table.clone(), &path, options).unwrap();
        assert_eq!(preview.rows.len(), 20);
        let mapping = [Some("id".into()), Some("note".into())];
        let error = import_csv(&info, &preview, &path, options, &mapping, &Progress::new(info.clone()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("Linha 2:") && error.contains("Linha 3:"), "{error}");
        assert_eq!(conn.query_first::<u64, _>(format!("SELECT COUNT(*) FROM {table}")).unwrap(), Some(2));
        conn.query_drop(format!("DROP TABLE {table}")).unwrap();
    }

    #[test]
    fn streaming_export_writes_every_row_and_cancel_preserves_destination() {
        let Some(info) = test_info() else { return };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("consulta.ndjson");
        let request = QueryExport {
            sql: "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<900) SELECT i, 'é' AS texto FROM n".into(),
            format: Format::Ndjson, table: String::new(), column: 0, update: None, expected_columns: Vec::new(),
        };
        let count = export_query(&info, &request, &path, &Progress::new(info.clone())).unwrap();
        let previous = std::fs::read_to_string(&path).unwrap();
        assert_eq!(count, 900);
        assert_eq!(previous.lines().count(), 900);

        let in_path = dir.path().join("lista.sql");
        let distinct = QueryExport {
            sql: "SELECT 2 AS id UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT NULL".into(),
            format: Format::InList,
            ..request
        };
        assert_eq!(export_query(&info, &distinct, &in_path, &Progress::new(info.clone())).unwrap(), 4);
        assert_eq!(std::fs::read_to_string(in_path).unwrap(), "IN (2, 1)");

        let progress = Progress::new(info.clone());
        let slow = QueryExport {
            sql: "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<900) SELECT a.i, REPEAT('a', 4096) AS texto FROM n a CROSS JOIN n b".into(),
            format: Format::Ndjson,
            ..distinct
        };
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| export_query(&info, &slow, &path, &progress));
            let deadline = Instant::now() + Duration::from_secs(5);
            while progress.count() == 0 && !worker.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            progress.stop();
            assert!(matches!(worker.join().unwrap(), Err(DbError::Cancelled)));
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
    }

    #[test]
    fn native_clients_dump_and_restore_database() {
        let Some(info) = test_info() else { return };
        if std::env::var_os("MYGUI_TEST_TRANSFER_CLI").is_none() {
            return;
        }
        let mut conn = info.connect().unwrap();
        let db = format!("issue32_backup_{}", std::process::id());
        conn.query_drop(format!("CREATE DATABASE {db}")).unwrap();
        conn.query_drop(format!("CREATE TABLE {db}.item (n INT PRIMARY KEY)")).unwrap();
        conn.query_drop(format!("INSERT INTO {db}.item VALUES (32)")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.sql");
        assert!(backup(&info, &db, &path, Backup::Dump, &Progress::new(info.clone())).unwrap() > 0);
        conn.query_drop(format!("TRUNCATE TABLE {db}.item")).unwrap();
        backup(&info, &db, &path, Backup::Restore, &Progress::new(info.clone())).unwrap();
        assert_eq!(conn.query_first::<i32, _>(format!("SELECT n FROM {db}.item")).unwrap(), Some(32));
        conn.query_drop(format!("DROP DATABASE {db}")).unwrap();
    }
}
