//! Executa o `ALTER TABLE` (ou `CREATE TABLE`) que o editor de tabela (#35) mostrou e a pessoa
//! confirmou. Roda numa conexão própria, no banco da abertura, com `lock_wait_timeout` curto (como
//! o DDL de índice), uma instrução por vez, e para na primeira que falha: as anteriores já estão
//! aplicadas (DDL faz commit implícito) e quem chama precisa reler a tabela para saber o estado.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use mygui_core::table_edit::Versao;
use mysql::prelude::Queryable;

use crate::session::kill_query;
use crate::{ConnInfo, DbError, ServerInfo};

/// Segundos que o DDL espera por um lock de metadados antes de desistir.
const LOCK_WAIT_SECS: u32 = 10;

/// Cancelamento de uma execução: o id da conexão que roda (para `KILL QUERY`) e a intenção de
/// parar antes da próxima instrução. O `KILL` sozinho não basta: se cair entre duas instruções, a
/// seguinte rodaria; por isso a flag é checada antes de cada uma.
#[derive(Debug, Default)]
pub struct Cancelamento {
    conexao: AtomicU32,
    cancelado: AtomicBool,
}

impl Cancelamento {
    /// Pede a parada. Se já há uma consulta rodando, ela é cancelada pelo servidor.
    pub fn cancelar(&self, info: &ConnInfo) {
        self.cancelado.store(true, Ordering::SeqCst);
        let id = self.conexao.load(Ordering::SeqCst);
        if id != 0 {
            _ = kill_query(info, id);
        }
    }

    pub fn foi_cancelado(&self) -> bool {
        self.cancelado.load(Ordering::SeqCst)
    }
}

/// Até onde a execução chegou quando parou com erro: `aplicadas` instruções rodaram sem erro.
/// `incerta` quando a conexão caiu durante uma instrução: ela pode ou não ter sido aplicada (o
/// servidor pode ter executado e não ter respondido). Falha antes da instrução (conectar, a
/// `SET SESSION`) é certeza de que nada rodou, então `incerta` é `false`.
#[derive(Debug)]
pub struct Parada {
    pub aplicadas: usize,
    pub erro: DbError,
    pub incerta: bool,
}

/// Roda `instrucoes` em ordem, no banco `db`. `Ok` com a quantidade rodada, ou `Parada` com o erro
/// e quantas instruções já tinham passado. Cancelado vira `DbError::Cancelled`.
pub fn executar(info: &ConnInfo, db: &str, instrucoes: &[String], cancel: &Cancelamento) -> Result<usize, Parada> {
    let mut info = info.clone();
    info.db = Some(db.to_string());
    let mut conn = info.connect().map_err(|erro| Parada { aplicadas: 0, erro, incerta: false })?;
    cancel.conexao.store(conn.connection_id(), Ordering::SeqCst);
    if let Err(e) = conn.query_drop(format!("SET SESSION lock_wait_timeout = {LOCK_WAIT_SECS}")) {
        return Err(Parada { aplicadas: 0, erro: DbError::from(e), incerta: false });
    }
    for (i, sql) in instrucoes.iter().enumerate() {
        if cancel.foi_cancelado() {
            return Err(Parada { aplicadas: i, erro: DbError::Cancelled, incerta: false });
        }
        if let Err(e) = conn.query_drop(sql) {
            let erro = DbError::from(e);
            // conexão caída no meio da instrução: ela pode ter sido aplicada
            let incerta = erro.is_connectivity_error();
            return Err(Parada { aplicadas: i, erro, incerta });
        }
    }
    Ok(instrucoes.len())
}

/// Versão do servidor no formato que `mygui_core::table_edit` usa para escolher o algoritmo.
pub fn versao_do_servidor(server: &ServerInfo) -> Versao {
    let [maior, menor, patch] = server.numbers().map(|n| u16::try_from(n).unwrap_or(u16::MAX));
    if server.is_mariadb() { Versao::mariadb(maior, menor, patch) } else { Versao::mysql(maior, menor, patch) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versao_do_servidor_separa_mysql_e_mariadb() {
        let mysql = ServerInfo { flavor: "MySQL".into(), version: "8.4.3".into() };
        assert_eq!(versao_do_servidor(&mysql), Versao::mysql(8, 4, 3));
        // o rótulo do servidor só tem os números (`label_from_version`)
        let maria = ServerInfo { flavor: "MariaDB".into(), version: "10.11.6".into() };
        assert_eq!(versao_do_servidor(&maria), Versao::mariadb(10, 11, 6));
        let curta = ServerInfo { flavor: "MySQL".into(), version: "5.7".into() };
        assert_eq!(versao_do_servidor(&curta), Versao::mysql(5, 7, 0));
    }

    #[test]
    fn cancelamento_fica_marcado_antes_de_conectar() {
        let c = Cancelamento::default();
        assert!(!c.foi_cancelado());
        c.cancelado.store(true, Ordering::SeqCst);
        assert!(c.foi_cancelado());
    }
}
