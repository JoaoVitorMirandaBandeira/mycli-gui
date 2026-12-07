//! `my-gui --mcp`: servidor MCP (Model Context Protocol) pela entrada e saída padrão (#41). Leva
//! as conexões salvas no `~/.myclirc` para o Claude Code/Desktop sem copiar senha para outro lugar.
//!
//! JSON-RPC 2.0, uma mensagem por linha. Sem janela nem GPUI: o processo vive enquanto o cliente
//! mantém a entrada aberta e sai quando ela fecha (nada fica órfão).
//!
//! Tudo aqui é somente leitura: `query` recusa escrita antes de ir ao servidor (o mesmo filtro
//! conservador do app) e cada sessão roda com `SET SESSION TRANSACTION READ ONLY`, para o servidor
//! recusar o que escapar do filtro. Toda chamada de ferramenta vai para o log do app.
use std::collections::HashMap;
use std::io::{self, BufRead, Write};

use mygui_db::{ConnInfo, DbError, ResultSet, SavedConnection, Session};
use serde_json::{Value, json};

/// Versões do protocolo que este servidor fala; a primeira é a preferida.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// Linhas devolvidas por `query` quando o cliente não pede outro número.
pub const DEFAULT_ROWS: usize = 100;
/// Teto de linhas por resultado em `query`, para não encher o contexto da IA.
pub const MAX_ROWS: usize = 1000;
/// Tamanho máximo de uma célula na resposta (o resto vira `…`).
const MAX_CELL: usize = 2000;
/// Tamanho máximo do SQL repetido no log.
const MAX_LOGGED_SQL: usize = 500;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// Mensagem devolvida quando `query` recebe algo que não é só leitura.
pub const REFUSED_WRITE: &str = "Recusado: pelo MCP do my-gui só passam leituras (SELECT, SHOW, EXPLAIN, DESCRIBE, WITH…). \
     Para alterar dados, abra a consulta no my-gui e execute lá.";

/// O servidor: as conexões salvas e as sessões já abertas (uma por conexão e banco).
pub struct Server {
    saved: Vec<SavedConnection>,
    sessions: HashMap<(String, Option<String>), Session>,
    log: fn(&str),
}

impl Server {
    pub fn new(saved: Vec<SavedConnection>, log: fn(&str)) -> Self {
        Server { saved, sessions: HashMap::new(), log }
    }

