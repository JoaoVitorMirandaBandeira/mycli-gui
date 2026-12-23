//! Um destino de conexão (alias + banco): dados de conexão, schema (para o autocomplete e a
//! lateral), os bancos do servidor e o status. Cada aba aponta para um destino; abas no mesmo
//! alias e banco compartilham este estado. Trocar de conexão ou de banco numa aba troca o
//! destino só dela. As abas percebem o `info` novo na próxima execução e reconectam.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::{AppContext as _, Context, SharedString, Task};
use mygui_core::session::UNLIMITED;
use mygui_db::objects::DbObjects;
use mygui_db::{ConnInfo, DbError, DbResult, ForeignKey, Schema, Session, TlsState};

pub enum Status {
    Connecting,
    Connected {
        version: SharedString,
        /// O TLS da sessão (`Ssl_cipher`); falha ao ler é `Unknown`, não "sem TLS" (#174).
        tls: TlsState,
    },
    Failed(SharedString),
    /// Senha omitida (`usuário@host`): a janela pergunta antes de conectar.
    NeedsPassword,
    /// `1045 Access denied`: usuário ou senha recusados; a janela pergunta de novo.
    Denied(SharedString),
    /// A senha do usuário expirou (`1862` ao conectar, `1820` numa sessão restrita, #288): a janela
    /// oferece a troca. O texto é o motivo para o usuário (sem senha e sem texto do servidor).
    SenhaExpirada(SharedString),
    /// A chave SSH do túnel (`destino`) pede frase e a janela precisa perguntá-la (#29). `recusada`:
    /// a frase informada ou a do cofre não abriu a chave. `detalhe`: o que o `ssh` disse.
    NeedsPassphrase {
        destino: SharedString,
        recusada: bool,
        detalhe: SharedString,
    },
    /// O usuário desconectou: nenhuma sessão aberta. O clique no estado ou uma consulta reconecta.
    Disconnected,
}

impl Status {
    /// A janela precisa pedir a senha para seguir.
    pub fn needs_password(&self) -> bool {
        matches!(self, Status::NeedsPassword | Status::Denied(_))
    }

    /// A janela precisa pedir a frase da chave SSH do túnel (#29). Não é a senha do banco.
    pub fn needs_passphrase(&self) -> bool {
        matches!(self, Status::NeedsPassphrase { .. })
    }

    /// A conexão espera a troca da senha expirada (#288). Não é o pedido de senha: ele descartaria a atual.
    pub fn needs_troca_senha(&self) -> bool {
        matches!(self, Status::SenhaExpirada(_))
    }

    /// A conexão espera a frase deste destino SSH.
    pub fn needs_passphrase_for(&self, destino: &str) -> bool {
        matches!(self, Status::NeedsPassphrase { destino: d, .. } if d.as_ref() == destino)
    }
}

/// Opções de "linhas máx.": as da v1 e o ilimitado.
pub const PAGED: usize = i32::MAX as usize;
pub const LIMITS: [usize; 6] = [200, 1000, 5000, 20000, PAGED, UNLIMITED];

/// Rótulo de uma opção de "linhas máx." no menu.
pub fn limit_label(limit: usize) -> String {
    match limit {
        PAGED => "sob demanda".into(),
        UNLIMITED => "ilimitado".into(),
        _ => limit.to_string(),
    }
}

/// Objetos (procedures, functions, triggers e events) de um banco, lidos para a lateral (#35). Um
/// tipo sem permissão fica dentro de `result` como motivo; `Err` é a leitura inteira que falhou.
pub struct ObjectsRead {
    pub db: String,
    pub result: Result<DbObjects, SharedString>,
}

/// Os objetos de `db` numa conexão própria, como as colunas: a da janela segue livre.
fn read_objects(info: &ConnInfo, db: &str) -> DbResult<DbObjects> {
    Session::connect(info)?.db_objects(db)
}

pub struct Connection {
    pub environment: mygui_db::state_file::Environment,
    pub info: Arc<ConnInfo>,
    /// Nome da conexão salva em uso (`None` quando veio de `MYGUI_DSN` sem alias).
    pub alias: Option<String>,
    /// Somente leitura (#30): a aba recusa escrita antes de enviar ao servidor.
    pub read_only: bool,
    pub schema: Arc<Schema>,
    pub databases: Arc<Vec<String>>,
    pub status: Status,
    /// Falha ao ler schema ou bancos com a conexão de pé: a conexão segue `Connected`.
    pub warning: Option<SharedString>,
    _load: Task<()>,
    /// Tabelas com a leitura de colunas em andamento (não se pede duas vezes).
    loading_columns: HashSet<String>,
    /// FKs que saem de cada tabela (banco, tabela), lidas uma vez: só o ⟳ (`reload`) as esquece.
    fks: HashMap<(String, String), Arc<Vec<ForeignKey>>>,
    /// Muda a cada `reload`: a leitura de colunas de um schema velho é descartada.
    generation: u64,
    _columns: Vec<Task<()>>,
    /// Objetos do banco do schema, lidos uma vez até o ⟳ (ou a desconexão) os esquecer.
    objects: Option<Arc<ObjectsRead>>,
    /// A leitura dos objetos está em andamento (não se pede duas vezes).
    loading_objects: bool,
    _objects: Task<()>,
}

