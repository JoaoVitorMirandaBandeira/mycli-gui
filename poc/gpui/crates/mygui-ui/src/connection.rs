//! O servidor de uma aba: dados de conexão, estado, schema (para o autocomplete e a lateral), os
//! bancos do servidor e o limite de linhas. Cada aba tem o seu (`Entity<Connection>`): trocar de
//! conexão ou de banco numa aba não mexe nas outras. A aba abre a própria sessão (`Runner`) na
//! primeira execução; esta só confere a conexão e lê os metadados.
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{App, AppContext as _, Context, Entity, SharedString, Task};
use mygui_db::{ConnInfo, DbError, SavedConnection, Schema, Session};

#[derive(Clone)]
pub enum Status {
    Connecting,
    Connected { version: SharedString },
    Failed(SharedString),
}

/// Opções de "linhas máx." da v1.
pub const LIMITS: [usize; 4] = [200, 1000, 5000, 20000];
pub const DEFAULT_LIMIT: usize = 1000;

/// Último banco escolhido em cada conexão, para a próxima vez que ela for usada. Fica com as
/// abas da janela, por isso não se perde ao abrir outra aba.
#[derive(Default)]
pub struct LastDbs(HashMap<String, String>);

impl LastDbs {
    pub fn remember(&mut self, name: &str, db: &str) {
        self.0.insert(name.to_string(), db.to_string());
    }

