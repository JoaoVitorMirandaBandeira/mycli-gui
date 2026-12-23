//! `~/.config/my-gui/state.json`: a sessão da janela, no mesmo arquivo e formato da v1.
//! Gravação atômica (temporário 0600 + fsync + rename) e `.bak` com a última versão boa. Toda gravação passa
//! por [`atualiza`], com uma trava do processo: ler, mudar e gravar é um passo só, então duas gravações (a da
//! interface e a das larguras, em segundo plano) não apagam uma à outra.
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use mygui_core::session::{Session, SessionError};
use serde_json::Value;

/// A trava do processo: toda gravação do `state.json` segura esta trava do "ler" até o "gravar". Não é
/// reentrante: quem a segura não pode chamar outra gravação.
static ESCRITA: Mutex<()> = Mutex::new(());

/// Chave de topo do documento com a pendência de recuperação (#274): presente, com qualquer valor, enquanto o
/// aviso não foi confirmado no my-gui. O valor é `{"ilegivel": "<caminho>", "quando": <n>}` quando havia arquivo
/// ilegível guardado, ou `{"quando": <n>}` quando o `state.json` tinha sumido. `quando` muda a cada recuperação nova
/// ([`recuperacao_quando`]). Fica no próprio arquivo: sobrevive às gravações e ao fechamento do app.
pub const RECUPERADO: &str = "recuperado";

fn trava() -> MutexGuard<'static, ()> {
    ESCRITA.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `$HOME/.config/my-gui/state.json`.
pub fn path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| Path::new(&h).join(".config").join("my-gui").join("state.json"))
}

/// Lê o documento; se o arquivo estiver corrompido, usa o `.bak`. Nada legível dá `{}`.
pub fn load(path: &Path) -> Value {
    for p in [path.to_path_buf(), bak(path)] {
        if let Some(doc) = read_object(&p) {
            return doc;
        }
    }
    Value::Object(Default::default())
}

/// Como [`load`], mas sem o `{}` silencioso: se `state.json` ou o `.bak` existe e nenhum dos dois lê
/// como objeto, erro. Sem nenhum dos dois, `{}`. Ela aceita o `.bak`, que é a versão anterior: para decidir
/// por uma marca de segurança use [`load_estrito`] (o MCP, #41, usa essa).
pub fn load_checked(path: &Path) -> Result<Value, StateError> {
    let mut present = false;
    for p in [path.to_path_buf(), bak(path)] {
        if let Some(doc) = read_object(&p) {
            return Ok(doc);
        }
        // `exists()` dá `false` também em erro de permissão: aqui só a ausência conta como ausência
        present |= !matches!(fs::symlink_metadata(&p), Err(e) if e.kind() == io::ErrorKind::NotFound);
    }
    if present { Err(StateError::Unreadable(path.to_path_buf())) } else { Ok(Value::Object(Default::default())) }
}

/// Leitura estrita, só do `state.json`, sem cair no `.bak`: o `.bak` é o estado anterior, e numa decisão ou
/// numa gravação de permissão ele pode trazer uma marca de Produção que já saiu ou uma permissão já retirada.
/// Sem o arquivo e sem `.bak`: `{}`. Sem o arquivo mas com `.bak`, ou com o arquivo ilegível ou que não seja
/// objeto: erro.
pub fn load_estrito(path: &Path) -> Result<Value, StateError> {
    if existe(path) {
        return read_object(path).ok_or_else(|| StateError::Unreadable(path.to_path_buf()));
    }
    if existe(&bak(path)) {
        return Err(StateError::Ausente(path.to_path_buf()));
    }
    Ok(Value::Object(Default::default()))
}

/// Sessão salva; sem arquivo (ou sem `ui`) dá sessão vazia.
pub fn load_session(path: &Path) -> Session {
    Session::from_doc(&load(path))
}

/// Grava a sessão (com o histórico) e mantém o resto do documento.
pub fn save_session(path: &Path, session: &Session) -> Result<(), StateError> {
    atualiza(path, |doc| Ok(session.write_into(doc)?))
}

/// Conexões marcadas como somente leitura (#30): `connections.<alias>.read_only` no documento.
/// Fica no `state.json` e não no `~/.myclirc`, que o mycli também lê.
pub fn read_only_aliases(doc: &Value) -> HashSet<String> {
    let Some(map) = doc.get("connections").and_then(Value::as_object) else { return HashSet::new() };
    map.iter()
        .filter(|(_, v)| v.get("read_only").and_then(Value::as_bool) == Some(true))
        .map(|(alias, _)| alias.clone())
        .collect()
}

/// Ambiente explícito de uma conexão salva. Conexões legadas começam sem rótulo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Environment {
    #[default]
    Unspecified,
    Local,
    Staging,
    Production,
}

impl Environment {
    pub const ALL: [Self; 4] = [Self::Unspecified, Self::Local, Self::Staging, Self::Production];

    pub fn label(self) -> &'static str {
        match self {
            Self::Unspecified => "Sem ambiente",
            Self::Local => "Local",
            Self::Staging => "Homologação",
            Self::Production => "Produção",
        }
    }

    fn key(self) -> Option<&'static str> {
        match self {
            Self::Unspecified => None,
            Self::Local => Some("local"),
            Self::Staging => Some("staging"),
            Self::Production => Some("production"),
        }
    }
}

pub fn environments(doc: &Value) -> HashMap<String, Environment> {
    doc.get("connections")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(alias, options)| {
            let key = options.get("environment")?.as_str()?;
            Environment::ALL.into_iter().find(|e| e.key() == Some(key)).map(|e| (alias.clone(), e))
        })
        .collect()
}

pub fn set_read_only(path: &Path, old: Option<&str>, alias: &str, on: bool) -> Result<(), StateError> {
    atualiza(path, |doc| {
        // o ambiente é lido na mesma trava que grava, para não perder a marca de Produção no meio
        let env = environments(doc).get(old.unwrap_or(alias)).copied().unwrap_or_default();
        aplica_protecao(doc, old, alias, on, env)
    })
}

pub fn set_protection(
    path: &Path,
    old: Option<&str>,
    alias: &str,
    on: bool,
    env: Environment,
) -> Result<(), StateError> {
    atualiza(path, |doc| aplica_protecao(doc, old, alias, on, env))
}