    /// Uma linha recebida → a resposta (nenhuma para notificações).
    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => return Some(error(Value::Null, PARSE_ERROR, &format!("JSON inválido: {e}"))),
        };
        let Some(obj) = msg.as_object() else {
            return Some(error(Value::Null, INVALID_REQUEST, "esperava um objeto JSON-RPC"));
        };
        let method = obj.get("method").and_then(Value::as_str);
        // sem `id` é notificação (`notifications/initialized`, `notifications/cancelled`…): sem resposta
        let id = obj.get("id").cloned()?;
        let Some(method) = method else {
            return Some(error(id, INVALID_REQUEST, "falta o método"));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        Some(match method {
            "initialize" => ok(id, initialize(&params)),
            "ping" => ok(id, json!({})),
            "tools/list" => ok(id, json!({ "tools": tools() })),
            "tools/call" => match self.call(&params) {
                Ok(result) => ok(id, result),
                Err(message) => error(id, INVALID_PARAMS, &message),
            },
            _ => error(id, METHOD_NOT_FOUND, &format!("método desconhecido: {method}")),
        })
    }

    /// `tools/call`: erro de parâmetro vira erro JSON-RPC; erro do banco vira resultado com
    /// `isError` (a IA lê a mensagem e tenta de outro jeito).
    fn call(&mut self, params: &Value) -> Result<Value, String> {
        let name = params.get("name").and_then(Value::as_str).ok_or("falta o nome da ferramenta")?;
        let args = params.get("arguments").cloned().unwrap_or(json!({}));
        let outcome = match name {
            "list_connections" => Ok(self.list_connections()),
            "list_databases" => self.list_databases(&args),
            "list_tables" => self.list_tables(&args),
            "describe_table" => self.describe_table(&args),
            "query" => self.query(&args),
            _ => return Err(format!("ferramenta desconhecida: {name}")),
        };
        Ok(match outcome {
            Ok(value) => json!({ "content": [{ "type": "text", "text": value.to_string() }] }),
            Err(message) => json!({ "content": [{ "type": "text", "text": message }], "isError": true }),
        })
    }

    fn list_connections(&self) -> Value {
        Value::Array(
            self.saved
                .iter()
                .map(|s| {
                    json!({
                        "name": s.alias,
                        "host": s.info.host,
                        "port": s.info.port,
                        "user": s.info.user,
                        "database": s.info.db,
                        "password_saved": s.info.password.is_some(),
                    })
                })
                .collect(),
        )
    }

    fn list_databases(&mut self, args: &Value) -> Result<Value, String> {
        let alias = text(args, "connection")?;
        (self.log)(&format!("mcp: list_databases em '{alias}'"));
        let dbs = self.with_session(alias, None, Session::databases)?;
        Ok(json!(dbs))
    }

    fn list_tables(&mut self, args: &Value) -> Result<Value, String> {
        let alias = text(args, "connection")?;
        let db = self.database(alias, args)?;
        (self.log)(&format!("mcp: list_tables em '{alias}' ({db})"));
        let schema = self.with_session(alias, Some(&db), Session::schema)?;
        Ok(Value::Array(schema.tables.iter().map(|t| json!({ "name": t.name, "view": t.view })).collect()))
    }

    fn describe_table(&mut self, args: &Value) -> Result<Value, String> {
        let alias = text(args, "connection")?;
        let table = text(args, "table")?.to_string();
        let db = self.database(alias, args)?;
        (self.log)(&format!("mcp: describe_table em '{alias}' ({db}.{table})"));
        let (columns, indexes, fks, incoming) = self.with_session(alias, None, |s| {
            let columns = s.columns(&db, std::slice::from_ref(&table))?;
            Ok((columns, s.indexes(&db, &table)?, s.foreign_keys(&db, &table)?, s.incoming_foreign_keys(&db, &table)?))
        })?;
        if columns.is_empty() {
            return Err(format!("tabela '{db}.{table}' não encontrada (ou sem permissão)"));
        }
        let fk_json = |fk: &mygui_db::ForeignKey| {
            json!({
                "name": fk.name,
                "columns": fk.columns,
                "references": format!("{}.{}", fk.ref_db, fk.ref_table),
                "referenced_columns": fk.ref_columns,
                "on_delete": fk.on_delete,
                "on_update": fk.on_update,
            })
        };
        Ok(json!({
            "database": db,
            "table": table,
            "columns": columns.iter().map(|(_, c)| json!({ "name": c.name, "type": c.ty, "key": c.key })).collect::<Vec<_>>(),
            "indexes": indexes.iter().map(|i| json!({ "name": i.name, "unique": i.unique, "columns": i.columns })).collect::<Vec<_>>(),
            "foreign_keys": fks.iter().map(fk_json).collect::<Vec<_>>(),
            "referenced_by": incoming
                .iter()
                .map(|i| {
                    json!({
                        "table": format!("{}.{}", i.db, i.table),
                        "name": i.fk.name,
                        "columns": i.fk.columns,
                        "referenced_columns": i.fk.ref_columns,
                        "on_delete": i.fk.on_delete,
                    })
                })
                .collect::<Vec<_>>(),
        }))
    }

    fn query(&mut self, args: &Value) -> Result<Value, String> {
        let alias = text(args, "connection")?;
        let sql = text(args, "sql")?.to_string();
        let max_rows = match args.get("max_rows") {
            None | Some(Value::Null) => DEFAULT_ROWS,
            Some(v) => v.as_u64().ok_or("max_rows precisa ser um número inteiro")?.clamp(1, MAX_ROWS as u64) as usize,
        };
        let db = match args.get("database").and_then(Value::as_str) {
            Some(d) if !d.is_empty() => Some(d.to_string()),
            _ => None,
        };
        let shown = clip(&sql, MAX_LOGGED_SQL);
        // recusa antes de conectar: a escrita nem chega ao servidor
        if !mygui_core::sql::is_read_only(&sql) {
            (self.log)(&format!("mcp: query RECUSADA em '{alias}' (não é só leitura): {shown}"));
            return Err(REFUSED_WRITE.into());
        }
        self.connection(alias)?;
        (self.log)(&format!("mcp: query em '{alias}': {shown}"));
        let sets = self.with_session(alias, db.as_deref(), |s| s.query(&sql, max_rows))?;
        Ok(Value::Array(sets.iter().map(result_json).collect()))
    }

    fn connection(&self, alias: &str) -> Result<&SavedConnection, String> {
        self.saved.iter().find(|s| s.alias == alias).ok_or_else(|| {
            let names: Vec<&str> = self.saved.iter().map(|s| s.alias.as_str()).collect();
            format!("conexão '{alias}' não encontrada (salvas: {})", names.join(", "))
        })
    }

    /// O banco pedido em `database` ou, sem ele, o da conexão salva.
    fn database(&self, alias: &str, args: &Value) -> Result<String, String> {
        match args.get("database").and_then(Value::as_str).filter(|d| !d.is_empty()) {
            Some(d) => Ok(d.to_string()),
            None => self
                .connection(alias)?
                .info
                .db
                .clone()
                .filter(|d| !d.is_empty())
                .ok_or_else(|| "informe database (a conexão não tem banco padrão)".to_string()),
        }
    }

    /// Roda `f` numa sessão somente leitura de `alias` (no banco `db`, se dado). Sessão que perdeu
    /// a conexão sai do cache: a próxima chamada reconecta.
    fn with_session<T>(
        &mut self,
        alias: &str,
        db: Option<&str>,
        f: impl FnOnce(&mut Session) -> Result<T, DbError>,
    ) -> Result<T, String> {
        let key = (alias.to_string(), db.map(str::to_string));
        if !self.sessions.contains_key(&key) {
            let mut info: ConnInfo = self.connection(alias)?.info.clone();
            if info.password.is_none() {
                return Err(format!(
                    "a conexão '{alias}' não tem senha salva no ~/.myclirc; salve a senha no my-gui para usá-la pelo MCP"
                ));
            }
            if let Some(db) = db {
                info.db = Some(db.to_string());
            }
            let session = Session::connect(&info).map_err(|e| format!("não conectou em '{alias}': {e}"))?;
            self.sessions.insert(key.clone(), session);
        }
        let session = self.sessions.get_mut(&key).expect("sessão recém-inserida");
        // a cada chamada: `query` truncada descarta o socket e a reconexão perde a trava
        let result = session.set_read_only().and_then(|()| f(session));
        result.map_err(|e| {
            if e.is_connectivity_error() {
                self.sessions.remove(&key);
            }
            e.to_string()
        })
    }
}

