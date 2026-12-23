//! Objetos do banco além das tabelas (#35): procedures, functions, triggers e events, com a
//! definição (`SHOW CREATE`) e o texto pronto para o editor. Só lê: o texto vai para o editor, e
//! quem executa é o usuário.
//!
//! Sem privilégio, o `information_schema` costuma omitir linhas em vez de dar erro: a lista vem
//! vazia, sem motivo. O motivo aparece só quando o servidor devolve erro.
use mysql::Conn;
use mysql::prelude::Queryable;

use crate::edit::{ident, show_create_table_sql};
use crate::{DbError, DbResult, Session};

/// Tipos com definição, na ordem do `SHOW CREATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Table,
    View,
    Procedure,
    Function,
    Trigger,
    Event,
}

impl ObjectKind {
    /// Palavra depois de `SHOW CREATE`.
    fn keyword(self) -> &'static str {
        match self {
            Self::Table => "TABLE",
            Self::View => "VIEW",
            Self::Procedure => "PROCEDURE",
            Self::Function => "FUNCTION",
            Self::Trigger => "TRIGGER",
            Self::Event => "EVENT",
        }
    }

    /// Nome estável usado na chave da última definição vista (`definition_history`).
    pub fn tag(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::View => "view",
            Self::Procedure => "procedure",
            Self::Function => "function",
            Self::Trigger => "trigger",
            Self::Event => "event",
        }
    }

    /// Posição (0-based) da definição no resultado do `SHOW CREATE`: na tabela e na view, depois
    /// do nome; em procedure, function e trigger, depois de `sql_mode`; em event, depois de
    /// `sql_mode` e `time_zone`.
    fn column(self) -> usize {
        match self {
            Self::Table | Self::View => 1,
            Self::Procedure | Self::Function | Self::Trigger => 2,
            Self::Event => 3,
        }
    }

    /// Como as mensagens chamam o objeto, com a preposição.
    fn label(self) -> &'static str {
        match self {
            Self::Table => "da tabela",
            Self::View => "da view",
            Self::Procedure => "da procedure",
            Self::Function => "da função",
            Self::Trigger => "do trigger",
            Self::Event => "do evento",
        }
    }
}

/// Trigger: tabela, momento (`BEFORE` ou `AFTER`) e evento (`INSERT`, `UPDATE` ou `DELETE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerInfo {
    pub name: String,
    pub table: String,
    pub timing: String,
    pub event: String,
}

/// Event e o estado que o servidor informa (o texto varia entre versões: `ENABLED`, `DISABLED`...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventInfo {
    pub name: String,
    pub status: String,
}

/// Objetos de um banco. Cada tipo traz a lista ou o motivo de não ter sido lido.
#[derive(Debug)]
pub struct DbObjects {
    pub procedures: DbResult<Vec<String>>,
    pub functions: DbResult<Vec<String>>,
    pub triggers: DbResult<Vec<TriggerInfo>>,
    pub events: DbResult<Vec<EventInfo>>,
}

fn err(message: impl Into<String>) -> DbError {
    DbError::Edit(message.into())
}

/// Códigos do servidor para "sem permissão": banco (1044), tabela (1142), privilégio específico
/// (1227) e rotina (1370).
const SEM_PERMISSAO: [u16; 4] = [1044, 1142, 1227, 1370];

fn sem_permissao(kind: ObjectKind, name: &str) -> DbError {
    err(format!("Sem permissão para ver a definição {} {name}.", kind.label()))
}

/// Um tipo lido à parte: a falha vira motivo daquele tipo. Cancelamento e conexão caída sobem,
/// porque nesse caso as outras leituras também não têm como seguir.
fn por_tipo<T>(lista: DbResult<T>) -> DbResult<DbResult<T>> {
    match lista {
        Err(e) if matches!(e, DbError::Cancelled) || e.is_connectivity_error() => Err(e),
        outra => Ok(outra),
    }
}