fn aplica_protecao(
    doc: &mut Value,
    old: Option<&str>,
    alias: &str,
    on: bool,
    env: Environment,
) -> Result<(), StateError> {
    let root = raiz(doc)?;
    let map = root.entry("connections").or_insert_with(|| Value::Object(Default::default()));
    if !map.is_object() {
        *map = Value::Object(Default::default());
    }
    let map = map.as_object_mut().expect("objeto");
    for name in old.into_iter().chain([alias]) {
        if let Some(entry) = map.get_mut(name).and_then(Value::as_object_mut) {
            entry.remove("read_only");
            entry.remove("environment");
        }
        if map.get(name).and_then(Value::as_object).is_some_and(|e| e.is_empty()) {
            map.remove(name);
        }
    }
    if on || env.key().is_some() {
        let entry = map.entry(alias).or_insert_with(|| Value::Object(Default::default()));
        if !entry.is_object() {
            *entry = Value::Object(Default::default());
        }
        let entry = entry.as_object_mut().expect("objeto");
        if on {
            entry.insert("read_only".into(), Value::Bool(true));
        }
        if let Some(key) = env.key() {
            entry.insert("environment".into(), key.into());
        }
    }
    Ok(())
}

/// Preferência da interface ligada ou não: `prefs.<key>` no documento. Fica fora da seção `ui`,
/// que a sessão regrava inteira. Sem a chave (ou com valor estranho) vale desligada.
pub fn pref_flag(doc: &Value, key: &str) -> bool {
    pref(doc, key).and_then(Value::as_bool) == Some(true)
}

pub fn pref<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    doc.get("prefs")?.get(key)
}

/// Grava `prefs.<key>` e mantém o resto do documento.
pub fn set_pref_flag(path: &Path, key: &str, on: bool) -> Result<(), StateError> {
    set_pref(path, key, Value::Bool(on))
}

/// Grava um valor em `prefs.<key>`, preservando as outras preferências.
pub fn set_pref(path: &Path, key: &str, value: Value) -> Result<(), StateError> {
    atualiza(path, |doc| {
        let root = raiz(doc)?;
        let prefs = root.entry("prefs").or_insert_with(|| Value::Object(Default::default()));
        if !prefs.is_object() {
            *prefs = Value::Object(Default::default());
        }
        prefs.as_object_mut().expect("objeto").insert(key.into(), value);
        Ok(())
    })
}

/// Grava uma seção de topo (`<key>`) no `state.json` de forma atômica, mantendo `ui`, `hist` e o resto.
pub fn set_section(path: &Path, key: &str, value: Value) -> Result<(), StateError> {
    atualiza(path, |doc| {
        raiz(doc)?.insert(key.into(), value);
        Ok(())
    })
}

/// Grava a configuração da IA na seção `ai`: troca as chaves de configuração e mantém
/// `result_grants` (as permissões de "Perguntar ao resultado"), que a tela de configurações não edita.
pub fn set_ai_settings(path: &Path, settings: Value) -> Result<(), StateError> {
    atualiza(path, |doc| {
        let root = raiz(doc)?;
        let mut section = match settings {
            Value::Object(map) => map,
            _ => Default::default(),
        };
        if let Some(grants) = root.get("ai").and_then(|ai| ai.get("result_grants")) {
            section.insert("result_grants".into(), grants.clone());
        }
        root.insert("ai".into(), Value::Object(section));
        Ok(())
    })
}

const MIN_COL_WIDTH: f32 = 36.0;
const MAX_COL_WIDTH: f32 = 1200.0;
const MAX_GRID_TABLES: usize = 200;

/// Chave estável para guardar as larguras das colunas de uma tabela (`db.table`).
pub fn grid_table_key(db: &str, table: &str) -> String {
    if db.is_empty() { table.to_string() } else { format!("{db}.{table}") }
}

/// Larguras salvas das colunas de `table_key` (`grid_widths.<table_key>.<col>`), ignorando
/// valores corrompidos ou fora de `36.0..=1200.0`.
pub fn table_column_widths(doc: &Value, table_key: &str) -> HashMap<String, f32> {
    doc.get("grid_widths")
        .and_then(|g| g.get(table_key))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(col, v)| {
            let w = v.as_f64()? as f32;
            (w.is_finite() && (MIN_COL_WIDTH..=MAX_COL_WIDTH).contains(&w)).then(|| (col.clone(), w))
        })
        .collect()
}

/// Grava as larguras de `table_key` de forma atômica, preservando `ui`, `hist` e o resto.
/// Mapa vazio remove a entrada da tabela; o histórico de tabelas fica limitado a 200 entradas.
pub fn set_table_column_widths(path: &Path, table_key: &str, widths: &HashMap<String, f32>) -> Result<(), StateError> {
    atualiza(path, |doc| {
        let root = raiz(doc)?;
        let valid: serde_json::Map<String, Value> = widths
            .iter()
            .filter(|(_, w)| w.is_finite() && (MIN_COL_WIDTH..=MAX_COL_WIDTH).contains(w))
            .filter_map(|(k, w)| {
                serde_json::Number::from_f64(f64::from(w.round())).map(|n| (k.clone(), Value::Number(n)))
            })
            .collect();
        if valid.is_empty() {
            if let Some(map) = root.get_mut("grid_widths").and_then(Value::as_object_mut) {
                map.remove(table_key);
            }
        } else {
            let grid_widths = root.entry("grid_widths").or_insert_with(|| Value::Object(Default::default()));
            if !grid_widths.is_object() {
                *grid_widths = Value::Object(Default::default());
            }
            let map = grid_widths.as_object_mut().expect("objeto");
            map.remove(table_key);
            map.insert(table_key.to_string(), Value::Object(valid));
            while map.len() > MAX_GRID_TABLES {
                let Some(oldest) = map.keys().next().cloned() else { break };
                map.remove(&oldest);
            }
        }
        Ok(())
    })
}

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Io(#[from] io::Error),
    /// O arquivo existe, mas não lê como objeto JSON (#41). Quem recupera também confere o `.bak`.
    #[error("{} existe, mas não pôde ser lido como objeto JSON", .0.display())]
    Unreadable(PathBuf),
    /// O arquivo sumiu, mas o `.bak` existe (ex.: no meio de uma gravação): o estado atual não se sabe (#40).
    #[error("{} não existe, mas o .bak existe: o estado atual não se sabe", .0.display())]
    Ausente(PathBuf),
}

/// Caminho comum de toda gravação do `state.json`: com a trava, recupera pelo `.bak` se preciso, lê o
/// documento com [`load_estrito`], aplica `mudar` e grava. `mudar` não pode chamar outra gravação.
fn atualiza(path: &Path, mudar: impl FnOnce(&mut Value) -> Result<(), StateError>) -> Result<(), StateError> {
    edita(path, true, mudar)
}

