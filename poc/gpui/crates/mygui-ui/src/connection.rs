//! O servidor da janela: dados de conexão, estado, schema (para o autocomplete e a lateral), os
//! bancos do servidor e o limite de linhas. Cada aba abre a própria sessão; esta só confere a
//! conexão e lê os metadados. Trocar de conexão ou de banco troca o `info` (um `Arc` novo): as
//! abas percebem na próxima execução e reconectam.
use std::sync::Arc;

use gpui_kit::{AppContext as _, Context, SharedString, Task};
use mygui_db::{ConnInfo, DbError, SavedConnection, Schema, Session};

pub enum Status {
    Connecting,
    Connected { version: SharedString },
    Failed(SharedString),
}

/// Opções de "linhas máx." da v1.
pub const LIMITS: [usize; 4] = [200, 1000, 5000, 20000];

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
            limit: 1000,
            _load: Task::ready(()),
        };
        this.reload(cx);
        this
    }

    /// `alias — host:porta` como o seletor da v1; sem alias, `usuário@host:porta`.
    pub fn label(&self) -> String {
        match &self.alias {
            Some(a) => format!("{a} — {}:{}", self.info.host, self.info.port),
            None => format!("{}@{}:{}", self.info.user, self.info.host, self.info.port),
        }
    }

    /// Conecta e lê schema e bancos em segundo plano; a janela abre sem esperar.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.status = Status::Connecting;
        let info = self.info.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info)?;
            let server = s.detect_server().label();
            Ok::<_, DbError>((server, s.schema()?, s.databases()?))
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

    /// Troca para uma conexão salva (seletor de conexão).
    pub fn switch_to(&mut self, alias: &str, cx: &mut Context<Self>) {
        let Some(saved) = self.saved.iter().find(|s| s.alias == alias) else { return };
        self.info = Arc::new(saved.info.clone());
        self.alias = Some(saved.alias.clone());
        self.schema = Arc::default();
        self.databases = Arc::default();
        self.reload(cx);
    }

    /// Troca o banco atual (seletor de banco): schema da lateral e do autocomplete relidos.
    pub fn use_db(&mut self, db: &str, cx: &mut Context<Self>) {
        if self.info.db.as_deref() == Some(db) {
            return;
        }
        self.info = Arc::new(ConnInfo { db: Some(db.to_string()), ..(*self.info).clone() });
        self.reload(cx);
    }

    pub fn set_limit(&mut self, limit: usize, cx: &mut Context<Self>) {
        self.limit = limit;
        cx.notify();
    }
}