/// Procedures (`PROCEDURE`) ou functions (`FUNCTION`) de `db`, por nome.
fn routines(conn: &mut Conn, db: &str, routine_type: &str) -> DbResult<Vec<String>> {
    let rows: Vec<(String,)> = conn.exec(
        "SELECT routine_name FROM information_schema.routines \
         WHERE routine_schema = ? AND BINARY routine_schema = ? AND routine_type = ? \
         ORDER BY routine_name, BINARY routine_name",
        (db, db, routine_type),
    )?;
    Ok(rows.into_iter().map(|(name,)| name).collect())
}

/// Triggers de `db`, por tabela e nome.
fn triggers(conn: &mut Conn, db: &str) -> DbResult<Vec<TriggerInfo>> {
    let rows: Vec<(String, String, String, String)> = conn.exec(
        "SELECT trigger_name, event_object_table, action_timing, event_manipulation \
         FROM information_schema.triggers WHERE trigger_schema = ? AND BINARY trigger_schema = ? \
         ORDER BY event_object_table, BINARY event_object_table, trigger_name, BINARY trigger_name",
        (db, db),
    )?;
    Ok(rows.into_iter().map(|(name, table, timing, event)| TriggerInfo { name, table, timing, event }).collect())
}

/// Events de `db`, por nome.
fn events(conn: &mut Conn, db: &str) -> DbResult<Vec<EventInfo>> {
    let rows: Vec<(String, String)> = conn.exec(
        "SELECT event_name, status FROM information_schema.events \
         WHERE event_schema = ? AND BINARY event_schema = ? ORDER BY event_name, BINARY event_name",
        (db, db),
    )?;
    Ok(rows.into_iter().map(|(name, status)| EventInfo { name, status }).collect())
}

/// `SHOW CREATE` de `db.name`, com os identificadores escapados (o de tabela é o de `edit`).
/// `None` para nome vazio ou com byte nulo.
pub(crate) fn show_create_sql(kind: ObjectKind, db: &str, name: &str) -> Option<String> {
    if kind == ObjectKind::Table {
        return show_create_table_sql(Some(db), name);
    }
    if db.is_empty() || name.is_empty() || db.contains('\0') || name.contains('\0') {
        return None;
    }
    Some(format!("SHOW CREATE {} {}.{}", kind.keyword(), ident(db), ident(name)))
}

/// Texto da definição lida. `Some(None)` é NULL, que o servidor devolve sem permissão para ver a
/// definição; `None` é coluna ausente ou de tipo inesperado.
fn texto_definicao(lida: Option<Option<String>>, kind: ObjectKind, name: &str) -> DbResult<String> {
    match lida {
        Some(Some(texto)) => Ok(texto),
        Some(None) => Err(sem_permissao(kind, name)),
        None => Err(err(format!("Não foi possível ler a definição {} {name}.", kind.label()))),
    }
}

/// Erro de permissão do servidor vira a mensagem de [`sem_permissao`]; os outros passam como estão.
fn sem_permissao_ou(e: DbError, kind: ObjectKind, name: &str) -> DbError {
    match &e {
        DbError::Mysql(mysql::Error::MySqlError(m)) if SEM_PERMISSAO.contains(&m.code) => sem_permissao(kind, name),
        _ => e,
    }
}

/// Primeiro delimitador que não aparece no corpo: `$$`, depois `//`, depois `$` a mais até sobrar
/// um. Termina porque o corpo é finito.
fn delimiter_for(body: &str) -> String {
    if let Some(d) = ["$$", "//"].into_iter().find(|d| !body.contains(*d)) {
        return d.into();
    }
    let mut d = String::from("$$$");
    while body.contains(&d) {
        d.push('$');
    }
    d
}

/// Texto para o editor, sem executar nada. Tabela e view viram uma instrução com `;`. Rotina,
/// trigger e event ficam entre `DELIMITER`, com o delimitador em linha própria, para o separador
/// de instruções (`mygui_core::sql::statements`) tratar a definição inteira como uma só.
pub fn editor_text(kind: ObjectKind, definition: &str) -> String {
    match kind {
        ObjectKind::Table | ObjectKind::View => format!("{definition};"),
        _ => {
            let d = delimiter_for(definition);
            format!("DELIMITER {d}\n{definition}\n{d}\nDELIMITER ;")
        }
    }
}