/// Como [`atualiza`], sem recuperar pelo `.bak`: se o `state.json` não lê, recusa sem tocar em nada. Quem
/// decide por uma permissão (`ai_grant`, #40) usa esta.
pub(crate) fn atualiza_estrito(
    path: &Path,
    mudar: impl FnOnce(&mut Value) -> Result<(), StateError>,
) -> Result<(), StateError> {
    edita(path, false, mudar)
}

fn edita(
    path: &Path,
    recupera: bool,
    mudar: impl FnOnce(&mut Value) -> Result<(), StateError>,
) -> Result<(), StateError> {
    let _trava = trava();
    if recupera {
        recupera_sem_trava(path)?;
    }
    let mut doc = load_estrito(path)?;
    mudar(&mut doc)?;
    save(path, &doc)?;
    Ok(())
}

/// Abre o `state.json` com recuperação: se o arquivo está ilegível (ou sumiu) e o `.bak` lê, o `.bak` vira o
/// atual, o ilegível é guardado ao lado (`state.json.ilegivel`, 0600) e a pendência ([`RECUPERADO`]) entra no
/// próprio documento recuperado, na mesma escrita atômica. Se nenhum dos dois lê, erro, e nada é gravado. Com o
/// `state.json` legível, não faz nada.
pub fn recupera(path: &Path) -> Result<(), StateError> {
    let _trava = trava();
    recupera_sem_trava(path)
}

fn recupera_sem_trava(path: &Path) -> Result<(), StateError> {
    let Err(erro) = load_estrito(path) else { return Ok(()) };
    let Some(mut anterior) = read_object(&bak(path)) else { return Err(erro) };
    let tinha_arquivo = existe(path);
    let ilegivel = path.with_extension("json.ilegivel");
    // o ilegível leva o modo do principal: a troca vem antes de qualquer escrita, e a falha é erro. Link simbólico
    // não tem modo próprio (o `chmod` seguiria até o alvo, que não é deste arquivo): o link é que sai do caminho.
    if tinha_arquivo && !e_link(path)? {
        so_do_dono(path)?;
    }
    // sem arquivo ilegível agora, a pendência que o `.bak` já traz (com o ilegível de antes) não é rebaixada
    let mut aviso = if tinha_arquivo {
        serde_json::json!({ "ilegivel": ilegivel.display().to_string() })
    } else {
        anterior.get(RECUPERADO).cloned().unwrap_or_else(|| serde_json::json!({}))
    };
    // cada recuperação ganha um carimbo novo, maior que o da pendência que o `.bak` trazia (#274)
    let quando = agora_ns().max(recuperacao_quando(&anterior).saturating_add(1));
    if !aviso.is_object() {
        aviso = serde_json::json!({});
    }
    if let Some(aviso) = aviso.as_object_mut() {
        aviso.insert("quando".into(), quando.into());
    }
    raiz(&mut anterior)?.insert(RECUPERADO.into(), aviso);
    let tmp = grava_temporario(path, &anterior)?;
    if tinha_arquivo {
        // o ilegível sai do caminho antes do rename; a cópia anterior dele (se houver) é substituída
        fs::rename(path, &ilegivel)?;
    }
    fs::rename(&tmp, path)?;
    sincroniza_dir(path);
    Ok(())
}

/// A mensagem da pendência de recuperação do documento, enquanto a chave [`RECUPERADO`] existir. Só o OK do alerta
/// a tira ([`confirma_recuperacao`]).
pub fn recuperacao_pendente(doc: &Value) -> Option<String> {
    let aviso = doc.get(RECUPERADO)?;
    Some(match aviso.get("ilegivel").and_then(Value::as_str) {
        Some(ilegivel) => format!(
            "O state.json estava ilegível e foi recuperado da cópia anterior (state.json.bak). O arquivo ilegível foi guardado em {ilegivel}. Confira as marcas de Produção e somente leitura das conexões."
        ),
        None => "O state.json não existia e foi recuperado da cópia anterior (state.json.bak). Confira as marcas de Produção e somente leitura das conexões.".to_string(),
    })
}

/// A pendência de recuperação de `path`, se o arquivo lê. Sem arquivo legível, `None` (a janela já mostrou o erro).
pub fn aviso_pendente(path: &Path) -> Option<String> {
    recuperacao_pendente(&load_estrito(path).ok()?)
}

/// O carimbo da pendência de recuperação: muda a cada recuperação nova, então a janela sabe se o alerta já mostrou
/// aquela pendência. `0` se o documento não tem pendência ou se ela é de antes do carimbo.
pub fn recuperacao_quando(doc: &Value) -> u64 {
    doc.get(RECUPERADO).and_then(|aviso| aviso.get("quando")).and_then(Value::as_u64).unwrap_or(0)
}

/// O OK do alerta de recuperação (#274): na mesma escrita atômica que tira a pendência, grava no `state.json` as marcas
/// que a sessão conhece e o arquivo recuperado perdeu: Produção (`producao`) e somente leitura (`somente_leitura`).
/// Só acrescenta: nenhuma marca do arquivo sai, e em cada conexão só a chave da marca muda (o resto fica). Estrita,
/// como as decisões de segurança: se o arquivo não lê agora, erro e a pendência fica. Não recupera pelo `.bak`, senão
/// uma recuperação nova (que põe outra pendência) seria apagada na mesma trava, sem aviso.
pub fn confirma_recuperacao(
    path: &Path,
    producao: &HashSet<String>,
    somente_leitura: &HashSet<String>,
) -> Result<(), StateError> {
    atualiza_estrito(path, |doc| {
        let com_producao = environments(doc);
        let com_somente_leitura = read_only_aliases(doc);
        for alias in producao.iter().filter(|a| com_producao.get(*a) != Some(&Environment::Production)) {
            grava_marca(doc, alias, "environment", "production".into())?;
        }
        for alias in somente_leitura.iter().filter(|a| !com_somente_leitura.contains(*a)) {
            grava_marca(doc, alias, "read_only", Value::Bool(true))?;
        }
        raiz(doc)?.remove(RECUPERADO);
        Ok(())
    })
}

