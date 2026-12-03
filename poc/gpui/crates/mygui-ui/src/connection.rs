//! O servidor da janela: dados de conexão, estado e schema (para o autocomplete e a lateral).
//! Cada aba abre a própria sessão; esta só confere a conexão e lê o schema.
use std::sync::Arc;

use gpui_kit::{AppContext as _, Context, SharedString, Task};
use mygui_db::{ConnInfo, DbError, Schema, Session};

pub enum Status {
    Connecting,
    Connected { version: SharedString },
    Failed(SharedString),
}

pub struct Connection {
    pub info: Arc<ConnInfo>,
    pub schema: Arc<Schema>,
    pub status: Status,
    _load: Task<()>,
}

impl Connection {
    pub fn new(info: ConnInfo, cx: &mut Context<Self>) -> Self {
        let mut this = Connection {
            info: Arc::new(info),
            schema: Arc::default(),
            status: Status::Connecting,
            _load: Task::ready(()),
        };
        this.reload(cx);
        this
    }

    /// Conecta e lê o schema em segundo plano; a janela abre sem esperar.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.status = Status::Connecting;
        let info = self.info.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info)?;
            Ok::<_, DbError>((s.server_version(), s.schema()?))
        });
        self._load = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |this, cx| {
                match r {
                    Ok((version, schema)) => {
                        this.status = Status::Connected { version: version.into() };
                        this.schema = Arc::new(schema);
                    }
                    Err(e) => this.status = Status::Failed(e.to_string().into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }
}