    pub fn recall(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    fn entries(&self) -> BTreeMap<String, String> {
        self.0.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    fn from_entries(entries: BTreeMap<String, String>) -> Self {
        LastDbs(entries.into_iter().collect())
    }
}

pub struct Connection {
    pub info: Arc<ConnInfo>,
    /// Nome da conexão salva em uso (`None` quando veio de `MYGUI_DSN` sem alias).
    pub alias: Option<String>,
    /// Conexões do `~/.myclirc`, para o seletor do cabeçalho.
    pub saved: Vec<SavedConnection>,
    pub schema: Arc<Schema>,
    pub databases: Arc<Vec<String>>,
    pub status: Status,
    pub limit: usize,
    last_dbs: Rc<RefCell<LastDbs>>,
    _load: Task<()>,
}

impl Connection {
    pub fn new(info: ConnInfo, alias: Option<String>, saved: Vec<SavedConnection>, cx: &mut Context<Self>) -> Self {
        let mut this = Connection {
            info: Arc::new(info),
            alias,
            saved,
            schema: Arc::default(),
            databases: Arc::default(),
            status: Status::Connecting,
            limit: DEFAULT_LIMIT,
            last_dbs: Rc::default(),
            _load: Task::ready(()),
        };
        this.reload(cx);
        this
    }

    /// Conexão de uma aba restaurada do estado: a conexão salva dela (se ainda existir no
    /// `~/.myclirc`), o banco e o limite. Sem alias, ou com um alias que sumiu, é a da origem.
    pub fn restore(source: &Entity<Self>, tab: &crate::state::TabState, cx: &mut App) -> Entity<Self> {
        let mut copy = source.read(cx).copy_for_tab();
        let saved =
            (!tab.alias.is_empty()).then(|| copy.saved.iter().find(|s| s.alias == tab.alias).cloned()).flatten();
        if let Some(saved) = saved {
            let db = if tab.db.is_empty() { saved.info.db.clone() } else { Some(tab.db.clone()) };
            copy.info = Arc::new(ConnInfo { db, ..saved.info });
            copy.alias = Some(saved.alias);
        }
        if LIMITS.contains(&tab.limit) {
            copy.limit = tab.limit;
        }
        cx.new(move |cx| {
            let mut conn = copy;
            conn.reload(cx);
            conn
        })
    }

    /// Último banco de cada conexão, para o estado.
    pub fn last_dbs(&self) -> BTreeMap<String, String> {
        self.last_dbs.borrow().entries()
    }

    /// Carrega a memória de bancos do estado (ao abrir o app, antes das abas).
    pub fn restore_last_dbs(&self, dbs: BTreeMap<String, String>) {
        *self.last_dbs.borrow_mut() = LastDbs::from_entries(dbs);
    }

    /// Conexão de uma aba nova: a mesma da aba de origem (conexão, banco e schema já lidos).
    pub fn duplicate(source: &Entity<Self>, cx: &mut App) -> Entity<Self> {
        let copy = source.read(cx).copy_for_tab();
        cx.new(move |cx| copy.loaded(cx))
    }

    fn copy_for_tab(&self) -> Self {
        Connection {
            info: self.info.clone(),
            alias: self.alias.clone(),
            saved: self.saved.clone(),
            schema: self.schema.clone(),
            databases: self.databases.clone(),
            status: self.status.clone(),
            limit: self.limit,
            last_dbs: self.last_dbs.clone(),
            _load: Task::ready(()),
        }
    }

    /// Se a origem ainda não tinha o schema lido (ou falhou), a aba nova o lê por conta própria.
    fn loaded(mut self, cx: &mut Context<Self>) -> Self {
        if !matches!(self.status, Status::Connected { .. }) {
            self.reload(cx);
        }
        self
    }

    /// `alias — host:porta` como o seletor da v1; sem alias, `usuário@host:porta`.
    pub fn label(&self) -> String {
        match &self.alias {
            Some(a) => format!("{a} — {}:{}", self.info.host, self.info.port),
            None => format!("{}@{}:{}", self.info.user, self.info.host, self.info.port),
        }
    }

    /// Nome da conexão nas abas e na memória de bancos: o alias, ou `usuário@host:porta` sem alias.
    pub fn name(&self) -> String {
        match &self.alias {
            Some(a) => a.clone(),
            None => format!("{}@{}:{}", self.info.user, self.info.host, self.info.port),
        }
    }

    /// Subtítulo da aba: `conexão · banco`.
    pub fn subtitle(&self) -> String {
        match &self.info.db {
            Some(db) => format!("{} · {db}", self.name()),
            None => self.name(),
        }
    }

    /// Conecta e lê schema e bancos em segundo plano; a janela abre sem esperar.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.status = Status::Connecting;
        let info = self.info.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info)?;
            Ok::<_, DbError>((s.server_version(), s.schema()?, s.databases()?))
        });
        self._load = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |this, cx| {
                match r {
                    Ok((version, schema, databases)) => {
                        this.status = Status::Connected { version: version.into() };
                        this.schema = Arc::new(schema);
                        this.databases = Arc::new(databases);
                    }
                    Err(e) => this.status = Status::Failed(e.to_string().into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Troca para uma conexão salva (seletor de conexão). Volta ao último banco usado nela.
    pub fn switch_to(&mut self, alias: &str, cx: &mut Context<Self>) {
        let Some(saved) = self.saved.iter().find(|s| s.alias == alias) else { return };
        let mut info = saved.info.clone();
        if let Some(db) = self.last_dbs.borrow().recall(alias) {
            info.db = Some(db.to_string());
        }
        self.info = Arc::new(info);
        self.alias = Some(alias.to_string());
        self.schema = Arc::default();
        self.databases = Arc::default();
        self.reload(cx);
    }

    /// Troca o banco atual (seletor de banco): schema da lateral e do autocomplete relidos.
    pub fn use_db(&mut self, db: &str, cx: &mut Context<Self>) {
        if self.info.db.as_deref() == Some(db) {
            return;
        }
        self.set_db(Some(db.to_string()), cx);
    }

    /// Muda o banco desta conexão e o lembra. Devolve os dados novos, que a sessão da aba
    /// precisa adotar (ver `Runner::adopt_info`) para não reconectar.
    pub fn set_db(&mut self, db: Option<String>, cx: &mut Context<Self>) -> Arc<ConnInfo> {
        if self.info.db == db {
            return self.info.clone();
        }
        if let Some(db) = &db {
            self.last_dbs.borrow_mut().remember(&self.name(), db);
        }
        self.info = Arc::new(ConnInfo { db, ..(*self.info).clone() });
        self.reload(cx);
        self.info.clone()
    }

    pub fn set_limit(&mut self, limit: usize, cx: &mut Context<Self>) {
        self.limit = limit;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banco_lembrado_e_separado_por_conexao() {
        let mut last = LastDbs::default();
        assert_eq!(last.recall("prod"), None);

        last.remember("prod", "vendas");
        last.remember("homolog", "teste");
        assert_eq!(last.recall("prod"), Some("vendas"));
        assert_eq!(last.recall("homolog"), Some("teste"));

        // escolher outro banco numa conexão não muda a outra
        last.remember("prod", "estoque");
        assert_eq!(last.recall("prod"), Some("estoque"));
        assert_eq!(last.recall("homolog"), Some("teste"));
    }
}
