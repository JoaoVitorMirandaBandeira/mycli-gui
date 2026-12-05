//! Um destino de conexão (alias + banco): dados de conexão, schema (para o autocomplete e a
//! lateral), os bancos do servidor e o status. Cada aba aponta para um destino; abas no mesmo
//! alias e banco compartilham este estado. Trocar de conexão ou de banco numa aba troca o
//! destino só dela. As abas percebem o `info` novo na próxima execução e reconectam.
use std::sync::Arc;

use gpui_kit::{AppContext as _, Context, SharedString, Task};
use mygui_db::{ConnInfo, DbError, Schema, Session};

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
    pub schema: Arc<Schema>,
    pub databases: Arc<Vec<String>>,
    pub status: Status,
    /// Falha ao ler schema ou bancos com a conexão de pé: a conexão segue `Connected`.
    pub warning: Option<SharedString>,
    _load: Task<()>,
}

impl Connection {
    pub fn new(info: ConnInfo, alias: Option<String>, cx: &mut Context<Self>) -> Self {
        let mut this = Connection {
            info: Arc::new(info),
            alias,
            schema: Arc::default(),
            databases: Arc::default(),
            status: Status::Connecting,
            warning: None,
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

    /// Novos dados de conexão (a conexão salva foi editada): reconecta com eles.
    pub fn set_info(&mut self, info: ConnInfo, cx: &mut Context<Self>) {
        if *self.info == info {
            return;
        }
        self.info = Arc::new(info);
        self.reload(cx);
    }

    /// Conecta e lê schema e bancos em segundo plano; a janela abre sem esperar.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.status = Status::Connecting;
        self.warning = None;
        let info = self.info.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info)?;
            // se a consulta falhar, fica o rótulo provisório do handshake; a conexão segue
            _ = s.read_server_label();
            // só a falha ao conectar derruba a conexão; schema e bancos que falham viram aviso
            let (schema, databases) = (s.schema(), s.databases());
            Ok::<_, DbError>((s.server_label().to_string(), schema, databases))
        });
        self._load = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |this, cx| {
                match r {
                    Ok((version, schema, databases)) => {
                        this.status = Status::Connected { version: version.into() };
                        let mut errors = vec![];
                        match schema {
                            Ok(schema) => this.schema = Arc::new(schema),
                            Err(e) => errors.push(format!("tabelas: {e}")),
                        }
                        match databases {
                            Ok(databases) => this.databases = Arc::new(databases),
                            Err(e) => errors.push(format!("bancos: {e}")),
                        }
                        this.warning = (!errors.is_empty()).then(|| errors.join(" · ").into());
                    }
                    Err(e) => this.status = Status::Failed(e.to_string().into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }
}