/// Atende até a entrada fechar. Erro só de E/S (a saída fechou, por exemplo).
pub fn serve(server: &mut Server, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = server.handle_line(&line) {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
    Ok(())
}

fn ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked.filter(|v| PROTOCOL_VERSIONS.contains(v)).unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "my-gui", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Conexões MySQL/MariaDB salvas no my-gui. Comece por list_connections. \
            Tudo é somente leitura: query recusa INSERT/UPDATE/DELETE/DDL.",
    })
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("falta {key}"))
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max).chain(['…']).collect() }
}

fn result_json(set: &ResultSet) -> Value {
    if set.columns.is_empty() {
        return json!({ "affected_rows": set.affected });
    }
    let rows: Vec<Value> = set
        .rows
        .iter()
        .map(|row| {
            Value::Array(row.iter().map(|c| c.as_deref().map_or(Value::Null, |c| clip(c, MAX_CELL).into())).collect())
        })
        .collect();
    json!({ "columns": set.columns, "rows": rows, "truncated": set.truncated })
}

fn tools() -> Value {
    let conn = json!({ "type": "string", "description": "nome da conexão salva (veja list_connections)" });
    let db = json!({ "type": "string", "description": "banco; sem ele, o banco padrão da conexão" });
    json!([
        {
            "name": "list_connections",
            "description": "Conexões MySQL/MariaDB salvas no my-gui (~/.myclirc), sem senha.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "list_databases",
            "description": "Bancos visíveis numa conexão.",
            "inputSchema": { "type": "object", "properties": { "connection": conn }, "required": ["connection"] },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "list_tables",
            "description": "Tabelas e views de um banco.",
            "inputSchema": {
                "type": "object",
                "properties": { "connection": conn, "database": db },
                "required": ["connection"],
            },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "describe_table",
            "description": "Colunas, índices, FKs que saem da tabela e FKs de outras tabelas que apontam para ela (referenced_by).",
            "inputSchema": {
                "type": "object",
                "properties": { "connection": conn, "database": db, "table": { "type": "string" } },
                "required": ["connection", "table"],
            },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "query",
            "description": format!(
                "Roda SQL somente leitura (SELECT, SHOW, EXPLAIN, DESCRIBE, WITH…); escrita é recusada. \
                 Devolve no máximo max_rows linhas por resultado (padrão {DEFAULT_ROWS}, teto {MAX_ROWS})."
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "connection": conn,
                    "sql": { "type": "string" },
                    "database": db,
                    "max_rows": { "type": "integer", "minimum": 1, "maximum": MAX_ROWS },
                },
                "required": ["connection", "sql"],
            },
            "annotations": { "readOnlyHint": true },
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        // porta 1: qualquer tentativa de conectar falha na hora, sem rede
        let saved = mygui_db::saved::parse(
            "[alias_dsn]\nlocal = mysql://root:demo@127.0.0.1:1/demo\nsem_senha = mysql://root@127.0.0.1:1/\n",
        );
        Server::new(saved, |_| {})
    }

    fn call(s: &mut Server, line: Value) -> Value {
        s.handle_line(&line.to_string()).expect("resposta")
    }

    fn tool(s: &mut Server, name: &str, args: Value) -> Value {
        call(
            s,
            json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": name, "arguments": args } }),
        )
    }

    #[test]
    fn inicializa_e_negocia_versao() {
        let mut s = server();
        let r = call(
            &mut s,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2024-11-05" } }),
        );
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(r["result"]["serverInfo"]["name"], "my-gui");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let r = call(
            &mut s,
            json!({ "jsonrpc": "2.0", "id": "a", "method": "initialize", "params": { "protocolVersion": "1999-01-01" } }),
        );
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
        assert_eq!(r["id"], "a");
    }

    #[test]
    fn notificacao_nao_tem_resposta() {
        let mut s = server();
        assert!(s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    }

    #[test]
    fn erros_do_protocolo() {
        let mut s = server();
        assert_eq!(s.handle_line("{nada").unwrap()["error"]["code"], PARSE_ERROR);
        assert_eq!(s.handle_line("[1]").unwrap()["error"]["code"], INVALID_REQUEST);
        let r = call(&mut s, json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }));
        assert_eq!(r["error"]["code"], METHOD_NOT_FOUND);
        let r = tool(&mut s, "drop_everything", json!({}));
        assert_eq!(r["error"]["code"], INVALID_PARAMS);
        assert_eq!(call(&mut s, json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }))["result"], json!({}));
    }

    #[test]
    fn lista_as_ferramentas_somente_leitura() {
        let mut s = server();
        let r = call(&mut s, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
        let names: Vec<&str> =
            r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["list_connections", "list_databases", "list_tables", "describe_table", "query"]);
        for t in r["result"]["tools"].as_array().unwrap() {
            assert_eq!(t["annotations"]["readOnlyHint"], true, "{t}");
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }

    #[test]
    fn lista_conexoes_sem_senha() {
        let mut s = server();
        let r = tool(&mut s, "list_connections", json!({}));
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        let list: Value = serde_json::from_str(text).unwrap();
        assert_eq!(list[0]["name"], "local");
        assert_eq!(list[0]["password_saved"], true);
        assert_eq!(list[1]["password_saved"], false);
        assert!(list[0].get("password").is_none());
        assert!(!text.contains(":demo"));
    }

    #[test]
    fn delete_e_recusado_sem_ir_ao_servidor() {
        let mut s = server();
        for sql in ["DELETE FROM pedidos", "UPDATE t SET a = 1", "SELECT 1; DROP TABLE t", "SELECT * FROM t FOR UPDATE"]
        {
            let r = tool(&mut s, "query", json!({ "connection": "local", "sql": sql }));
            assert_eq!(r["result"]["isError"], true, "{sql}");
            assert_eq!(r["result"]["content"][0]["text"], REFUSED_WRITE, "{sql}");
        }
        assert!(s.sessions.is_empty(), "não pode ter conectado");
    }

    #[test]
    fn erros_de_uso_viram_resultado_com_is_error() {
        let mut s = server();
        let r = tool(&mut s, "query", json!({ "connection": "nenhuma", "sql": "SELECT 1" }));
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("salvas: local, sem_senha"));
        let r = tool(&mut s, "query", json!({ "connection": "sem_senha", "sql": "SELECT 1" }));
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("não tem senha salva"));
        let r = tool(&mut s, "list_tables", json!({ "connection": "sem_senha" }));
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("informe database"));
        let r = tool(&mut s, "query", json!({ "connection": "local" }));
        assert_eq!(r["result"]["content"][0]["text"], "falta sql");
        let r = tool(&mut s, "query", json!({ "connection": "local", "sql": "SELECT 1", "max_rows": "dez" }));
        assert_eq!(r["result"]["isError"], true);
        let r = tool(&mut s, "list_databases", json!({ "connection": "local" }));
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().starts_with("não conectou em 'local'"));
    }

    #[test]
    fn serve_responde_uma_linha_por_pedido_e_sai_no_fim_da_entrada() {
        let mut s = server();
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n\
                     {\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\
                     {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n";
        let mut out = Vec::new();
        serve(&mut s, input.as_bytes(), &mut out).unwrap();
        let lines: Vec<Value> =
            String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0]["id"].clone(), lines[1]["id"].clone()), (json!(1), json!(2)));
    }

    #[test]
    fn corta_celula_grande() {
        assert_eq!(clip("abc", 5), "abc");
        assert_eq!(clip("áéíóú!", 3), "áéí…");
    }
}