impl Connection {
    pub fn new(info: ConnInfo, alias: Option<String>, cx: &mut Context<Self>) -> Self {
        let mut this = Connection {
            info: Arc::new(info),
            alias,
            read_only: false,
            environment: Default::default(),
            schema: Arc::default(),
            databases: Arc::default(),
            status: Status::Connecting,
            warning: None,
            _load: Task::ready(()),
            loading_columns: HashSet::new(),
            fks: HashMap::new(),
            generation: 0,
            _columns: vec![],
            objects: None,
            loading_objects: false,
            _objects: Task::ready(()),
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

    /// Desconectou pelo menu: esquece schema e bancos e descarta a leitura em andamento. As
    /// sessões das abas são fechadas pela janela (`MainWindow::disconnect`).
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.loading_columns.clear();
        self.fks.clear();
        self._columns.clear();
        self.objects = None;
        self.loading_objects = false;
        self._objects = Task::ready(());
        self._load = Task::ready(());
        self.schema = Arc::default();
        self.databases = Arc::default();
        self.warning = None;
        self.status = Status::Disconnected;
        cx.notify();
    }

    pub fn is_disconnected(&self) -> bool {
        matches!(self.status, Status::Disconnected)
    }

    /// Conecta e lê schema e bancos em segundo plano; a janela abre sem esperar.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.warning = None;
        self.generation += 1;
        self.loading_columns.clear();
        self.fks.clear();
        self._columns.clear();
        // o ⟳ relê também os objetos: a próxima exibição da lateral os pede de novo
        self.objects = None;
        self.loading_objects = false;
        self._objects = Task::ready(());
        if self.info.password.is_none() {
            // sem senha não há o que tentar: o servidor responderia 1045 só para sabermos que falta
            self.status = Status::NeedsPassword;
            self._load = Task::ready(());
            cx.notify();
            return;
        }
        self.status = Status::Connecting;
        let info = self.info.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info)?;
            // se a consulta falhar, fica o rótulo provisório do handshake; a conexão segue
            _ = s.read_server_label();
            // sem TLS pedido não há o que consultar: poupa uma ida ao servidor
            let tls = if info.ssl() { TlsState::from_query(s.ssl_cipher()) } else { TlsState::Plain };
            // só a falha ao conectar derruba a conexão; schema e bancos que falham viram aviso
            let (schema, databases) = (s.schema(), s.databases());
            Ok::<_, DbError>((s.server_label().to_string(), tls, schema, databases))
        });
        self._load = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |this, cx| {
                match r {
                    Ok((version, tls, schema, databases)) => {
                        this.status = Status::Connected { version: version.into(), tls };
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
                    Err(e) if e.is_access_denied() => this.status = Status::Denied(e.to_string().into()),
                    Err(e) if e.is_senha_expirada() => this.status = Status::SenhaExpirada(e.to_string().into()),
                    Err(DbError::TunnelFrasePedida(destino, detalhe)) => {
                        this.status = Status::NeedsPassphrase {
                            destino: destino.into(),
                            recusada: false,
                            detalhe: detalhe.into(),
                        }
                    }
                    Err(DbError::TunnelFraseRecusada(destino, detalhe)) => {
                        this.status =
                            Status::NeedsPassphrase { destino: destino.into(), recusada: true, detalhe: detalhe.into() }
                    }
                    Err(e) => this.status = Status::Failed(e.to_string().into()),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Uma consulta de aba recebeu `1820` (sessão restrita de senha expirada, #288): a conexão passa a
    /// pedir a troca. Só vale para os dados que a consulta usou; se a conexão foi editada depois, o erro é
    /// de outra conexão e fica só na aba.
    pub fn senha_expirou(&mut self, usado: &ConnInfo, motivo: String, cx: &mut Context<Self>) {
        if *self.info != *usado || !matches!(self.status, Status::Connected { .. }) {
            return;
        }
        self.status = Status::SenhaExpirada(motivo.into());
        cx.notify();
    }

    /// As FKs de `db.table`, se já foram lidas desde o último ⟳.
    pub fn cached_fks(&self, db: &str, table: &str) -> Option<Arc<Vec<ForeignKey>>> {
        self.fks.get(&(db.to_string(), table.to_string())).cloned()
    }

    /// De qual leitura do schema vale o que está guardado (muda a cada ⟳).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Guarda as FKs lidas, se o ⟳ não passou no meio da leitura (`generation` é a de antes).
    pub fn store_fks(&mut self, generation: u64, db: String, table: String, fks: Arc<Vec<ForeignKey>>) {
        if generation == self.generation {
            self.fks.insert((db, table), fks);
        }
    }

    /// A leitura de colunas dessa tabela está em andamento?
    pub fn is_loading_columns(&self, table: &str) -> bool {
        self.loading_columns.contains(table)
    }

    /// Lê, em segundo plano, as colunas das tabelas pedidas que ainda não as têm (a lista lateral
    /// ao abrir ▥ e o autocomplete para as tabelas que o código cita). Sem a consulta única de
    /// todas as colunas do banco, que travava os bancos grandes.
    pub fn ensure_columns<'a>(&mut self, names: impl IntoIterator<Item = &'a str>, cx: &mut Context<Self>) {
        let wanted: Vec<String> =
            self.schema.missing_columns(names).into_iter().filter(|t| !self.loading_columns.contains(t)).collect();
        if wanted.is_empty() || !matches!(self.status, Status::Connected { .. }) {
            return;
        }
        self.loading_columns.extend(wanted.iter().cloned());
        let (info, db, generation) = (self.info.clone(), self.schema.db.clone(), self.generation);
        let tables = wanted.clone();
        let work = cx.background_spawn(async move {
            let mut s = Session::connect(&info)?;
            s.columns(&db, &tables)
        });
        let task = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                for t in &wanted {
                    this.loading_columns.remove(t);
                }
                match r {
                    Ok(rows) => Arc::make_mut(&mut this.schema).set_columns(&wanted, rows),
                    Err(e) => {
                        // fica como lida (vazia): senão cada tecla pediria de novo; o ⟳ tenta outra vez
                        Arc::make_mut(&mut this.schema).set_columns(&wanted, vec![]);
                        this.warning = Some(format!("colunas: {e}").into());
                    }
                }
                cx.notify();
            });
        });
        self._columns.retain(|_| !self.loading_columns.is_empty());
        self._columns.push(task);
    }

    /// Os objetos do banco do schema, se já foram lidos desde o último ⟳ e são deste banco.
    pub fn objects(&self) -> Option<Arc<ObjectsRead>> {
        self.objects.clone().filter(|o| o.db == self.schema.db)
    }

    /// Lê, em segundo plano, os objetos do banco do schema. A lateral chama ao mostrar a conexão
    /// ativa: a leitura é preguiçosa e não atrasa a lista de tabelas (que já está lida). Uma vez
    /// por banco até o ⟳; uma falha fica registrada, para não pedir de novo a cada quadro.
    pub fn ensure_objects(&mut self, cx: &mut Context<Self>) {
        let db = self.schema.db.clone();
        if db.is_empty() || self.loading_objects || self.objects.is_some() {
            return;
        }
        if !matches!(self.status, Status::Connected { .. }) {
            return;
        }
        self.loading_objects = true;
        let (info, generation) = (self.info.clone(), self.generation);
        let read_db = db.clone();
        let work = cx.background_spawn(async move { read_objects(&info, &read_db) });
        self._objects = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |this, cx| {
                // um ⟳ ou uma desconexão no meio já zerou o estado: a leitura velha não vale
                if this.generation != generation {
                    return;
                }
                this.loading_objects = false;
                let result = r.map_err(|e| SharedString::from(e.to_string()));
                this.objects = Some(Arc::new(ObjectsRead { db, result }));
                cx.notify();
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_missing_or_denied_password_asks() {
        assert!(Status::NeedsPassword.needs_password());
        assert!(Status::Denied("x".into()).needs_password());
        assert!(!Status::Connecting.needs_password());
        assert!(!Status::Failed("x".into()).needs_password());
        // desconectar não pede senha: o clique no estado só reconecta
        assert!(!Status::Disconnected.needs_password());
        assert!(!Status::Connected { version: "8".into(), tls: TlsState::Plain }.needs_password());
    }

    #[test]
    fn senha_expirada_pede_a_troca_e_nao_a_senha() {
        let expirou = Status::SenhaExpirada("A senha do usuário expirou.".into());
        assert!(expirou.needs_troca_senha());
        // a troca não é o pedido de senha: o pedido descartaria a senha atual, que é a que o servidor recusou
        assert!(!expirou.needs_password());
        assert!(!expirou.needs_passphrase());
        assert!(!Status::Denied("x".into()).needs_troca_senha());
        assert!(!Status::Connected { version: "8".into(), tls: TlsState::Plain }.needs_troca_senha());
    }

    #[test]
    fn frase_da_chave_ssh_nao_e_senha_do_banco() {
        let pede =
            Status::NeedsPassphrase { destino: "bastion".into(), recusada: false, detalhe: "Permission denied".into() };
        assert!(pede.needs_passphrase());
        assert!(pede.needs_passphrase_for("bastion"));
        assert!(!pede.needs_passphrase_for("outro"));
        assert!(!pede.needs_password(), "a frase do túnel não pode mexer na senha do banco");
        assert!(!Status::NeedsPassword.needs_passphrase());
    }
}