/// Grava `connections.<alias>.<chave>` no documento, criando o que falta e mantendo as outras chaves da conexão.
fn grava_marca(doc: &mut Value, alias: &str, chave: &str, valor: Value) -> Result<(), StateError> {
    let root = raiz(doc)?;
    let conexoes = root.entry("connections").or_insert_with(|| Value::Object(Default::default()));
    if !conexoes.is_object() {
        *conexoes = Value::Object(Default::default());
    }
    let conexoes = conexoes.as_object_mut().ok_or_else(|| io::Error::other("connections não é um objeto"))?;
    let conexao = conexoes.entry(alias).or_insert_with(|| Value::Object(Default::default()));
    if !conexao.is_object() {
        *conexao = Value::Object(Default::default());
    }
    let conexao = conexao.as_object_mut().ok_or_else(|| io::Error::other("a conexão não é um objeto"))?;
    conexao.insert(chave.into(), valor);
    Ok(())
}

/// Nanossegundos desde a época Unix: o carimbo de uma recuperação (0 se o relógio está antes dela).
fn agora_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Grava o documento de forma atômica, sem a trava: quem chama já a segura (ou é um teste). A versão anterior
/// vira `.bak` por cópia, então o `state.json` nunca some no meio; e só se ela for legível: um arquivo corrompido
/// não substitui o `.bak` bom.
pub(crate) fn save(path: &Path, doc: &Value) -> io::Result<()> {
    let tmp = grava_temporario(path, doc)?;
    if read_object(path).is_some() {
        // o `.bak` recebe os bytes do principal (lido agora) por um temporário próprio, com o mesmo 0600
        let anterior = fs::read(path)?;
        let bak_tmp = path.with_extension("json.bak.tmp");
        escreve_com_fsync(&bak_tmp, &anterior)?;
        fs::rename(&bak_tmp, bak(path))?;
    }
    fs::rename(&tmp, path)?;
    sincroniza_dir(path);
    Ok(())
}

/// Escreve o documento no temporário (com fsync) e devolve o caminho dele, pronto para o rename.
fn grava_temporario(path: &Path, doc: &Value) -> io::Result<PathBuf> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let raw = serde_json::to_string(doc).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    escreve_com_fsync(&tmp, raw.as_bytes())?;
    Ok(tmp)
}

/// Escreve `raw` em `destino` como arquivo novo só do dono (0600), com fsync. Um temporário antigo sai antes,
/// para o modo 0600 valer mesmo se ele tinha outra permissão.
fn escreve_com_fsync(destino: &Path, raw: &[u8]) -> io::Result<()> {
    _ = fs::remove_file(destino);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut f = opts.open(destino)?;
    f.write_all(raw)?;
    f.sync_all()
}

/// fsync do diretório: o rename sobrevive a queda de energia.
fn sincroniza_dir(path: &Path) {
    let dir = path.parent().unwrap_or(Path::new("."));
    if let Ok(d) = fs::File::open(dir) {
        _ = d.sync_all();
    }
}

