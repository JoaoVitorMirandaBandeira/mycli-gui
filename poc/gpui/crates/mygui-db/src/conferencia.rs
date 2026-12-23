//! Conferência de uma ligação deduzida nos dados (#38). Roda só quando a pessoa clica: numa sessão
//! própria, só de leitura, com limite de tempo, e cancelada por `KILL QUERY` ao ser solta (como a
//! contagem da grade). Antes do `SELECT`, lê o catálogo e recusa o que pioraria o servidor.
use std::sync::Arc;

use async_channel::Receiver;
use mygui_core::er::{Catalogo, Conferencia, Relation, TEMPO_SEGUNDOS, Tipo, limite_sql, recusa};
use mysql::prelude::Queryable as _;

use crate::error::{
    ER_COLUMNACCESS_DENIED, ER_DBACCESS_DENIED, ER_QUERY_TIMEOUT, ER_STATEMENT_TIMEOUT, ER_TABLEACCESS_DENIED,
};
use crate::paging::Cancel;
use crate::{ConnInfo, DbError, DbResult, Session};

/// Uma conferência em andamento. Soltá-la interrompe a consulta no servidor.
pub struct ConferenciaQuery(Cancel);

impl ConferenciaQuery {
    /// Começa a conferência de `relation` no banco `db`, com o `sql` de `conferencia_sql`. O
    /// resultado chega uma vez, pelo canal devolvido.
    pub fn start(
        info: Arc<ConnInfo>,
        db: String,
        relation: Relation,
        sql: String,
    ) -> DbResult<(Self, Receiver<DbResult<Conferencia>>)> {
        let cancel = Cancel::new(info.clone());
        let worker = cancel.clone();
        let (reply, result) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("mygui-conferencia".into())
            .spawn(move || {
                let outcome = conferir(&worker, &info, &db, &relation, &sql).map_err(explica);
                worker.end();
                _ = reply.try_send(outcome);
            })
            .map_err(|e| DbError::Conferencia(format!("Não foi possível iniciar a conferência: {e}")))?;
        Ok((Self(cancel), result))
    }
}

impl Drop for ConferenciaQuery {
    fn drop(&mut self) {
        self.0.stop();
    }
}

fn conferir(control: &Cancel, info: &ConnInfo, db: &str, relation: &Relation, sql: &str) -> DbResult<Conferencia> {
    let mut session = Session::connect(info)?;
    // antes de qualquer consulta, para que o catálogo também possa ser interrompido
    control.begin(session.connection_id())?;
    session.set_transaction_read_only()?;
    // o rótulo do handshake diz MySQL até no MariaDB: o VERSION() é quem decide a variável
    session.read_server_label()?;
    let mariadb = session.server_label().contains("MariaDB");
    session.conn()?.query_drop(limite_sql(mariadb))?;
    let catalogo = catalogo(&mut session, db, relation)?;
    if let Some(motivo) = recusa(relation, &catalogo) {
        return Ok(Conferencia::Recusada(motivo));
    }
    // de novo, para que um cancelamento dado entre o catálogo e o SELECT também valha
    control.begin(session.connection_id())?;
    let row: Option<(u64, u64)> = session.conn()?.query_first(sql)?;
    let (total, existem) = row.ok_or(DbError::EmptyPlan)?;
    Ok(Conferencia::Contada { total, existem })
}

/// Tipo de cada ponta (pelo nome exato) e se o destino tem índice que começa pela sua coluna.
fn catalogo(session: &mut Session, db: &str, relation: &Relation) -> DbResult<Catalogo> {
    let tabelas: Vec<(Option<String>, Option<String>)> = session.conn()?.exec(
        "SELECT table_name, table_type FROM information_schema.tables \
         WHERE table_schema = ? AND table_name IN (?, ?)",
        (db, relation.from.as_str(), relation.to.as_str()),
    )?;
    // só `VIEW` é view: o MariaDB tem `SYSTEM VERSIONED` e outros tipos que são tabela de verdade
    let tipo = |nome: &str| match tabelas.iter().find(|(n, _)| n.as_deref() == Some(nome)) {
        None => Tipo::Ausente,
        Some((_, Some(t))) if t == "VIEW" => Tipo::View,
        Some(_) => Tipo::Tabela,
    };
    let destino_indexado =
        session.indexes(db, &relation.to)?.iter().any(|i| i.columns.first() == relation.to_columns.first());
    Ok(Catalogo { origem: tipo(&relation.from), destino: tipo(&relation.to), destino_indexado })
}

/// A falha da conferência com a mensagem curta para a tela. Tempo esgotado e falta de permissão
/// têm texto próprio; o resto, inclusive o cancelamento, segue como veio.
fn explica(error: DbError) -> DbError {
    match error {
        DbError::Mysql(mysql::Error::MySqlError(e)) if matches!(e.code, ER_QUERY_TIMEOUT | ER_STATEMENT_TIMEOUT) => {
            DbError::Conferencia(format!("A conferência passou de {TEMPO_SEGUNDOS} s no servidor e foi interrompida."))
        }
        DbError::Mysql(mysql::Error::MySqlError(e))
            if matches!(e.code, ER_TABLEACCESS_DENIED | ER_COLUMNACCESS_DENIED | ER_DBACCESS_DENIED) =>
        {
            DbError::Conferencia("Sem permissão de leitura para conferir esta ligação.".into())
        }
        outro => outro,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn erro_do_servidor(code: u16) -> DbError {
        DbError::Mysql(mysql::Error::MySqlError(mysql::MySqlError {
            state: "HY000".into(),
            code,
            message: "servidor".into(),
        }))
    }

    #[test]
    fn tempo_esgotado_do_mysql_e_do_mariadb_tem_a_mesma_mensagem() {
        for code in [ER_QUERY_TIMEOUT, ER_STATEMENT_TIMEOUT] {
            let err = explica(erro_do_servidor(code));
            assert_eq!(err.to_string(), "A conferência passou de 5 s no servidor e foi interrompida.", "código {code}");
        }
    }

    #[test]
    fn falta_de_permissao_vira_mensagem_curta() {
        for code in [ER_TABLEACCESS_DENIED, ER_COLUMNACCESS_DENIED, ER_DBACCESS_DENIED] {
            let err = explica(erro_do_servidor(code));
            assert_eq!(err.to_string(), "Sem permissão de leitura para conferir esta ligação.", "código {code}");
        }
    }

    #[test]
    fn cancelamento_e_outros_erros_seguem_como_vieram() {
        assert!(matches!(explica(DbError::Cancelled), DbError::Cancelled));
        assert!(matches!(explica(erro_do_servidor(1064)), DbError::Mysql(_)));
    }
}
