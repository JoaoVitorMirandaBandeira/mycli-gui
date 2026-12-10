//! Catálogo de nomes da paleta. Carregado sob demanda, em uma sessão própria.
use mysql::prelude::Queryable as _;

use crate::{DbResult, Session};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogKind {
    Database,
    Table,
    View,
    Column,
    Procedure,
    Function,
    Trigger,
}

#[derive(Debug)]
pub struct CatalogObject {
    pub kind: CatalogKind,
    pub db: String,
    pub table: String,
    pub name: String,
}

impl Session {
    /// Metadados visíveis para o usuário conectado. Não lê dados, definições nem estatísticas.
    pub fn palette_catalog(&mut self) -> DbResult<Vec<CatalogObject>> {
        let mut objects = self
            .databases()?
            .into_iter()
            .map(|db| CatalogObject { kind: CatalogKind::Database, name: db.clone(), db, table: String::new() })
            .collect::<Vec<_>>();
        let rows: Vec<(String, String, String, String)> = self.conn()?.query(
            "SELECT table_schema AS db, '' AS parent, table_name AS object_name, table_type AS kind \
             FROM information_schema.tables \
             UNION ALL SELECT table_schema, table_name, column_name, 'COLUMN' FROM information_schema.columns \
             UNION ALL SELECT routine_schema, '', routine_name, routine_type FROM information_schema.routines \
             UNION ALL SELECT trigger_schema, event_object_table, trigger_name, 'TRIGGER' FROM information_schema.triggers \
             ORDER BY db, parent, object_name, kind"
        )?;
        objects.extend(rows.into_iter().map(|(db, table, name, kind)| CatalogObject {
            kind: match kind.as_str() {
                "VIEW" | "SYSTEM VIEW" => CatalogKind::View,
                "COLUMN" => CatalogKind::Column,
                "PROCEDURE" => CatalogKind::Procedure,
                "FUNCTION" => CatalogKind::Function,
                "TRIGGER" => CatalogKind::Trigger,
                _ => CatalogKind::Table,
            },
            db,
            table,
            name,
        }));
        Ok(objects)
    }
}