#[cfg(unix)]
fn so_do_dono(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn so_do_dono(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// O caminho é um link simbólico (não segue o link: quem decide é o próprio caminho).
fn e_link(path: &Path) -> io::Result<bool> {
    Ok(fs::symlink_metadata(path)?.file_type().is_symlink())
}

/// O documento como objeto. [`load_estrito`] já garante isso; o erro cobre o caso de ele não ser.
fn raiz(doc: &mut Value) -> io::Result<&mut serde_json::Map<String, Value>> {
    doc.as_object_mut().ok_or_else(|| io::Error::other("state.json não é um objeto"))
}

fn bak(path: &Path) -> PathBuf {
    path.with_extension("json.bak")
}

/// Existe, mesmo sem conseguir ler (permissão, link quebrado): só a ausência conta como ausente.
fn existe(path: &Path) -> bool {
    !matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

fn read_object(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    let doc: Value = serde_json::from_str(&text).ok()?;
    doc.is_object().then_some(doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_core::history::HistEntry;
    use mygui_core::session::TabState;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mygui-state-{}-{name}", std::process::id()));
        _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn session(sql: &str) -> Session {
        Session {
            alias: "local".into(),
            dbs: Default::default(),
            act: 0,
            tabs: vec![TabState {
                title: "consulta".into(),
                sql: sql.into(),
                pinned: false,
                alias: "local".into(),
                db: "demo".into(),
                limit: 1000,
                chart: None,
            }],
            sidebar_hidden: false,
            hist: vec![],
            sidebar_width: None,
        }
    }

    #[test]
    fn ida_e_volta() {
        let p = dir("ida").join("state.json");
        save_session(&p, &session("select 1")).unwrap();
        assert_eq!(load_session(&p).tabs[0].sql, "select 1");
    }

    #[test]
    fn corrompido_cai_no_bak_e_nao_o_sobrescreve() {
        let p = dir("bak").join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap(); // agora o .bak é "bom"
        fs::write(&p, "{ truncado").unwrap();
        assert_eq!(load_session(&p).tabs[0].sql, "bom");
        // salvar em cima do arquivo corrompido não pode trocar o .bak bom por ele
        save_session(&p, &session("novo")).unwrap();
        assert_eq!(read_object(&bak(&p)).unwrap()["ui"]["tabs"][0]["sql"], "bom");
        assert_eq!(load_session(&p).tabs[0].sql, "novo");
    }

    #[test]
    fn preserva_hist_da_v1() {
        let p = dir("hist").join("state.json");
        let old = serde_json::json!({"sql": "antigo", "alias": "a", "db": "d", "t": 5});
        save(&p, &serde_json::json!({ "hist": [old] })).unwrap();
        // abrir e gravar sem mexer no histórico não o perde
        save_session(&p, &load_session(&p)).unwrap();
        assert_eq!(load(&p)["hist"][0], old);
        let mut s = load_session(&p);
        s.hist
            .insert(0, HistEntry { sql: "novo".into(), alias: "a".into(), db: "d".into(), t: 9, ..Default::default() });
        save_session(&p, &s).unwrap();
        assert_eq!(load_session(&p).hist.len(), 2);
        assert_eq!(load_session(&p).hist[0].sql, "novo");
    }

    #[cfg(unix)]
    #[test]
    fn arquivo_so_para_o_dono() {
        use std::os::unix::fs::PermissionsExt as _;
        let p = dir("perm").join("state.json");
        save_session(&p, &session("x")).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn sem_arquivo_da_sessao_vazia() {
        let p = dir("vazio").join("nao-existe.json");
        assert_eq!(load_session(&p), Session::default());
    }

    #[test]
    fn ambiente_segue_a_conexao_renomeada_e_preserva_a_sessao() {
        let p = dir("ambiente").join("state.json");
        save_session(&p, &session("select 1")).unwrap();
        assert!(environments(&load(&p)).is_empty());
        set_protection(&p, None, "prod", true, Environment::Production).unwrap();
        save_session(&p, &load_session(&p)).unwrap();
        set_protection(&p, Some("prod"), "demo", false, Environment::Staging).unwrap();
        assert_eq!(environments(&load(&p)), HashMap::from([("demo".into(), Environment::Staging)]));
        assert!(read_only_aliases(&load(&p)).is_empty());
        assert_eq!(load_session(&p).tabs[0].sql, "select 1");
        set_protection(&p, None, "demo", false, Environment::Unspecified).unwrap();
        assert!(environments(&load(&p)).is_empty());
    }

    #[test]
    fn somente_leitura_por_conexao() {
        let p = dir("ro").join("state.json");
        save_session(&p, &session("x")).unwrap();
        set_read_only(&p, None, "prod", true).unwrap();
        set_read_only(&p, None, "local", false).unwrap();
        assert_eq!(read_only_aliases(&load(&p)), HashSet::from(["prod".to_string()]));
        // gravar a sessão não perde a marca, e a marca não perde a sessão
        save_session(&p, &load_session(&p)).unwrap();
        assert!(read_only_aliases(&load(&p)).contains("prod"));
        assert_eq!(load_session(&p).tabs[0].sql, "x");
        // renomear leva a marca; desligar tira
        set_read_only(&p, Some("prod"), "producao", true).unwrap();
        assert_eq!(read_only_aliases(&load(&p)), HashSet::from(["producao".to_string()]));
        set_read_only(&p, None, "producao", false).unwrap();
        assert!(read_only_aliases(&load(&p)).is_empty());
        assert_eq!(load(&p)["connections"], serde_json::json!({}));
    }

    #[test]
    fn preferencia_sobrevive_a_sessao() {
        let p = dir("pref").join("state.json");
        assert!(!pref_flag(&load(&p), "pvInsOpen"));
        save_session(&p, &session("x")).unwrap();
        set_pref_flag(&p, "pvInsOpen", true).unwrap();
        // gravar a sessão regrava `ui`, mas não mexe em `prefs`; e a preferência não perde a sessão
        save_session(&p, &load_session(&p)).unwrap();
        assert!(pref_flag(&load(&p), "pvInsOpen"));
        assert_eq!(load_session(&p).tabs[0].sql, "x");
        set_pref_flag(&p, "pvInsOpen", false).unwrap();
        assert!(!pref_flag(&load(&p), "pvInsOpen"));
    }

    #[test]
    fn preferencia_ignora_formato_estranho() {
        assert!(!pref_flag(&serde_json::json!({"prefs": [1]}), "pvInsOpen"));
        assert!(!pref_flag(&serde_json::json!({"prefs": {"pvInsOpen": "1"}}), "pvInsOpen"));
        let p = dir("pref-estranho").join("state.json");
        save(&p, &serde_json::json!({"prefs": 3, "hist": []})).unwrap();
        set_pref_flag(&p, "pvInsOpen", true).unwrap();
        assert!(pref_flag(&load(&p), "pvInsOpen"));
        assert_eq!(load(&p)["hist"], serde_json::json!([]));
    }

    #[test]
    fn somente_leitura_ignora_formato_estranho() {
        assert!(read_only_aliases(&serde_json::json!({"connections": [1]})).is_empty());
        assert!(read_only_aliases(&serde_json::json!({"connections": {"a": {"read_only": "sim"}}})).is_empty());
    }

    #[test]
    fn secao_ai_sobrevive_a_sessao() {
        let p = dir("ai-sec").join("state.json");
        save_session(&p, &session("select 1")).unwrap();
        let ai = serde_json::json!({"provider": "claude-cli", "model": "sonnet"});
        set_section(&p, "ai", ai.clone()).unwrap();
        save_session(&p, &load_session(&p)).unwrap();
        assert_eq!(load(&p)["ai"], ai);
        assert_eq!(load_session(&p).tabs[0].sql, "select 1");
    }

    #[test]
    fn larguras_da_grade_sobrevivem_a_sessao_e_ignoram_invalidos() {
        let p = dir("widths").join("state.json");
        save_session(&p, &session("select 1")).unwrap();
        let key = grid_table_key("app", "clientes");
        assert_eq!(key, "app.clientes");
        assert_eq!(grid_table_key("", "t"), "t");

        let mut widths = HashMap::new();
        widths.insert("nome".into(), 240.0);
        widths.insert("id".into(), 64.0);
        widths.insert("lixo".into(), f32::NAN);
        widths.insert("enorme".into(), 9999.0);
        set_table_column_widths(&p, &key, &widths).unwrap();

        save_session(&p, &load_session(&p)).unwrap();
        let loaded = table_column_widths(&load(&p), &key);
        assert_eq!(loaded, HashMap::from([("nome".into(), 240.0), ("id".into(), 64.0)]));

        set_table_column_widths(&p, &key, &HashMap::new()).unwrap();
        assert!(table_column_widths(&load(&p), &key).is_empty());

        let weird = serde_json::json!({"grid_widths": {"app.clientes": {"a": "x", "b": 10.0, "c": 120.0}}});
        assert_eq!(table_column_widths(&weird, "app.clientes"), HashMap::from([("c".into(), 120.0)]));
    }

    #[test]
    fn carregamento_estrito_recusa_arquivo_ilegivel() {
        let p = dir("estrito").join("state.json");
        // sem arquivo nenhum: `{}`, como `load`
        assert_eq!(load_checked(&p).unwrap(), serde_json::json!({}));
        // o principal ilegível e sem `.bak`: erro (`load` daria `{}`, e a marca de Produção sumiria)
        fs::write(&p, "{ truncado").unwrap();
        assert!(matches!(load_checked(&p), Err(StateError::Unreadable(_))));
        assert_eq!(load(&p), serde_json::json!({}));
        // JSON que não é objeto também não conta
        fs::write(&p, "[1, 2]").unwrap();
        assert!(load_checked(&p).is_err());
        // principal ilegível com `.bak` bom: vale o `.bak`, como em `load`
        save(&p, &serde_json::json!({"connections": {"prod": {"environment": "production"}}})).unwrap();
        save(&p, &serde_json::json!({"connections": {}})).unwrap(); // agora o `.bak` é o de cima
        fs::write(&p, "{ truncado").unwrap();
        let doc = load_checked(&p).unwrap();
        assert_eq!(environments(&doc).get("prod"), Some(&Environment::Production));
        // sem o `.bak`, o principal ilegível volta a ser erro
        fs::remove_file(bak(&p)).unwrap();
        assert!(load_checked(&p).is_err());
        // principal ausente (instante do `rename` no `save`) e `.bak` corrompido: erro
        fs::remove_file(&p).unwrap();
        fs::write(bak(&p), "{ truncado").unwrap();
        assert!(load_checked(&p).is_err());
        // os dois ausentes: `{}`
        fs::remove_file(bak(&p)).unwrap();
        assert_eq!(load_checked(&p).unwrap(), serde_json::json!({}));
    }

    #[test]
    fn leitura_estrita_nunca_usa_o_bak() {
        let p = dir("estrito-sem-bak").join("state.json");
        // os dois ausentes: `{}`
        assert_eq!(load_estrito(&p).unwrap(), serde_json::json!({}));
        // o principal bom: lê, e o `.bak` não importa
        save(&p, &serde_json::json!({"a": 1})).unwrap();
        save(&p, &serde_json::json!({"a": 2})).unwrap();
        assert_eq!(load_estrito(&p).unwrap(), serde_json::json!({"a": 2}));
        // o principal ilegível: erro, mesmo com `.bak` bom (o `load_checked` daria o `.bak`)
        fs::write(&p, "{ truncado").unwrap();
        assert!(matches!(load_estrito(&p), Err(StateError::Unreadable(_))));
        assert_eq!(load_checked(&p).unwrap(), serde_json::json!({"a": 1}));
        // JSON que não é objeto: erro
        fs::write(&p, "[1, 2]").unwrap();
        assert!(matches!(load_estrito(&p), Err(StateError::Unreadable(_))));
        // principal ausente com `.bak`: erro
        fs::remove_file(&p).unwrap();
        assert!(matches!(load_estrito(&p), Err(StateError::Ausente(_))));
        // principal ausente e sem `.bak`: `{}`
        fs::remove_file(bak(&p)).unwrap();
        assert_eq!(load_estrito(&p).unwrap(), serde_json::json!({}));
    }

    #[test]
    fn recupera_pelo_bak_deixa_a_pendencia_no_arquivo_e_guarda_o_ilegivel() {
        let p = dir("recupera").join("state.json");
        save(&p, &serde_json::json!({"connections": {"prod": {"environment": "production"}}})).unwrap();
        save(&p, &serde_json::json!({"connections": {}})).unwrap(); // o `.bak` tem a marca
        fs::write(&p, "{ truncado").unwrap();
        recupera(&p).unwrap();
        let msg = aviso_pendente(&p).expect("a pendência fica no arquivo");
        assert!(msg.contains("ilegível") && msg.contains("state.json.ilegivel"), "{msg}");
        // o ilegível ficou ao lado (uma cópia só, 0600) e o `.bak` recuperado vale como atual
        let ilegivel = p.with_extension("json.ilegivel");
        assert_eq!(fs::read_to_string(&ilegivel).unwrap(), "{ truncado");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&ilegivel).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(environments(&load_estrito(&p).unwrap()).get("prod"), Some(&Environment::Production));
        // de novo: nada a recuperar, e a mesma pendência continua no arquivo
        recupera(&p).unwrap();
        assert_eq!(aviso_pendente(&p).as_deref(), Some(msg.as_str()));
    }

    /// Recuperação disparada por cada tipo de gravação (largura, preferência, proteção): a pendência fica no
    /// arquivo, e não só na memória do processo.
    #[test]
    fn gravacao_que_recupera_deixa_a_pendencia_no_arquivo() {
        type Gravacao = Box<dyn Fn(&Path) -> Result<(), StateError>>;
        let gravacoes: Vec<(&str, Gravacao)> = vec![
            ("largura", Box::new(|p| set_table_column_widths(p, "app.t", &HashMap::from([("id".into(), 64.0)])))),
            ("preferencia", Box::new(|p| set_pref_flag(p, "pvInsOpen", true))),
            ("protecao", Box::new(|p| set_protection(p, None, "outra", false, Environment::Staging))),
        ];
        for (nome, gravar) in gravacoes {
            let p = dir(&format!("pendencia-{nome}")).join("state.json");
            save_session(&p, &session("bom")).unwrap();
            save_session(&p, &session("mais novo")).unwrap();
            fs::write(&p, "{ truncado").unwrap();
            gravar(&p).unwrap();
            assert!(aviso_pendente(&p).is_some(), "{nome}");
            // outra leitura do arquivo, sem a memória deste processo, vê a mesma pendência
            assert!(recuperacao_pendente(&load(&p)).is_some(), "{nome}");
            assert_eq!(load_session(&p).tabs[0].sql, "bom", "{nome}");
        }
    }

    #[test]
    fn pendencia_sobrevive_a_gravacoes_e_a_nova_abertura() {
        let p = dir("pendencia-persiste").join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap();
        fs::write(&p, "{ truncado").unwrap();
        recupera(&p).unwrap();
        let msg = aviso_pendente(&p).unwrap();
        for i in 0..3 {
            set_pref_flag(&p, "pvInsOpen", i % 2 == 0).unwrap();
            save_session(&p, &session("x")).unwrap();
            set_table_column_widths(&p, "app.t", &HashMap::from([("id".into(), 64.0 + i as f32)])).unwrap();
        }
        // a nova abertura relê o arquivo do zero: a pendência continua, e a mesma
        recupera(&p).unwrap();
        assert_eq!(aviso_pendente(&p).as_deref(), Some(msg.as_str()));
        assert_eq!(load_session(&p).tabs[0].sql, "x");
    }

    /// Só o OK tira a pendência, e a conexão fica com as marcas que o arquivo recuperado tem.
    #[test]
    fn so_o_ok_tira_a_pendencia() {
        let p = dir("ok-pendencia").join("state.json");
        set_protection(&p, None, "prod", false, Environment::Production).unwrap();
        save_session(&p, &session("bom")).unwrap(); // o `.bak` tem a marca
        save_session(&p, &session("mais novo")).unwrap();
        fs::write(&p, "{ truncado").unwrap();
        recupera(&p).unwrap();
        assert!(aviso_pendente(&p).is_some());
        confirma_recuperacao(&p, &HashSet::new(), &HashSet::new()).unwrap();
        assert!(aviso_pendente(&p).is_none());
        assert_eq!(environments(&load(&p)).get("prod"), Some(&Environment::Production));
        assert_eq!(load_session(&p).tabs[0].sql, "bom");
    }

    /// Recuperação de um `state.json` com as `conexoes` dadas: o `.bak` tem o documento com `hist` e as conexões, e o
    /// principal (ilegível) vira o recuperado, com a pendência.
    fn recuperado(nome: &str, conexoes: Value) -> PathBuf {
        let p = dir(nome).join("state.json");
        save(&p, &serde_json::json!({ "connections": conexoes, "hist": [1] })).unwrap();
        save(&p, &serde_json::json!({ "hist": [2] })).unwrap(); // o `.bak` é o de cima
        fs::write(&p, "{ truncado").unwrap();
        recupera(&p).unwrap();
        assert!(aviso_pendente(&p).is_some());
        p
    }

    fn conjunto(itens: &[&str]) -> HashSet<String> {
        itens.iter().map(|s| s.to_string()).collect()
    }

    /// O OK grava no arquivo as marcas que a sessão conhece e ele perdeu, e tira a pendência na mesma escrita. Só a
    /// chave da marca muda na conexão: host e `ssh_host` ficam, e a conexão que não tem marca na sessão segue igual.
    #[test]
    fn ok_grava_no_arquivo_a_marca_que_so_a_memoria_tinha() {
        let p = recuperado(
            "ok-grava-marca",
            serde_json::json!({
                "outra": { "environment": "staging" },
                "prod": { "host": "db.exemplo", "ssh_host": "bastion" }
            }),
        );
        confirma_recuperacao(&p, &conjunto(&["local"]), &conjunto(&["prod"])).unwrap();
        assert!(aviso_pendente(&p).is_none());
        let doc = load_estrito(&p).unwrap();
        assert_eq!(environments(&doc).get("local"), Some(&Environment::Production));
        assert_eq!(environments(&doc).get("outra"), Some(&Environment::Staging));
        assert_eq!(read_only_aliases(&doc), HashSet::from(["prod".to_string()]));
        assert_eq!(
            doc["connections"]["prod"],
            serde_json::json!({ "host": "db.exemplo", "ssh_host": "bastion", "read_only": true })
        );
        assert_eq!(doc["hist"], serde_json::json!([1]));
    }

    /// O OK só acrescenta: marca do arquivo (Produção, somente leitura) não sai, mesmo sem a memória ter nada.
    #[test]
    fn ok_sem_marcas_da_memoria_nao_tira_nem_rebaixa_marca_do_arquivo() {
        let p = recuperado(
            "ok-nao-rebaixa",
            serde_json::json!({
                "prod": { "environment": "production", "read_only": true },
                "outra": { "environment": "staging" }
            }),
        );
        confirma_recuperacao(&p, &HashSet::new(), &HashSet::new()).unwrap();
        let doc = load_estrito(&p).unwrap();
        assert_eq!(environments(&doc).get("prod"), Some(&Environment::Production));
        assert_eq!(environments(&doc).get("outra"), Some(&Environment::Staging));
        assert_eq!(read_only_aliases(&doc), HashSet::from(["prod".to_string()]));
    }

    /// Marca que o arquivo já tem não é regravada, e a de somente leitura só entra se faltar.
    #[test]
    fn ok_com_marca_ja_no_arquivo_nao_mexe_nela() {
        let p =
            recuperado("ok-ja-tem", serde_json::json!({ "prod": { "environment": "production", "read_only": true } }));
        confirma_recuperacao(&p, &conjunto(&["prod"]), &conjunto(&["prod"])).unwrap();
        let doc = load_estrito(&p).unwrap();
        assert_eq!(doc["connections"]["prod"], serde_json::json!({ "environment": "production", "read_only": true }));
    }

    /// O carimbo da pendência muda a cada recuperação nova, e a mesma pendência (lida de novo) tem o mesmo carimbo.
    #[test]
    fn recuperacao_nova_tem_carimbo_novo() {
        let p = recuperado("carimbo", serde_json::json!({}));
        let primeiro = recuperacao_quando(&load(&p));
        assert!(primeiro > 0);
        assert_eq!(recuperacao_quando(&load(&p)), primeiro);
        fs::write(&p, "{ de novo truncado").unwrap();
        recupera(&p).unwrap();
        assert!(recuperacao_quando(&load(&p)) > primeiro);
    }

    /// O OK não recupera pelo `.bak`: com o principal ilegível de novo, recusa e não apaga a pendência.
    #[test]
    fn ok_com_principal_corrompido_de_novo_nao_recupera_nem_apaga() {
        let p = dir("ok-corrompido").join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap();
        fs::write(&p, "{ truncado").unwrap();
        recupera(&p).unwrap();
        fs::write(&p, "{ de novo truncado").unwrap();
        let sem = HashSet::new();
        assert!(matches!(confirma_recuperacao(&p, &sem, &sem), Err(StateError::Unreadable(_))));
        assert_eq!(fs::read_to_string(&p).unwrap(), "{ de novo truncado");
        // o `.bak` (a versão "bom", que a recuperação não mexe) lê: a próxima recuperação põe a pendência de volta
        recupera(&p).unwrap();
        assert!(aviso_pendente(&p).is_some());
    }

    /// Sem arquivo ilegível agora, a pendência que o `.bak` já traz mantém o caminho do ilegível guardado.
    #[test]
    fn sumido_depois_de_recuperacao_mantem_o_ilegivel_da_pendencia() {
        let p = dir("sumido-pendente").join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap();
        fs::write(&p, "{ truncado").unwrap();
        recupera(&p).unwrap();
        save_session(&p, &session("x")).unwrap(); // o `.bak` passa a ser o recuperado, com a pendência
        fs::remove_file(&p).unwrap();
        recupera(&p).unwrap();
        let msg = aviso_pendente(&p).unwrap();
        assert!(msg.contains("state.json.ilegivel"), "{msg}");
    }

    /// Link simbólico no lugar do principal: o alvo (um arquivo real, corrompido, 0644) não tem o modo trocado.
    #[cfg(unix)]
    #[test]
    fn link_para_arquivo_real_corrompido_nao_muda_o_modo_do_alvo() {
        use std::os::unix::fs::PermissionsExt as _;
        let d = dir("link-alvo");
        let p = d.join("state.json");
        let alvo = d.join("real.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap(); // o `.bak` é "bom"
        fs::write(&alvo, "{ truncado").unwrap();
        fs::set_permissions(&alvo, fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(&alvo, &p).unwrap();
        recupera(&p).unwrap();
        assert!(aviso_pendente(&p).is_some());
        assert_eq!(fs::metadata(&alvo).unwrap().permissions().mode() & 0o777, 0o644);
    }

    /// Larguras e a marca de Produção da mesma conexão, em threads, partindo de um principal corrompido cujo `.bak`
    /// ainda não tem a marca: a recuperação acontece uma vez, a pendência fica, e a marca e todas as larguras chegam.
    #[test]
    fn disputa_de_larguras_e_marca_da_mesma_conexao_partindo_de_principal_corrompido() {
        let p = dir("disputa-mesma-conexao").join("state.json");
        save_session(&p, &session("bom")).unwrap(); // o `.bak` que a recuperação usa não tem a marca
        save_session(&p, &session("mais novo")).unwrap();
        fs::write(&p, "{ truncado").unwrap();
        let widths: HashMap<String, f32> = HashMap::from([("nome".into(), 240.0)]);
        std::thread::scope(|s| {
            for i in 0..4 {
                let (p, widths) = (p.clone(), widths.clone());
                s.spawn(move || {
                    for j in 0..8 {
                        set_table_column_widths(&p, &format!("prod.t{i}_{j}"), &widths).unwrap();
                    }
                });
            }
            let p = p.clone();
            s.spawn(move || set_protection(&p, None, "prod", false, Environment::Production).unwrap());
        });
        let doc = load_estrito(&p).unwrap();
        assert!(recuperacao_pendente(&doc).is_some());
        assert_eq!(environments(&doc).get("prod"), Some(&Environment::Production));
        assert_eq!(doc["grid_widths"].as_object().unwrap().len(), 32);
    }

    #[test]
    fn gravar_com_principal_ilegivel_recupera_deixa_a_pendencia_e_mantem_o_bak_bom() {
        let p = dir("grava-recupera").join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap();
        fs::write(&p, "{ truncado").unwrap();
        save_session(&p, &session("novo")).unwrap();
        assert!(aviso_pendente(&p).is_some());
        assert_eq!(load_session(&p).tabs[0].sql, "novo");
        assert_eq!(read_object(&bak(&p)).unwrap()["ui"]["tabs"][0]["sql"], "bom");
    }

    #[test]
    fn principal_e_bak_ilegiveis_recusam_gravacao_sem_tocar_em_nada() {
        let p = dir("ambos-ilegiveis").join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap();
        fs::write(&p, "{ truncado").unwrap();
        fs::write(bak(&p), "{ tambem truncado").unwrap();
        assert!(matches!(recupera(&p), Err(StateError::Unreadable(_))));
        assert!(matches!(save_session(&p, &session("novo")), Err(StateError::Unreadable(_))));
        assert!(matches!(set_pref_flag(&p, "pvInsOpen", true), Err(StateError::Unreadable(_))));
        assert_eq!(fs::read_to_string(&p).unwrap(), "{ truncado");
        assert_eq!(fs::read_to_string(bak(&p)).unwrap(), "{ tambem truncado");
        assert!(!p.with_extension("json.ilegivel").exists());
        assert!(aviso_pendente(&p).is_none());
    }

    #[test]
    fn principal_sumido_recupera_do_bak_sem_guardar_nada() {
        let p = dir("sumido").join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap();
        fs::remove_file(&p).unwrap();
        recupera(&p).unwrap();
        assert!(aviso_pendente(&p).is_some_and(|m| m.contains("não existia")));
        assert!(!p.with_extension("json.ilegivel").exists());
        assert_eq!(load_session(&p).tabs[0].sql, "bom");
    }

    /// Link quebrado no lugar do principal: o rename leva o próprio link, e o chmod do ilegível (que segue o link)
    /// falha. A recuperação segue mesmo assim, porque o principal já saiu do caminho.
    #[cfg(unix)]
    #[test]
    fn recupera_mesmo_com_link_quebrado_no_lugar_do_principal() {
        let d = dir("link-quebrado");
        let p = d.join("state.json");
        save_session(&p, &session("bom")).unwrap();
        save_session(&p, &session("mais novo")).unwrap(); // o `.bak` é "bom"
        fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(d.join("nao-existe.json"), &p).unwrap();
        recupera(&p).unwrap();
        assert!(aviso_pendente(&p).is_some());
        assert_eq!(load_session(&p).tabs[0].sql, "bom");
    }

    #[test]
    fn larguras_nao_apagam_a_marca_de_producao() {
        let p = dir("largura-producao").join("state.json");
        set_protection(&p, None, "prod", false, Environment::Production).unwrap();
        set_table_column_widths(&p, "app.t", &HashMap::from([("id".into(), 64.0)])).unwrap();
        assert_eq!(environments(&load(&p)).get("prod"), Some(&Environment::Production));
        assert_eq!(table_column_widths(&load(&p), "app.t").len(), 1);
    }

    #[test]
    fn gravacoes_de_varias_threads_mantem_todas_as_secoes() {
        let p = dir("threads").join("state.json");
        save_session(&p, &session("x")).unwrap();
        let widths: HashMap<String, f32> = HashMap::from([("nome".into(), 240.0)]);
        std::thread::scope(|s| {
            for i in 0..4 {
                let (p, widths) = (p.clone(), widths.clone());
                s.spawn(move || {
                    for j in 0..8 {
                        let alias = format!("conn{i}_{j}");
                        set_table_column_widths(&p, &format!("db.t{i}_{j}"), &widths).unwrap();
                        set_protection(&p, None, &alias, false, Environment::Production).unwrap();
                        set_pref_flag(&p, &format!("pref{i}_{j}"), true).unwrap();
                        crate::ai_grant::grant(&p, &alias, &format!("u{i}_{j}@host:3306")).unwrap();
                        save_session(&p, &session("x")).unwrap();
                    }
                });
            }
        });
        let doc = load_estrito(&p).unwrap();
        assert_eq!(doc["grid_widths"].as_object().unwrap().len(), 32);
        assert_eq!(environments(&doc).len(), 32);
        assert_eq!(doc["prefs"].as_object().unwrap().len(), 32);
        assert_eq!(crate::ai_grant::grants(&doc).len(), 32);
        assert_eq!(load_session(&p).tabs[0].sql, "x");
    }

    #[test]
    fn leitor_estrito_nunca_recusa_durante_gravacoes_repetidas() {
        let p = dir("leitor").join("state.json");
        // duas gravações antes: o principal e o `.bak` já existem, então não há corrida de criação
        save_session(&p, &session("a")).unwrap();
        save_session(&p, &session("b")).unwrap();
        std::thread::scope(|s| {
            let p2 = p.clone();
            let escritor = s.spawn(move || {
                for i in 0..200 {
                    set_pref_flag(&p2, "pvInsOpen", i % 2 == 0).unwrap();
                }
            });
            while !escritor.is_finished() {
                load_estrito(&p).unwrap();
            }
        });
        assert!(load_estrito(&p).is_ok());
    }
}