impl Session {
    /// Procedures, functions, triggers e events de `db`. Cada tipo é lido à parte: um erro num
    /// tipo (ex.: sem permissão) fica nele e os outros seguem. Cancelamento e queda de conexão
    /// sobem como erro da chamada.
    pub fn db_objects(&mut self, db: &str) -> DbResult<DbObjects> {
        let conn = self.conn()?;
        Ok(DbObjects {
            procedures: por_tipo(routines(conn, db, "PROCEDURE"))?,
            functions: por_tipo(routines(conn, db, "FUNCTION"))?,
            triggers: por_tipo(triggers(conn, db))?,
            events: por_tipo(events(conn, db))?,
        })
    }

    /// Definição de `db.name` pelo `SHOW CREATE`. Sem permissão, a mensagem diz isso.
    pub fn object_definition(&mut self, db: &str, kind: ObjectKind, name: &str) -> DbResult<String> {
        let Some(sql) = show_create_sql(kind, db, name) else {
            return Err(err(format!("Nome {} inválido.", kind.label())));
        };
        let conn = self.conn()?;
        let row = match conn.query_first::<mysql::Row, _>(sql) {
            Ok(row) => row,
            Err(e) => return Err(sem_permissao_ou(DbError::from(e), kind, name)),
        };
        let lida = row.and_then(|r| r.get_opt::<Option<String>, _>(kind.column()).and_then(Result::ok));
        texto_definicao(lida, kind, name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// O texto do editor é uma instrução só para o separador do app, com `definicao` inteira e o
    /// delimitador logo depois, em linha própria.
    fn uma_instrucao(texto: &str, definicao: &str) {
        let partes = mygui_core::sql::statements(texto).unwrap();
        assert_eq!(partes.len(), 1, "{texto}");
        let inicio = texto.find(definicao).unwrap();
        assert_eq!(partes[0].from, inicio, "{texto}");
        assert!(texto[inicio..].starts_with(&format!("{definicao}\n")), "{texto}");
        assert_eq!(partes[0].to, texto.len() - "\nDELIMITER ;".len(), "{texto}");
    }

    #[test]
    fn show_create_escapa_identificadores() {
        assert_eq!(show_create_sql(ObjectKind::Table, "app", "t`x").as_deref(), Some("SHOW CREATE TABLE `app`.`t``x`"));
        assert_eq!(
            show_create_sql(ObjectKind::View, "app`1", "v`; DROP x; --").as_deref(),
            Some("SHOW CREATE VIEW `app``1`.`v``; DROP x; --`")
        );
        assert_eq!(show_create_sql(ObjectKind::Procedure, "a", "p").as_deref(), Some("SHOW CREATE PROCEDURE `a`.`p`"));
        assert_eq!(show_create_sql(ObjectKind::Function, "a", "f").as_deref(), Some("SHOW CREATE FUNCTION `a`.`f`"));
        assert_eq!(show_create_sql(ObjectKind::Trigger, "a", "t").as_deref(), Some("SHOW CREATE TRIGGER `a`.`t`"));
        assert_eq!(show_create_sql(ObjectKind::Event, "a", "e").as_deref(), Some("SHOW CREATE EVENT `a`.`e`"));
        assert_eq!(show_create_sql(ObjectKind::Event, "", "e"), None);
        assert_eq!(show_create_sql(ObjectKind::Procedure, "a", "p\0"), None);
        assert_eq!(show_create_sql(ObjectKind::Table, "a", ""), None);
    }

    #[test]
    fn definicao_nula_vira_mensagem_de_permissao() {
        let texto = texto_definicao(Some(Some("CREATE PROCEDURE `p` () SELECT 1".into())), ObjectKind::Procedure, "p");
        assert_eq!(texto.unwrap(), "CREATE PROCEDURE `p` () SELECT 1");

        let nula = texto_definicao(Some(None), ObjectKind::Procedure, "p").unwrap_err();
        assert_eq!(nula.to_string(), "Sem permissão para ver a definição da procedure p.");

        let ausente = texto_definicao(None, ObjectKind::Trigger, "t").unwrap_err();
        assert!(ausente.to_string().starts_with("Não foi possível ler a definição do trigger t"), "{ausente}");
    }

    #[test]
    fn erro_de_permissao_do_servidor_vira_mensagem_clara() {
        let rotina = DbError::from(mysql::Error::MySqlError(mysql::MySqlError {
            state: "42000".into(),
            code: 1370,
            message: "execute command denied".into(),
        }));
        let e = sem_permissao_ou(rotina, ObjectKind::Function, "f");
        assert_eq!(e.to_string(), "Sem permissão para ver a definição da função f.");

        let sintaxe = DbError::from(mysql::Error::MySqlError(mysql::MySqlError {
            state: "42000".into(),
            code: 1064,
            message: "syntax".into(),
        }));
        assert!(matches!(sem_permissao_ou(sintaxe, ObjectKind::Function, "f"), DbError::Mysql(_)));
    }

    #[test]
    fn rotina_com_ponto_e_virgula_vira_uma_instrucao() {
        let def = "CREATE PROCEDURE `p` () BEGIN SELECT 1; SELECT 2; END";
        let texto = editor_text(ObjectKind::Procedure, def);
        assert_eq!(texto, "DELIMITER $$\nCREATE PROCEDURE `p` () BEGIN SELECT 1; SELECT 2; END\n$$\nDELIMITER ;");
        uma_instrucao(&texto, def);
    }

    #[test]
    fn delimitador_evita_o_que_aparece_no_corpo() {
        let com_cifrao = "CREATE TRIGGER `t` BEFORE INSERT ON `x` FOR EACH ROW SET NEW.a = '$$'";
        let texto = editor_text(ObjectKind::Trigger, com_cifrao);
        assert!(texto.starts_with("DELIMITER //\n"), "{texto}");
        uma_instrucao(&texto, com_cifrao);

        let com_os_dois = "CREATE EVENT `e` ON SCHEDULE EVERY 1 DAY DISABLE DO BEGIN SELECT '$$ //'; END";
        let texto = editor_text(ObjectKind::Event, com_os_dois);
        assert!(texto.starts_with("DELIMITER $$$\n"), "{texto}");
        uma_instrucao(&texto, com_os_dois);

        let com_muitos = "CREATE EVENT `e` ON SCHEDULE EVERY 1 DAY DISABLE DO BEGIN SELECT '$$$ $$ //'; END";
        let texto = editor_text(ObjectKind::Event, com_muitos);
        assert!(texto.starts_with("DELIMITER $$$$\n"), "{texto}");
        uma_instrucao(&texto, com_muitos);
    }

    #[test]
    fn corpo_que_termina_em_cifrao_ou_comentario_nao_se_mistura_ao_delimitador() {
        let em_cifrao = "CREATE EVENT `e` ON SCHEDULE EVERY 1 DAY DISABLE DO SELECT 1 AS a$";
        uma_instrucao(&editor_text(ObjectKind::Event, em_cifrao), em_cifrao);

        let em_comentario = "CREATE PROCEDURE `p` () BEGIN SELECT 1; END -- fim";
        uma_instrucao(&editor_text(ObjectKind::Procedure, em_comentario), em_comentario);
    }

    #[test]
    fn tabela_e_view_viram_uma_instrucao_com_ponto_e_virgula() {
        let def = "CREATE TABLE `pedido``x` (`id` int NOT NULL) ENGINE=InnoDB";
        let texto = editor_text(ObjectKind::Table, def);
        assert_eq!(texto, format!("{def};"));
        assert_eq!(mygui_core::sql::statements(&texto).unwrap().len(), 1);
        assert_eq!(editor_text(ObjectKind::View, "CREATE VIEW `v` AS SELECT 1"), "CREATE VIEW `v` AS SELECT 1;");
    }
}
