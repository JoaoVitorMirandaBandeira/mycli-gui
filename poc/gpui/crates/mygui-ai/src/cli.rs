//! Execução dos CLIs locais de IA (`claude`, `gemini`, `codex`, `grok`).
//!
//! O prompt vai sempre fora da linha de comando (para não aparecer no `ps`): via `stdin` no Claude,
//! no Gemini e no Codex; num arquivo temporário privado, passado por `--prompt-file`, no Grok (ver
//! [`PastaGrok`]). O processo filho é encerrado imediatamente em qualquer cancelamento ou fechamento
//! (`Cancel` ou [`close_all`]), garantindo zero processos órfãos, e o arquivo do Grok é apagado.
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, ErrorKind, Read as _, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::client::{AiError, MAX_TEXT};
use crate::sse::{Event, parse_anthropic_value};
use crate::{Config, Prompt, Provider};

const MAX_STDERR: usize = 16 * 1024;

pub(crate) type ChildSlot = Arc<Mutex<Option<Child>>>;

static ACTIVE: Mutex<Vec<Weak<Mutex<Option<Child>>>>> = Mutex::new(Vec::new());

/// Pastas temporárias do Grok ainda existentes. `close_all` as apaga ao fechar o app, mesmo que a
/// thread da chamada ainda não tenha rodado o `Drop` de [`PastaGrok`].
static PASTAS_GROK: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Trava dos testes que criam CLIs falsos ou que chamam `close_all` (que mata todos os processos
/// ativos). Compartilhada com `claude_mcp`: um teste por vez, e nenhum fork enquanto um script é escrito.
#[cfg(test)]
pub(crate) static CLI_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Sinal de cancelamento compartilhado entre a interface e a thread de streaming. Em provedores
/// via subprocesso (`ClaudeCli`), cancelar mata o processo filho na hora, sem esperar a próxima
/// linha de saída.
#[derive(Default)]
pub struct Cancel {
    flag: AtomicBool,
    child: Mutex<Option<ChildSlot>>,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Marca como cancelado e mata imediatamente o processo filho ativo, se houver.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        let slot = self.child.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(slot) = slot
            && let Ok(mut guard) = slot.lock()
            && let Some(child) = guard.as_mut()
        {
            _ = child.kill();
        }
    }

    /// Associa um processo filho recém-criado; devolve `false` se o cancelamento já aconteceu.
    pub(crate) fn attach(&self, slot: &ChildSlot) -> bool {
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(slot.clone());
        drop(guard);
        !self.is_cancelled()
    }
}

pub(crate) fn register_active(slot: &ChildSlot) {
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    active.retain(|w| w.strong_count() > 0);
    active.push(Arc::downgrade(slot));
}

/// Encerra e recolhe todos os processos de CLI de IA ainda ativos e apaga as pastas temporárias do
/// Grok (chamado ao fechar o app).
pub fn close_all() {
    let slots: Vec<Weak<Mutex<Option<Child>>>> = {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *active)
    };
    for weak in slots {
        if let Some(slot) = weak.upgrade() {
            let child = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(mut c) = child {
                _ = c.kill();
                _ = c.wait();
            }
        }
    }
    // só depois de os processos terem saído: nenhum deles ainda lê o arquivo do prompt. Tira do registro
    // só o que saiu do disco; a pasta que não pôde ser apagada continua registrada.
    let mut pastas = PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner());
    pastas.retain(|p| std::fs::remove_dir_all(p).is_err() && p.exists());
}

/// Pasta exclusiva de uma chamada do Grok: `prompt.txt` (o SQL, arquivo novo e privado) e
/// `trabalho/`, vazia, que vira o diretório atual do processo para ele não carregar regras de
/// projeto. Apaga tudo ao sair do escopo (sucesso, erro, cancelamento ou falha ao iniciar).
struct PastaGrok {
    raiz: PathBuf,
}

impl PastaGrok {
    /// Cria a pasta em `base`, grava o prompt e registra a pasta, tudo sob a trava de [`PASTAS_GROK`], que o
    /// `close_all` também usa para limpar. O cancelamento é conferido dentro dessa trava: ou o `close_all` já
    /// vê a pasta e a apaga, ou esta chamada vê o cancelamento e não cria nada.
    fn criar(base: &Path, prompt: &str, cancel: &Cancel) -> Result<Self, AiError> {
        let falha = |e: std::io::Error| AiError::Cli(format!("não foi possível preparar o prompt do Grok: {e}"));
        let mut pastas = PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_cancelled() {
            return Err(AiError::Cancelled);
        }
        let mut tentativas = 0;
        let raiz = loop {
            let raiz = base.join(format!("mygui-grok-{}", nome_imprevisivel()));
            match criar_pasta_privada(&raiz) {
                Ok(()) => break raiz,
                Err(e) if e.kind() == ErrorKind::AlreadyExists && tentativas < 8 => tentativas += 1,
                Err(e) => return Err(falha(e)),
            }
        };
        // registrada já: se algo falhar daqui em diante, a pasta é apagada aqui mesmo
        pastas.push(raiz.clone());
        preparar_pasta(&mut pastas, &raiz, prompt).map_err(falha)?;
        #[cfg(test)]
        gancho_depois_de_gravar(&raiz);
        Ok(Self { raiz })
    }

    fn arquivo_prompt(&self) -> PathBuf {
        self.raiz.join("prompt.txt")
    }

    fn pasta_trabalho(&self) -> PathBuf {
        self.raiz.join("trabalho")
    }
}

impl Drop for PastaGrok {
    fn drop(&mut self) {
        let mut pastas = PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner());
        apagar_pasta(&mut pastas, &self.raiz);
    }
}

// Gancho dos testes: roda uma vez, na thread que chama `criar`, depois que o prompt foi gravado e com a
// trava de `PASTAS_GROK` ainda tomada. Por ser `thread_local`, não aparece em outras threads de teste.
#[cfg(test)]
type Gancho = Box<dyn FnOnce(&Path)>;

#[cfg(test)]
thread_local! {
    static GANCHO_DEPOIS_DE_GRAVAR: std::cell::RefCell<Option<Gancho>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn gancho_depois_de_gravar(raiz: &Path) {
    let gancho = GANCHO_DEPOIS_DE_GRAVAR.with(|g| g.borrow_mut().take());
    if let Some(gancho) = gancho {
        gancho(raiz);
    }
}

/// Preenche a pasta recém-criada e registrada: `trabalho/` e `prompt.txt`. Se falhar, apaga a pasta e a tira
/// de `pastas`. Recebe o registro já travado, e não um `PastaGrok`, porque o `Drop` dele trava de novo.
fn preparar_pasta(pastas: &mut Vec<PathBuf>, raiz: &Path, prompt: &str) -> std::io::Result<()> {
    let preparo =
        criar_pasta_privada(&raiz.join("trabalho")).and_then(|()| escrever_privado(&raiz.join("prompt.txt"), prompt));
    if preparo.is_err() {
        apagar_pasta(pastas, raiz);
    }
    preparo
}

/// Apaga a pasta do Grok e a tira do registro só se ela saiu do disco: se a remoção falhou, continua
/// registrada para o `close_all`. Chamada com a trava de [`PASTAS_GROK`] já tomada.
fn apagar_pasta(pastas: &mut Vec<PathBuf>, raiz: &Path) {
    _ = std::fs::remove_dir_all(raiz);
    if !raiz.exists() {
        pastas.retain(|p| p != raiz);
    }
}

/// Nome difícil de adivinhar: `RandomState` é semeado pelo sistema. A pasta é criada com `create_dir`
/// (exclusivo), então um nome já existente nunca é reaproveitado.
fn nome_imprevisivel() -> String {
    use std::hash::{BuildHasher as _, Hasher as _};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u32(std::process::id());
    format!("{:016x}", h.finish())
}

/// Cria uma pasta só (não recursiva): o pai tem de existir, e a pasta exclusiva do Grok nunca herda nada.
fn criar_pasta_privada(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(dir)
    }
}

/// Cria o arquivo novo (`create_new`: nunca segue um caminho que já exista) e grava o texto nele.
fn escrever_privado(path: &Path, texto: &str) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)?.write_all(texto.as_bytes())
}

pub(crate) struct ChildGuard {
    pub(crate) slot: ChildSlot,
}

impl ChildGuard {
    pub(crate) fn kill_and_wait(&self) {
        let child = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut c) = child {
            _ = c.kill();
            _ = c.wait();
        }
    }

    fn wait(&self) -> Option<ExitStatus> {
        let child = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        child.and_then(|mut c| c.wait().ok())
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

/// Argumentos exatos do `claude` em modo não-interativo com streaming e ferramentas desligadas.
pub fn claude_args(model: &str) -> Vec<String> {
    let mut args = vec![
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--include-partial-messages".into(),
        "--tools".into(),
        String::new(),
        "--disable-slash-commands".into(),
        "--no-session-persistence".into(),
        "--effort".into(),
        "low".into(),
    ];
    let model = model.trim();
    if !model.is_empty() {
        args.push("--model".into());
        args.push(model.to_string());
    }
    args
}

/// Preserva a autenticação existente e desativa as extensões do Claude nesta análise.
fn claude_plan_args(model: &str) -> Vec<String> {
    let mut args = claude_args(model);
    args.extend(
        [
            "--safe-mode",
            "--input-format",
            "stream-json",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--disallowedTools",
            "mcp__*",
            "--no-chrome",
            "--settings",
            r#"{"disableAllHooks":true,"disableClaudeAiConnectors":true}"#,
        ]
        .into_iter()
        .map(str::to_owned),
    );
    args
}

/// Argumentos do `gemini` CLI em modo headless com streaming JSON e prompt via `stdin`.
pub fn gemini_args(model: &str) -> Vec<String> {
    let mut args = vec!["--output-format".into(), "stream-json".into()];
    let model = model.trim();
    if !model.is_empty() {
        args.push("--model".into());
        args.push(model.to_string());
    }
    args
}

/// Argumentos do `codex` CLI (`codex exec`) em sandbox somente leitura, sem persistir sessão e
/// lendo o prompt de `stdin` (`-`).
pub fn codex_args(model: &str) -> Vec<String> {
    let mut args = vec![
        "exec".into(),
        "--json".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--skip-git-repo-check".into(),
        "--ephemeral".into(),
    ];
    let model = model.trim();
    if !model.is_empty() {
        args.push("--model".into());
        args.push(model.to_string());
    }
    args.push("-".into());
    args
}

/// Argumentos do `grok` (Grok Build): um turno só, saída em texto puro, o prompt lido de `prompt_file`,
/// sem busca na web, subagentes, memória nem plano. Essas flags **não** garantem um modo sem ferramentas
/// (não se sabe se o CLI tem um), por isso o Grok não recebe linhas nem entra na análise do plano. `-m` só
/// se houver modelo.
pub fn grok_args(model: &str, prompt_file: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--output-format",
        "plain",
        "--verbatim",
        "--permission-mode",
        "dontAsk",
        "--max-turns",
        "1",
        "--disable-web-search",
        "--no-subagents",
        "--no-memory",
        "--no-plan",
        "--prompt-file",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(prompt_file.as_os_str().to_owned());
    let model = model.trim();
    if !model.is_empty() {
        args.push("-m".into());
        args.push(model.into());
    }
    args
}

/// Argumentos de linha de comando para o provedor CLI configurado. O Grok não cabe aqui: o caminho do
/// arquivo do prompt só existe dentro de [`stream_cli`], que monta [`grok_args`].
pub fn cli_args(provider: Provider, model: &str) -> Vec<String> {
    match provider {
        Provider::ClaudeCli => claude_args(model),
        Provider::GeminiCli => gemini_args(model),
        Provider::CodexCli => codex_args(model),
        Provider::GrokCli | Provider::Anthropic | Provider::Gemini | Provider::OpenAi | Provider::Ollama => Vec::new(),
    }
}

/// Junta instruções de sistema e pedido do usuário num único texto para enviar por `stdin`.
pub fn format_prompt(prompt: &Prompt) -> String {
    if prompt.system.trim().is_empty() {
        prompt.user.clone()
    } else {
        format!("{}\n\n{}", prompt.system.trim(), prompt.user)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliEvent {
    /// Pedaço em streaming (`stream_event` → `content_block_delta`).
    Delta(String),
    /// Bloco completo (`assistant`) caso não tenham vindo `stream_event`s antes.
    AssistantText(String),
    /// Resposta final (`result`, `is_error == false`).
    ResultText(String),
    Refusal,
    Error(String),
    Done,
    Ignore,
}

/// Interpreta uma linha NDJSON emitida por `claude -p --output-format stream-json`.
pub fn parse_stream_json_line(line: &str) -> CliEvent {
    let line = line.trim();
    if line.is_empty() {
        return CliEvent::Ignore;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return CliEvent::Ignore;
    };
    match v["type"].as_str() {
        Some("stream_event") => match v.get("event").map(parse_anthropic_value) {
            Some(Event::Text(t)) if !t.is_empty() => CliEvent::Delta(t),
            Some(Event::Refusal) => CliEvent::Refusal,
            Some(Event::Error(e)) => CliEvent::Error(e),
            _ => CliEvent::Ignore,
        },
        Some("assistant") => {
            let text = assistant_text(&v);
            if v["is_api_error_message"] == true || v.get("error").is_some_and(|e| !e.is_null()) {
                let msg = if !text.is_empty() {
                    text
                } else {
                    extract_error(&v).unwrap_or_else(|| "erro retornado pelo Claude CLI".into())
                };
                CliEvent::Error(msg)
            } else if !text.is_empty() {
                CliEvent::AssistantText(text)
            } else {
                CliEvent::Ignore
            }
        }
        Some("result") => {
            if v["is_error"] == true {
                let msg = v["result"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| extract_error(&v))
                    .unwrap_or_else(|| "erro retornado pelo Claude CLI".into());
                return CliEvent::Error(msg);
            }
            if v["stop_reason"] == "refusal" {
                return CliEvent::Refusal;
            }
            match v["result"].as_str() {
                Some(t) if !t.is_empty() => CliEvent::ResultText(t.to_string()),
                _ => CliEvent::Done,
            }
        }
        _ => match extract_error(&v) {
            Some(msg) => CliEvent::Error(msg),
            None => CliEvent::Ignore,
        },
    }
}

/// Interpreta uma linha NDJSON emitida por `gemini --output-format stream-json`.
pub fn parse_gemini_stream_json_line(line: &str) -> CliEvent {
    let line = line.trim();
    if line.is_empty() {
        return CliEvent::Ignore;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return CliEvent::Ignore;
    };
    match v["type"].as_str() {
        Some("message") if v["role"] == "assistant" => {
            let text = v["content"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| v["delta"].as_str().filter(|s| !s.is_empty()));
            let Some(t) = text else {
                return CliEvent::Ignore;
            };
            if v["delta"] == true || v["delta"].is_string() {
                CliEvent::Delta(t.to_string())
            } else {
                CliEvent::AssistantText(t.to_string())
            }
        }
        Some("error") => {
            let msg = v["message"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| extract_error(&v))
                .unwrap_or_else(|| "erro retornado pelo Gemini CLI".into());
            CliEvent::Error(msg)
        }
        Some("result") => {
            if v["status"] == "error" || v["is_error"] == true {
                let msg = extract_error(&v)
                    .or_else(|| v["message"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                    .or_else(|| v["result"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                    .unwrap_or_else(|| "erro retornado pelo Gemini CLI".into());
                return CliEvent::Error(msg);
            }
            let text = v["response"].as_str().or_else(|| v["result"].as_str());
            match text {
                Some(t) if !t.is_empty() => CliEvent::ResultText(t.to_string()),
                _ => CliEvent::Done,
            }
        }
        _ => match extract_error(&v) {
            Some(msg) => CliEvent::Error(msg),
            None => CliEvent::Ignore,
        },
    }
}

/// Interpreta uma linha NDJSON emitida por `codex exec --json`.
pub fn parse_codex_stream_json_line(line: &str) -> CliEvent {
    let line = line.trim();
    if line.is_empty() {
        return CliEvent::Ignore;
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return CliEvent::Ignore;
    };
    match v["type"].as_str() {
        Some("item.completed") if v["item"]["type"] == "agent_message" => {
            match v["item"]["text"].as_str().filter(|s| !s.is_empty()) {
                Some(t) => CliEvent::AssistantText(t.to_string()),
                None => CliEvent::Ignore,
            }
        }
        Some("turn.failed") | Some("error") => {
            let msg = extract_error(&v)
                .or_else(|| v["message"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .unwrap_or_else(|| "erro retornado pelo Codex CLI".into());
            CliEvent::Error(msg)
        }
        Some("turn.completed") => CliEvent::Done,
        _ => CliEvent::Ignore,
    }
}

fn parse_cli_line(provider: Provider, line: &str) -> CliEvent {
    match provider {
        Provider::ClaudeCli => parse_stream_json_line(line),
        Provider::GeminiCli => parse_gemini_stream_json_line(line),
        Provider::CodexCli => parse_codex_stream_json_line(line),
        // o Grok não tem linhas JSON: a saída `plain` é lida em blocos por `ler_texto_puro`
        Provider::GrokCli | Provider::Anthropic | Provider::Gemini | Provider::OpenAi | Provider::Ollama => {
            CliEvent::Ignore
        }
    }
}

/// Repassa a saída `plain` do Grok a `on_text` conforme chega, sem cortar caractere UTF-8 nem perder
/// quebras de linha. Não faz `trim`: o texto volta como o CLI escreveu.
fn ler_texto_puro(
    reader: &mut impl std::io::Read,
    cancel: &Cancel,
    text: &mut String,
    on_text: &mut impl FnMut(&str),
) -> Result<(), AiError> {
    let mut pendente: Vec<u8> = Vec::new();
    let mut bloco = [0u8; 4096];
    loop {
        if cancel.is_cancelled() {
            return Err(AiError::Cancelled);
        }
        match reader.read(&mut bloco) {
            Ok(0) => return repassar_utf8(&mut pendente, true, text, on_text),
            Ok(n) => {
                pendente.extend_from_slice(&bloco[..n]);
                repassar_utf8(&mut pendente, false, text, on_text)?;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(if cancel.is_cancelled() { AiError::Cancelled } else { AiError::Cli(e.to_string()) });
            }
        }
    }
}

/// Repassa a parte decodificável de `pendente` e guarda o fim UTF-8 incompleto para o próximo bloco
/// (no fim da saída, `fim`, ele vira U+FFFD). Byte inválido também vira U+FFFD.
fn repassar_utf8(
    pendente: &mut Vec<u8>,
    fim: bool,
    text: &mut String,
    on_text: &mut impl FnMut(&str),
) -> Result<(), AiError> {
    let mut pos = 0;
    while pos < pendente.len() {
        match std::str::from_utf8(&pendente[pos..]) {
            Ok(s) => {
                acrescentar(text, on_text, s)?;
                pos = pendente.len();
            }
            Err(e) => {
                let ok = pos + e.valid_up_to();
                if ok > pos {
                    acrescentar(text, on_text, &String::from_utf8_lossy(&pendente[pos..ok]))?;
                }
                match e.error_len() {
                    Some(n) => {
                        acrescentar(text, on_text, "\u{FFFD}")?;
                        pos = ok + n;
                    }
                    None if fim => {
                        acrescentar(text, on_text, "\u{FFFD}")?;
                        pos = pendente.len();
                    }
                    None => {
                        pos = ok;
                        break;
                    }
                }
            }
        }
    }
    pendente.drain(..pos);
    Ok(())
}

fn acrescentar(text: &mut String, on_text: &mut impl FnMut(&str), parte: &str) -> Result<(), AiError> {
    if text.len() + parte.len() > MAX_TEXT {
        return Err(AiError::TooLarge);
    }
    text.push_str(parte);
    on_text(parte);
    Ok(())
}

fn assistant_text(v: &Value) -> String {
    let Some(content) = v.pointer("/message/content").and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for item in content {
        if item["type"] == "text"
            && let Some(t) = item["text"].as_str()
        {
            out.push_str(t);
        }
    }
    out
}

fn extract_error(v: &Value) -> Option<String> {
    let err = v.get("error").filter(|e| !e.is_null())?;
    Some(
        err.get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .map_or_else(|| err.to_string(), str::to_string),
    )
}

// O modo seguro e as flags do CLI não desativam todos os hooks gerenciados. Verificamos
// a política no mesmo processo, antes de escrever o primeiro evento que contém a consulta.
fn verify_claude_plan(input: &mut impl Write, output: &mut impl BufRead, cancel: &Cancel) -> Result<(), AiError> {
    let unverifiable = || {
        AiError::Cli(
            "Não foi possível confirmar a política do Claude CLI. Atualize o CLI ou use um provedor por API.".into(),
        )
    };
    let request = b"{\"type\":\"control_request\",\"request_id\":\"mygui-plan-settings\",\"request\":{\"subtype\":\"get_settings\"}}\n";
    for _ in 0..20 {
        if cancel.is_cancelled() {
            return Err(AiError::Cancelled);
        }
        input.write_all(request).and_then(|_| input.flush()).map_err(|_| unverifiable())?;
        let mut line = String::new();
        let response = loop {
            line.clear();
            if (&mut *output).take(MAX_TEXT as u64).read_line(&mut line).map_err(|_| unverifiable())? == 0
                || !line.ends_with('\n')
            {
                return Err(unverifiable());
            }
            let event: Value = serde_json::from_str(&line).map_err(|_| unverifiable())?;
            if event["type"] == "control_response" && event["response"]["request_id"] == "mygui-plan-settings" {
                break event;
            }
        };
        let result = &response["response"];
        let settings = &result["response"];
        if result["subtype"] != "success" {
            return Err(unverifiable());
        }
        // CLIs a partir da 2.1.3xx não enviam mais `served_settings_state`; sem o campo, as
        // configurações já vêm resolvidas e a decisão fica com `sources`/`effective`.
        match settings["served_settings_state"].as_str() {
            Some("pending") => thread::sleep(std::time::Duration::from_millis(250)),
            Some("ok") | None if claude_plan_settings_allowed(settings) => return Ok(()),
            Some("ok") | None => return Err(AiError::Cli(
                "A política do Claude CLI não permite verificar uma sessão sem hooks gerenciados. Use um provedor por API.".into()
            )),
            _ => return Err(unverifiable()),
        }
    }
    Err(unverifiable())
}

fn claude_plan_settings_allowed(settings: &Value) -> bool {
    let Some(sources) = settings["sources"].as_array() else { return false };
    sources.iter().any(|s| s["source"] == "flagSettings")
        && sources.iter().all(|s| matches!(s["source"].as_str(), Some("userSettings" | "flagSettings")))
        && settings["effective"]["disableAllHooks"] == true
        && settings["effective"]["disableClaudeAiConnectors"] == true
}

/// Executa `cfg.cli_path` com o prompt em `stdin` e repassa cada pedaço via `on_text`.
pub(crate) fn stream_cli(
    cfg: &Config,
    prompt: &Prompt,
    cancel: &Cancel,
    plan_analysis: bool,
    mut on_text: impl FnMut(&str),
) -> Result<String, AiError> {
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    // declarada antes do processo: no fim da função o processo já foi recolhido e só então a pasta some
    let pasta = match cfg.provider {
        Provider::GrokCli => Some(PastaGrok::criar(&std::env::temp_dir(), &format_prompt(prompt), cancel)?),
        _ => None,
    };
    let mut cmd = Command::new(&cfg.cli_path);
    let args: Vec<OsString> = if plan_analysis {
        assert_eq!(cfg.provider, Provider::ClaudeCli);
        claude_plan_args(&cfg.model).into_iter().map(OsString::from).collect()
    } else if let Some(pasta) = &pasta {
        grok_args(&cfg.model, &pasta.arquivo_prompt())
    } else {
        cli_args(cfg.provider, &cfg.model).into_iter().map(OsString::from).collect()
    };
    let diretorio = pasta.as_ref().map_or_else(std::env::temp_dir, PastaGrok::pasta_trabalho);
    // o Grok lê o prompt do arquivo: o `stdin` fica fechado, sem nada para esperar
    let entrada = if pasta.is_some() { Stdio::null() } else { Stdio::piped() };
    cmd.args(args).current_dir(diretorio).stdin(entrada).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child =
        cmd.spawn().map_err(|e| AiError::Cli(format!("não foi possível iniciar “{}”: {e}", cfg.cli_path)))?;
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or_else(|| AiError::Cli("sem saída padrão no processo".into()))?;
    let stderr = child.stderr.take();

    let slot: ChildSlot = Arc::new(Mutex::new(Some(child)));
    register_active(&slot);
    let guard = ChildGuard { slot: slot.clone() };
    if !cancel.attach(&slot) {
        guard.kill_and_wait();
        return Err(AiError::Cancelled);
    }

    let stderr_thread = thread::spawn(move || {
        let mut buf = String::new();
        if let Some(err) = stderr {
            _ = err.take(MAX_STDERR as u64).read_to_string(&mut buf);
        }
        buf
    });

    let mut text = String::new();
    let mut saw_delta = false;
    let mut saw_assistant = false;
    let mut outcome: Result<(), AiError> = Ok(());
    let mut reader = BufReader::new(stdout);
    let payload = format_prompt(prompt);
    let payload = if plan_analysis {
        let input = stdin.as_mut().ok_or_else(|| AiError::Cli("sem entrada padrão no Claude CLI".into()))?;
        if let Err(error) = verify_claude_plan(input, &mut reader, cancel) {
            return Err(if cancel.is_cancelled() { AiError::Cancelled } else { error });
        }
        format!(
            "{}\n",
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": payload},
                "parent_tool_use_id": null,
            })
        )
    } else {
        payload
    };
    let stdin_thread = thread::spawn(move || {
        if let Some(mut pipe) = stdin {
            _ = pipe.write_all(payload.as_bytes());
            _ = pipe.flush();
        }
    });

    if cfg.provider == Provider::GrokCli {
        outcome = ler_texto_puro(&mut reader, cancel, &mut text, &mut on_text);
    }
    // o Grok já foi lido acima, em blocos; as outras CLIs leem linha a linha (NDJSON)
    let mut raw = Vec::new();
    if cfg.provider != Provider::GrokCli {
        loop {
            if cancel.is_cancelled() {
                outcome = Err(AiError::Cancelled);
                break;
            }
            raw.clear();
            match reader.read_until(b'\n', &mut raw) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    if cancel.is_cancelled() {
                        outcome = Err(AiError::Cancelled);
                    } else {
                        outcome = Err(AiError::Cli(e.to_string()));
                    }
                    break;
                }
            }
            if cancel.is_cancelled() {
                outcome = Err(AiError::Cancelled);
                break;
            }
            let line = String::from_utf8_lossy(&raw);
            let ev = parse_cli_line(cfg.provider, &line);
            let is_result = matches!(ev, CliEvent::ResultText(_));
            match ev {
                CliEvent::Delta(t) => {
                    saw_delta = true;
                    if text.len() + t.len() > MAX_TEXT {
                        outcome = Err(AiError::TooLarge);
                        break;
                    }
                    text.push_str(&t);
                    on_text(&t);
                }
                CliEvent::AssistantText(t) | CliEvent::ResultText(t) => {
                    let skip = if is_result {
                        saw_delta || saw_assistant
                    } else {
                        saw_delta || (cfg.provider == Provider::ClaudeCli && saw_assistant)
                    };
                    if !is_result {
                        saw_assistant = true;
                    }
                    if !skip {
                        if text.len() + t.len() > MAX_TEXT {
                            outcome = Err(AiError::TooLarge);
                            break;
                        }
                        text.push_str(&t);
                        on_text(&t);
                    }
                    if is_result {
                        break;
                    }
                }
                CliEvent::Done => break,
                CliEvent::Refusal => {
                    outcome = Err(AiError::Refused);
                    break;
                }
                CliEvent::Error(e) => {
                    outcome = Err(AiError::Server(e));
                    break;
                }
                CliEvent::Ignore => {}
            }
        }
    }

    let status = if cancel.is_cancelled() || outcome.is_err() {
        guard.kill_and_wait();
        None
    } else {
        guard.wait()
    };
    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }
    _ = stdin_thread.join();
    let stderr_text = stderr_thread.join().unwrap_or_default();

    outcome?;
    // o Grok sem processo por fim (sem `status`) só acontece quando `close_all` o encerrou: é cancelamento
    if cfg.provider == Provider::GrokCli && status.is_none() {
        return Err(AiError::Cancelled);
    }
    if let Some(status) = status
        && !status.success()
    {
        let detail = stderr_text.trim();
        let msg = if detail.is_empty() {
            format!("processo terminou com {status}")
        } else {
            detail.chars().take(400).collect()
        };
        return Err(AiError::Cli(msg));
    }
    if cfg.provider == Provider::GrokCli && text.trim().is_empty() {
        return Err(AiError::Cli("o Grok CLI respondeu sem texto".into()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::Provider;

    fn cli_cfg(path: &str, model: &str) -> Config {
        cli_cfg_for("claude-cli", path, model)
    }

    fn cli_cfg_for(provider: &str, path: &str, model: &str) -> Config {
        Config::from_vars_with(
            |k| match k {
                "MYGUI_AI_PROVIDER" => Some(provider.into()),
                "MYGUI_AI_CLI" => Some(path.into()),
                "MYGUI_AI_MODEL" if !model.is_empty() => Some(model.into()),
                _ => None,
            },
            |bin, p| Some(PathBuf::from(p.unwrap_or(bin))),
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn politica_gerenciada_impede_analise_antes_do_envio() {
        let mut input = Vec::new();
        let response = |source| {
            serde_json::json!({
                "type": "control_response",
                "response": {
                    "request_id": "mygui-plan-settings", "subtype": "success",
                    "response": {
                        "served_settings_state": "ok",
                        "effective": {"disableAllHooks": true, "disableClaudeAiConnectors": true},
                        "sources": [{"source": "flagSettings"}, {"source": source}],
                    },
                },
            })
            .to_string()
                + "\n"
        };
        assert!(verify_claude_plan(&mut input, &mut response("userSettings").as_bytes(), &Cancel::new()).is_ok());
        input.clear();
        assert!(verify_claude_plan(&mut input, &mut response("policySettings").as_bytes(), &Cancel::new()).is_err());
        let message: Value = serde_json::from_slice(&input).unwrap();
        assert_eq!(message["request"]["subtype"], "get_settings");
        assert!(message.get("message").is_none());
    }

    #[test]
    fn cli_sem_served_settings_state_decide_pelas_fontes() {
        let response = |source| {
            serde_json::json!({
                "type": "control_response",
                "response": {
                    "request_id": "mygui-plan-settings", "subtype": "success",
                    "response": {
                        "effective": {"disableAllHooks": true, "disableClaudeAiConnectors": true},
                        "sources": [{"source": source}, {"source": "flagSettings"}],
                        "applied": {"model": "sonnet"},
                    },
                },
            })
            .to_string()
                + "\n"
        };
        let mut input = Vec::new();
        assert!(verify_claude_plan(&mut input, &mut response("userSettings").as_bytes(), &Cancel::new()).is_ok());
        let err = verify_claude_plan(&mut input, &mut response("policySettings").as_bytes(), &Cancel::new());
        assert!(matches!(err, Err(AiError::Cli(m)) if m.contains("não permite")));
        let unknown =
            response("userSettings").replace("\"effective\"", "\"served_settings_state\":\"loading\",\"effective\"");
        assert!(verify_claude_plan(&mut input, &mut unknown.as_bytes(), &Cancel::new()).is_err());
    }

    #[test]
    fn analise_do_plano_desativa_ferramentas_e_extensoes_do_claude() {
        let args = claude_plan_args("sonnet");
        for flag in ["--safe-mode", "--strict-mcp-config", "--no-chrome", "--no-session-persistence"] {
            assert!(args.iter().any(|arg| arg == flag));
        }
        for (flag, value) in [
            ("--tools", ""),
            ("--mcp-config", r#"{"mcpServers":{}}"#),
            ("--disallowedTools", "mcp__*"),
            ("--settings", r#"{"disableAllHooks":true,"disableClaudeAiConnectors":true}"#),
            ("--model", "sonnet"),
        ] {
            assert!(args.windows(2).any(|pair| pair[0] == flag && pair[1] == value));
        }
    }

    #[test]
    fn argumentos_exatos_e_prompt_fora_da_linha_de_comando() {
        assert_eq!(
            claude_args(""),
            [
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--tools",
                "",
                "--disable-slash-commands",
                "--no-session-persistence",
                "--effort",
                "low",
            ]
        );
        let with_model = claude_args("sonnet");
        assert!(with_model.ends_with(&["--model".into(), "sonnet".into()]));

        assert_eq!(gemini_args(""), ["--output-format", "stream-json"]);
        assert_eq!(gemini_args("flash"), ["--output-format", "stream-json", "--model", "flash"]);

        assert_eq!(
            codex_args(""),
            ["exec", "--json", "--sandbox", "read-only", "--skip-git-repo-check", "--ephemeral", "-"]
        );
        assert_eq!(
            codex_args("gpt-5-codex"),
            [
                "exec",
                "--json",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "--ephemeral",
                "--model",
                "gpt-5-codex",
                "-",
            ]
        );
    }

    #[test]
    fn parsers_do_gemini_e_codex_cli() {
        // Gemini stream-json
        assert_eq!(parse_gemini_stream_json_line(r#"{"type":"init","model":"auto"}"#), CliEvent::Ignore);
        assert_eq!(
            parse_gemini_stream_json_line(r#"{"type":"message","role":"user","content":"oi"}"#),
            CliEvent::Ignore
        );
        assert_eq!(
            parse_gemini_stream_json_line(r#"{"type":"message","role":"assistant","content":"SELECT ","delta":true}"#),
            CliEvent::Delta("SELECT ".into())
        );
        assert_eq!(
            parse_gemini_stream_json_line(r#"{"type":"message","role":"assistant","content":"SELECT 1"}"#),
            CliEvent::AssistantText("SELECT 1".into())
        );
        assert_eq!(
            parse_gemini_stream_json_line(r#"{"type":"error","message":"sem auth"}"#),
            CliEvent::Error("sem auth".into())
        );
        assert_eq!(
            parse_gemini_stream_json_line(r#"{"type":"result","status":"error","error":{"message":"quota"}}"#),
            CliEvent::Error("quota".into())
        );
        assert_eq!(parse_gemini_stream_json_line(r#"{"type":"result","status":"success"}"#), CliEvent::Done);

        // Codex exec --json
        assert_eq!(parse_codex_stream_json_line(r#"{"type":"thread.started","thread_id":"1"}"#), CliEvent::Ignore);
        assert_eq!(parse_codex_stream_json_line(r#"{"type":"turn.started"}"#), CliEvent::Ignore);
        assert_eq!(
            parse_codex_stream_json_line(
                r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"SELECT 2;"}}"#
            ),
            CliEvent::AssistantText("SELECT 2;".into())
        );
        assert_eq!(
            parse_codex_stream_json_line(r#"{"type":"turn.failed","error":{"message":"não autenticado"}}"#),
            CliEvent::Error("não autenticado".into())
        );
        assert_eq!(parse_codex_stream_json_line(r#"{"type":"turn.completed"}"#), CliEvent::Done);
    }

    #[test]
    fn parser_do_stream_json_do_claude_cli() {
        assert_eq!(
            parse_stream_json_line(
                r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"SELECT 1"}}}"#
            ),
            CliEvent::Delta("SELECT 1".into())
        );
        assert_eq!(
            parse_stream_json_line(
                r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"..."}}}"#
            ),
            CliEvent::Ignore
        );
        assert_eq!(
            parse_stream_json_line(
                r#"{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"refusal"}}}"#
            ),
            CliEvent::Refusal
        );
        assert_eq!(
            parse_stream_json_line(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Olá"}]}}"#),
            CliEvent::AssistantText("Olá".into())
        );
        assert_eq!(
            parse_stream_json_line(
                r#"{"type":"assistant","is_api_error_message":true,"error":"model_not_found","message":{"content":[{"type":"text","text":"modelo inválido"}]}}"#
            ),
            CliEvent::Error("modelo inválido".into())
        );
        assert_eq!(
            parse_stream_json_line(r#"{"type":"result","is_error":false,"result":"OK"}"#),
            CliEvent::ResultText("OK".into())
        );
        assert_eq!(
            parse_stream_json_line(r#"{"type":"result","is_error":true,"result":"não autenticado"}"#),
            CliEvent::Error("não autenticado".into())
        );
        assert_eq!(parse_stream_json_line(r#"{"type":"system","subtype":"init"}"#), CliEvent::Ignore);
        assert_eq!(parse_stream_json_line("[claude-code:debug] ignored"), CliEvent::Ignore);
    }

    #[cfg(unix)]
    fn write_fake_script(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("mygui-ai-cli-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn stream_com_cli_falso_envia_prompt_por_stdin_e_nao_duplica() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mygui-ai-cli-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let args_file = dir.join("args.txt");
        let stdin_file = dir.join("stdin.txt");
        let script = write_fake_script(
            "ok.sh",
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\n\
                 cat > '{}'\n\
                 printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\"}}'\n\
                 printf '%s\\n' '{{\"type\":\"stream_event\",\"event\":{{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"Corrigido: \"}}}}}}'\n\
                 printf '%s\\n' '{{\"type\":\"stream_event\",\"event\":{{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"SELECT 1\"}}}}}}'\n\
                 printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Corrigido: SELECT 1\"}}]}}}}'\n\
                 printf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"result\":\"Corrigido: SELECT 1\"}}'",
                args_file.display(),
                stdin_file.display()
            ),
        );
        let cfg = cli_cfg(&script.to_string_lossy(), "sonnet");
        assert_eq!(cfg.provider, Provider::ClaudeCli);
        let prompt = Prompt { system: "SIS_SECRETO".into(), user: "SELECT * FROM segredo_sql".into() };
        let mut parts = vec![];
        let text = stream_cli(&cfg, &prompt, &Cancel::new(), false, |t| parts.push(t.to_string())).unwrap();
        assert_eq!(text, "Corrigido: SELECT 1");
        assert_eq!(parts, ["Corrigido: ", "SELECT 1"]);

        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(!args.contains("SIS_SECRETO") && !args.contains("segredo_sql"), "prompt vazou em argv: {args}");
        assert!(args.contains("--tools\n\n") && args.contains("--model\nsonnet"));

        let stdin_got = std::fs::read_to_string(&stdin_file).unwrap();
        assert!(stdin_got.contains("SIS_SECRETO") && stdin_got.contains("segredo_sql"));
    }

    #[cfg(unix)]
    #[test]
    fn erro_do_cli_e_stderr_chegam_ao_chamador() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = write_fake_script("err.sh", "echo 'falha de auth' >&2; exit 2");
        let cfg = cli_cfg(&script.to_string_lossy(), "");
        let err = stream_cli(&cfg, &Prompt { system: "s".into(), user: "u".into() }, &Cancel::new(), false, |_| {})
            .unwrap_err();
        assert!(matches!(err, AiError::Cli(ref m) if m.contains("falha de auth")), "{err:?}");

        let refused = write_fake_script(
            "refuse.sh",
            "cat > /dev/null\nprintf '%s\\n' '{\"type\":\"stream_event\",\"event\":{\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"}}}'",
        );
        let cfg_ref = cli_cfg(&refused.to_string_lossy(), "");
        assert_eq!(
            stream_cli(&cfg_ref, &Prompt { system: "s".into(), user: "u".into() }, &Cancel::new(), false, |_| {}),
            Err(AiError::Refused)
        );

        let api_err = write_fake_script(
            "api_err.sh",
            "cat > /dev/null\nprintf '%s\\n' '{\"type\":\"result\",\"is_error\":true,\"result\":\"modelo indisponivel\"}'",
        );
        let cfg_api = cli_cfg(&api_err.to_string_lossy(), "");
        assert_eq!(
            stream_cli(&cfg_api, &Prompt { system: "s".into(), user: "u".into() }, &Cancel::new(), false, |_| {}),
            Err(AiError::Server("modelo indisponivel".into()))
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancelar_e_close_all_matam_processo_filho_sem_deixar_orfao() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let wait_pid = |pid_file: &PathBuf| -> String {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Ok(p) = std::fs::read_to_string(pid_file)
                    && !p.trim().is_empty()
                {
                    return p.trim().to_string();
                }
                assert!(Instant::now() < deadline, "cli falso não iniciou a tempo");
                thread::sleep(Duration::from_millis(20));
            }
        };
        let is_alive = |pid: &str| {
            Command::new("kill")
                .args(["-0", pid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };

        // 1. Cancelar mata imediatamente
        let pid_file = std::env::temp_dir().join(format!("mygui-ai-cli-pid-{}.txt", std::process::id()));
        _ = std::fs::remove_file(&pid_file);
        let script = write_fake_script(
            "hang.sh",
            &format!(
                "echo $$ > '{}'\n\
                 printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\"}}'\n\
                 exec sleep 30",
                pid_file.display()
            ),
        );
        let cfg = cli_cfg(&script.to_string_lossy(), "");
        let cancel = Arc::new(Cancel::new());
        let cancel_bg = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let started = Instant::now();
            let res = stream_cli(&cfg, &Prompt { system: "s".into(), user: "u".into() }, &cancel_bg, false, |_| {});
            _ = tx.send((res, started.elapsed()));
        });
        let pid = wait_pid(&pid_file);
        cancel.cancel();
        let (res, elapsed) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        handle.join().unwrap();
        assert_eq!(res, Err(AiError::Cancelled));
        assert!(elapsed < Duration::from_secs(3), "demorou para matar: {elapsed:?}");
        assert!(!is_alive(&pid), "processo {pid} ficou órfão após cancelar");
        _ = std::fs::remove_file(&pid_file);

        // 2. close_all também encerra qualquer processo CLI ainda vivo
        let pid_file2 = std::env::temp_dir().join(format!("mygui-ai-close-all-{}.txt", std::process::id()));
        _ = std::fs::remove_file(&pid_file2);
        let hang = write_fake_script("hang_close.sh", &format!("echo $$ > '{}'\nexec sleep 30", pid_file2.display()));
        let cfg2 = cli_cfg(&hang.to_string_lossy(), "");
        let handle2 = thread::spawn(move || {
            _ = stream_cli(&cfg2, &Prompt { system: "s".into(), user: "u".into() }, &Cancel::new(), false, |_| {});
        });
        let pid2 = wait_pid(&pid_file2);
        close_all();
        handle2.join().unwrap();
        assert!(!is_alive(&pid2), "close_all deixou processo {pid2} órfão");
        _ = std::fs::remove_file(&pid_file2);
    }

    #[cfg(unix)]
    #[test]
    fn fallback_sem_stream_event_usa_assistant() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = write_fake_script(
            "assistant_only.sh",
            "cat > /dev/null\n\
             printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"SELECT 42\"}]}}'\n\
             printf '%s\\n' '{\"type\":\"result\",\"is_error\":false,\"result\":\"SELECT 42\"}'",
        );
        let cfg = cli_cfg(&script.to_string_lossy(), "");
        let mut parts = vec![];
        let text = stream_cli(&cfg, &Prompt { system: "s".into(), user: "u".into() }, &Cancel::new(), false, |t| {
            parts.push(t.to_string());
        })
        .unwrap();
        assert_eq!(text, "SELECT 42");
        assert_eq!(parts, ["SELECT 42"]);
    }

    #[cfg(unix)]
    #[test]
    fn stream_com_gemini_e_codex_clis_falsos() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mygui-ai-multi-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Gemini CLI falso: deltas + result sem duplicar
        let gem_args_f = dir.join("gem_args.txt");
        let gem_stdin_f = dir.join("gem_stdin.txt");
        let gem_script = write_fake_script(
            "gemini_ok.sh",
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\n\
                 cat > '{}'\n\
                 printf '%s\\n' '{{\"type\":\"init\",\"model\":\"flash\"}}'\n\
                 printf '%s\\n' '{{\"type\":\"message\",\"role\":\"assistant\",\"content\":\"SELECT \",\"delta\":true}}'\n\
                 printf '%s\\n' '{{\"type\":\"message\",\"role\":\"assistant\",\"content\":\"10;\",\"delta\":true}}'\n\
                 printf '%s\\n' '{{\"type\":\"result\",\"status\":\"success\",\"response\":\"SELECT 10;\"}}'",
                gem_args_f.display(),
                gem_stdin_f.display()
            ),
        );
        let gem_cfg = cli_cfg_for("gemini-cli", &gem_script.to_string_lossy(), "flash");
        let mut gem_parts = vec![];
        let prompt = Prompt { system: "SIS".into(), user: "SELEC 10 segredo_gem".into() };
        let gem_text = stream_cli(&gem_cfg, &prompt, &Cancel::new(), false, |t| gem_parts.push(t.to_string())).unwrap();
        assert_eq!(gem_text, "SELECT 10;");
        assert_eq!(gem_parts, ["SELECT ", "10;"]);
        let gem_args = std::fs::read_to_string(&gem_args_f).unwrap();
        assert!(gem_args.contains("--output-format\nstream-json") && gem_args.contains("--model\nflash"));
        assert!(!gem_args.contains("segredo_gem"));
        assert!(std::fs::read_to_string(&gem_stdin_f).unwrap().contains("segredo_gem"));

        // 2. Codex CLI falso: item.completed (agent_message) + turn.completed
        let cdx_args_f = dir.join("cdx_args.txt");
        let cdx_stdin_f = dir.join("cdx_stdin.txt");
        let cdx_script = write_fake_script(
            "codex_ok.sh",
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\n\
                 cat > '{}'\n\
                 printf '%s\\n' '{{\"type\":\"thread.started\",\"thread_id\":\"t1\"}}'\n\
                 printf '%s\\n' '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"i1\",\"type\":\"agent_message\",\"text\":\"SELECT 20;\"}}}}'\n\
                 printf '%s\\n' '{{\"type\":\"turn.completed\"}}'",
                cdx_args_f.display(),
                cdx_stdin_f.display()
            ),
        );
        let cdx_cfg = cli_cfg_for("codex-cli", &cdx_script.to_string_lossy(), "o4-mini");
        let prompt2 = Prompt { system: "SIS".into(), user: "SELEC 20 segredo_cdx".into() };
        let cdx_text = stream_cli(&cdx_cfg, &prompt2, &Cancel::new(), false, |_| {}).unwrap();
        assert_eq!(cdx_text, "SELECT 20;");
        let cdx_args = std::fs::read_to_string(&cdx_args_f).unwrap();
        assert!(cdx_args.contains("--sandbox\nread-only") && cdx_args.contains("--ephemeral"));
        assert!(cdx_args.contains("--model\no4-mini") && cdx_args.ends_with("-\n"));
        assert!(!cdx_args.contains("segredo_cdx"));
        assert!(std::fs::read_to_string(&cdx_stdin_f).unwrap().contains("segredo_cdx"));

        // 3. Codex CLI turn.failed vira AiError::Server
        let cdx_err = write_fake_script(
            "codex_err.sh",
            "cat > /dev/null\nprintf '%s\\n' '{\"type\":\"turn.failed\",\"error\":{\"message\":\"login expirado\"}}'",
        );
        let cdx_err_cfg = cli_cfg_for("codex-cli", &cdx_err.to_string_lossy(), "");
        assert_eq!(
            stream_cli(&cdx_err_cfg, &prompt2, &Cancel::new(), false, |_| {}),
            Err(AiError::Server("login expirado".into()))
        );
    }

    #[test]
    fn argumentos_do_grok_com_prompt_em_arquivo_e_modelo_opcional() {
        let arquivo = Path::new("/tmp/mygui-grok-x/prompt.txt");
        let fixos = [
            "--output-format",
            "plain",
            "--verbatim",
            "--permission-mode",
            "dontAsk",
            "--max-turns",
            "1",
            "--disable-web-search",
            "--no-subagents",
            "--no-memory",
            "--no-plan",
            "--prompt-file",
            "/tmp/mygui-grok-x/prompt.txt",
        ];
        let esperado: Vec<OsString> = fixos.into_iter().map(OsString::from).collect();
        assert_eq!(grok_args("", arquivo), esperado);
        assert_eq!(grok_args("   ", arquivo), esperado);

        let mut com_modelo = esperado.clone();
        com_modelo.extend([OsString::from("-m"), OsString::from("grok-x")]);
        assert_eq!(grok_args(" grok-x ", arquivo), com_modelo);

        // flags que a ajuda do grok não confirma (ou que mudam o comportamento): nunca
        for proibida in ["--no-auto-update", "--always-approve", "--tools"] {
            assert!(!com_modelo.iter().any(|a| a == proibida), "{proibida} não deve sair");
        }
        assert!(cli_args(Provider::GrokCli, "grok-x").is_empty(), "o Grok monta os argumentos em stream_cli");
    }

    #[test]
    fn repassar_utf8_guarda_fim_incompleto_e_troca_byte_invalido() {
        let mut text = String::new();
        let mut partes: Vec<String> = Vec::new();
        let mut on_text = |s: &str| partes.push(s.to_string());
        let mut pendente = vec![b'a', 0xFF, b'b', 0xC3];
        repassar_utf8(&mut pendente, false, &mut text, &mut on_text).unwrap();
        assert_eq!(pendente, [0xC3], "o byte inicial de um caractere cortado fica para o próximo bloco");
        pendente.push(0xA1);
        repassar_utf8(&mut pendente, true, &mut text, &mut on_text).unwrap();
        assert!(pendente.is_empty());
        assert_eq!(text, "a\u{FFFD}bá");
        assert_eq!(partes.concat(), text);

        // no fim da saída, um caractere que ficou pela metade vira U+FFFD (sem perder o resto)
        let mut fim = vec![b'x', 0xE2, 0x82];
        let mut texto_fim = String::new();
        repassar_utf8(&mut fim, true, &mut texto_fim, &mut |_| {}).unwrap();
        assert_eq!(texto_fim, "x\u{FFFD}");
        assert!(fim.is_empty());
    }

    #[test]
    fn repassar_utf8_respeita_o_limite_de_texto() {
        let mut pendente = vec![b'a'; MAX_TEXT + 1];
        let mut text = String::new();
        let err = repassar_utf8(&mut pendente, true, &mut text, &mut |_| {}).unwrap_err();
        assert_eq!(err, AiError::TooLarge);
    }

    #[test]
    fn escrever_privado_nao_reaproveita_arquivo_existente() {
        let path = std::env::temp_dir().join(format!("mygui-ai-criar-{}.txt", std::process::id()));
        _ = std::fs::remove_file(&path);
        escrever_privado(&path, "um").unwrap();
        let err = escrever_privado(&path, "dois").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "um");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        _ = std::fs::remove_file(&path);
    }

    /// O arquivo do prompt é o argumento depois de `--prompt-file` (linha própria em `argv`).
    #[cfg(unix)]
    fn caminho_do_prompt(argv: &str) -> PathBuf {
        let mut linhas = argv.lines();
        assert!(linhas.by_ref().any(|l| l == "--prompt-file"), "sem --prompt-file: {argv}");
        PathBuf::from(linhas.next().expect("caminho do prompt depois de --prompt-file"))
    }

    /// Espera o script falso gravar `path` por completo (termina em quebra de linha).
    #[cfg(unix)]
    fn esperar_arquivo(path: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(s) = std::fs::read_to_string(path)
                && s.ends_with('\n')
            {
                return s;
            }
            assert!(Instant::now() < deadline, "cli falso não gravou {}", path.display());
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn pasta_de_teste(nome: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mygui-ai-grok-{nome}-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn grok_recebe_prompt_em_arquivo_privado_e_apaga_tudo() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = pasta_de_teste("ok");
        let (args, perm, copia, cwd, stdin) = (
            dir.join("args.txt"),
            dir.join("perm.txt"),
            dir.join("copia.txt"),
            dir.join("cwd.txt"),
            dir.join("stdin.txt"),
        );
        // ${13} é o caminho do prompt: são 12 argumentos fixos antes dele (`$13` seria `$1` + "3")
        let script = write_fake_script(
            "grok_ok.sh",
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\n\
                 ls -l \"${{13}}\" > '{}'\n\
                 cat \"${{13}}\" > '{}'\n\
                 ls -A . > '{}'\n\
                 cat > '{}'\n\
                 printf 'Olá, ação\\n\\nfim'",
                args.display(),
                perm.display(),
                copia.display(),
                cwd.display(),
                stdin.display()
            ),
        );
        let prompt = Prompt { system: "SIS_SECRETO".into(), user: "SELECT * FROM segredo_sql".into() };
        let cfg = cli_cfg_for("grok-cli", &script.to_string_lossy(), "");
        assert_eq!(cfg.provider, Provider::GrokCli);
        let text = stream_cli(&cfg, &prompt, &Cancel::new(), false, |_| {}).unwrap();
        assert_eq!(text, "Olá, ação\n\nfim");

        let argv = std::fs::read_to_string(&args).unwrap();
        assert!(!argv.contains("SIS_SECRETO") && !argv.contains("segredo_sql"), "prompt vazou em argv: {argv}");
        assert!(argv.contains("--prompt-file\n") && argv.contains("--output-format\nplain\n"), "{argv}");
        assert!(!argv.lines().any(|l| l == "-m"), "sem modelo não há -m: {argv}");
        let caminho = caminho_do_prompt(&argv);

        let perm_txt = std::fs::read_to_string(&perm).unwrap();
        assert!(perm_txt.starts_with("-rw-------"), "permissão do prompt: {perm_txt}");
        let copia_txt = std::fs::read_to_string(&copia).unwrap();
        assert!(copia_txt.contains("SIS_SECRETO") && copia_txt.contains("segredo_sql"), "{copia_txt}");
        assert!(std::fs::read_to_string(&cwd).unwrap().trim().is_empty(), "a pasta de trabalho não estava vazia");
        assert!(std::fs::read_to_string(&stdin).unwrap().is_empty(), "o prompt não deve ir ao stdin do Grok");
        assert!(!caminho.exists() && !caminho.parent().unwrap().exists(), "a pasta do prompt ficou no disco");

        // com modelo: `-m` por último, e o prompt continua fora da linha de comando
        let cfg_modelo = cli_cfg_for("grok-cli", &script.to_string_lossy(), "grok-x");
        stream_cli(&cfg_modelo, &prompt, &Cancel::new(), false, |_| {}).unwrap();
        let argv = std::fs::read_to_string(&args).unwrap();
        assert!(argv.ends_with("-m\ngrok-x\n"), "{argv}");
        assert!(!caminho_do_prompt(&argv).exists());
    }

    #[cfg(unix)]
    #[test]
    fn grok_erro_stderr_e_resposta_vazia_apagam_o_arquivo() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = pasta_de_teste("erro");
        let args = dir.join("args.txt");
        let prompt = Prompt { system: "s".into(), user: "u".into() };

        let falha = write_fake_script(
            "grok_falha.sh",
            &format!("printf '%s\\n' \"$@\" > '{}'\necho 'falha de login' >&2\nexit 3", args.display()),
        );
        let err =
            stream_cli(&cli_cfg_for("grok-cli", &falha.to_string_lossy(), ""), &prompt, &Cancel::new(), false, |_| {})
                .unwrap_err();
        assert!(matches!(err, AiError::Cli(ref m) if m.contains("falha de login")), "{err:?}");
        assert!(!caminho_do_prompt(&std::fs::read_to_string(&args).unwrap()).exists());

        // sucesso com só espaço e quebra de linha: erro claro, não texto vazio
        let vazio = write_fake_script(
            "grok_vazio.sh",
            &format!("printf '%s\\n' \"$@\" > '{}'\nprintf ' \\n\\t\\n'", args.display()),
        );
        let err =
            stream_cli(&cli_cfg_for("grok-cli", &vazio.to_string_lossy(), ""), &prompt, &Cancel::new(), false, |_| {})
                .unwrap_err();
        assert!(matches!(err, AiError::Cli(ref m) if m.contains("sem texto")), "{err:?}");
        assert!(!caminho_do_prompt(&std::fs::read_to_string(&args).unwrap()).exists());
    }

    #[cfg(unix)]
    #[test]
    fn grok_cancelar_e_close_all_apagam_o_arquivo_antes_do_join() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = pasta_de_teste("travado");
        let (args, pid_file) = (dir.join("args.txt"), dir.join("pid.txt"));
        let travado = write_fake_script(
            "grok_travado.sh",
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\necho $$ > '{}'\nprintf 'parcial'\nexec sleep 30",
                args.display(),
                pid_file.display()
            ),
        );
        let cfg = cli_cfg_for("grok-cli", &travado.to_string_lossy(), "");
        let prompt = Prompt { system: "s".into(), user: "u".into() };

        // 1. cancelar: a chamada devolve Cancelled e a pasta some ao sair
        _ = (std::fs::remove_file(&args), std::fs::remove_file(&pid_file));
        let cancel = Arc::new(Cancel::new());
        let (cfg_bg, cancel_bg, prompt_bg) = (cfg.clone(), cancel.clone(), prompt.clone());
        let handle = thread::spawn(move || stream_cli(&cfg_bg, &prompt_bg, &cancel_bg, false, |_| {}));
        let caminho = caminho_do_prompt(&esperar_arquivo(&args));
        esperar_arquivo(&pid_file);
        cancel.cancel();
        assert_eq!(handle.join().unwrap(), Err(AiError::Cancelled));
        assert!(!caminho.exists() && !caminho.parent().unwrap().exists(), "cancelar deixou a pasta do prompt");

        // 2. close_all: a pasta some antes mesmo de a thread da chamada terminar (o app pode sair antes)
        _ = (std::fs::remove_file(&args), std::fs::remove_file(&pid_file));
        let handle = thread::spawn(move || stream_cli(&cfg, &prompt, &Cancel::new(), false, |_| {}));
        let caminho = caminho_do_prompt(&esperar_arquivo(&args));
        esperar_arquivo(&pid_file);
        close_all();
        assert!(
            !caminho.exists() && !caminho.parent().unwrap().exists(),
            "close_all deixou a pasta do prompt no disco"
        );
        assert_eq!(handle.join().unwrap(), Err(AiError::Cancelled));
    }

    #[cfg(unix)]
    #[test]
    fn grok_que_nao_inicia_nao_deixa_pasta_registrada() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = cli_cfg_for("grok-cli", "/caminho/que/nao/existe/grok", "");
        let prompt = Prompt { system: "s".into(), user: "u".into() };
        let err = stream_cli(&cfg, &prompt, &Cancel::new(), false, |_| {}).unwrap_err();
        assert!(matches!(err, AiError::Cli(ref m) if m.contains("não foi possível iniciar")), "{err:?}");
        assert!(PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn grok_cancelado_antes_do_preparo_nao_cria_pasta_nem_abre_processo() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = pasta_de_teste("antes_do_preparo");
        let base = dir.join("base");
        std::fs::create_dir(&base).unwrap();
        let marca = dir.join("abriu.txt");
        let script = write_fake_script("grok_antes_do_preparo.sh", &format!("echo abriu > '{}'", marca.display()));
        let cfg = cli_cfg_for("grok-cli", &script.to_string_lossy(), "");
        let prompt = Prompt { system: "s".into(), user: "u".into() };

        // 1. cancelado, e o `close_all` roda antes da preparação: nada é criado e o CLI não abre
        let cancel = Cancel::new();
        cancel.cancel();
        close_all();
        assert!(matches!(PastaGrok::criar(&base, "SELECT 1", &cancel), Err(AiError::Cancelled)));
        assert_eq!(stream_cli(&cfg, &prompt, &cancel, false, |_| {}), Err(AiError::Cancelled));
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0, "cancelado deixou pasta no disco");
        assert!(!marca.exists(), "o Grok abriu mesmo cancelado");
        assert!(PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner()).is_empty());

        // 2. cancelamento que chega enquanto a chamada espera a trava: a conferência é feita só depois de tomá-la
        let cancel = Arc::new(Cancel::new());
        let trava = PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner());
        let (cancel_bg, base_bg) = (cancel.clone(), base.clone());
        let handle = thread::spawn(move || {
            matches!(PastaGrok::criar(&base_bg, "SELECT 1", &cancel_bg), Err(AiError::Cancelled))
        });
        cancel.cancel();
        drop(trava);
        assert!(handle.join().unwrap(), "a preparação não viu o cancelamento");
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0, "cancelado deixou pasta no disco");
        assert!(PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn grok_falha_ao_criar_a_pasta_nao_deixa_registro() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = pasta_de_teste("falha_ao_criar");
        // a base é um arquivo, não uma pasta: a criação falha antes de registrar qualquer coisa
        let arquivo = dir.join("nao_e_pasta");
        std::fs::write(&arquivo, "").unwrap();
        let err = PastaGrok::criar(&arquivo, "SELECT 1", &Cancel::new()).err();
        assert!(matches!(err, Some(AiError::Cli(ref m)) if m.contains("não foi possível preparar")), "{err:?}");
        assert!(PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn grok_preparo_que_falha_no_meio_apaga_a_pasta_e_tira_do_registro() {
        let dir = pasta_de_teste("preparo_falha");
        let raiz = dir.join("mygui-grok-teste");
        std::fs::create_dir(&raiz).unwrap();
        // `trabalho/` já existe: o preparo falha depois de a pasta estar registrada
        std::fs::create_dir(raiz.join("trabalho")).unwrap();
        let mut pastas = vec![raiz.clone()];
        assert!(preparar_pasta(&mut pastas, &raiz, "SELECT 1").is_err());
        assert!(!raiz.exists(), "o preparo que falhou deixou a pasta no disco");
        assert!(pastas.is_empty(), "a pasta apagada continuou registrada");
    }

    #[cfg(unix)]
    #[test]
    fn grok_close_all_durante_o_preparo_apaga_tudo_e_cancela() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let script = write_fake_script("grok_durante_o_preparo.sh", "exec sleep 30");
        let cfg = cli_cfg_for("grok-cli", &script.to_string_lossy(), "");
        let prompt = Prompt { system: "s".into(), user: "u".into() };
        let cancel = Arc::new(Cancel::new());

        // a chamada roda numa thread própria; o gancho para a preparação logo depois de gravar o prompt
        let (raiz_tx, raiz_rx) = mpsc::channel::<PathBuf>();
        let (liberar_tx, liberar_rx) = mpsc::channel::<()>();
        let (cfg_bg, cancel_bg, prompt_bg) = (cfg.clone(), cancel.clone(), prompt.clone());
        let chamada = thread::spawn(move || {
            let gancho: Gancho = Box::new(move |raiz: &Path| {
                _ = raiz_tx.send(raiz.to_path_buf());
                // se o teste falhar antes de liberar, o `Sender` cai com a thread e a preparação segue, sem travar
                _ = liberar_rx.recv();
            });
            GANCHO_DEPOIS_DE_GRAVAR.with(|g| *g.borrow_mut() = Some(gancho));
            stream_cli(&cfg_bg, &prompt_bg, &cancel_bg, false, |_| {})
        });

        // 1. a preparação entrou na seção com a trava: a pasta existe e o prompt já foi gravado
        let raiz = raiz_rx.recv().expect("a preparação não chegou ao gancho");
        assert_eq!(std::fs::read_to_string(raiz.join("prompt.txt")).unwrap(), format_prompt(&prompt));

        // 2. com a trava tomada pela preparação (e só por ela, antes de qualquer outra thread), o cancelamento
        // é pedido e o close_all roda em outra thread
        assert!(
            matches!(PASTAS_GROK.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
            "a trava não estava tomada pela preparação"
        );
        cancel.cancel();
        let (chamou_tx, chamou_rx) = mpsc::channel::<()>();
        let fechar = thread::spawn(move || {
            _ = chamou_tx.send(());
            close_all();
        });
        // o aviso sai logo antes da chamada: a std não permite ver a thread bloqueada no mutex
        chamou_rx.recv().unwrap();
        // o close_all só termina depois de pegar a trava: enquanto a preparação a segura, ainda não terminou
        assert!(!fechar.is_finished(), "close_all terminou com a trava tomada pela preparação");

        // 3. liberada a preparação, o close_all retorna e não sobra pasta nem registro
        _ = liberar_tx.send(());
        fechar.join().unwrap();
        assert!(!raiz.exists(), "close_all deixou a pasta do prompt no disco");
        assert!(PASTAS_GROK.lock().unwrap_or_else(|e| e.into_inner()).is_empty(), "close_all deixou pasta registrada");

        // 4. a chamada termina cancelada. Se o close_all apaga a pasta antes do `spawn`, o Grok nem chega a
        // abrir e a chamada falha com o erro de iniciar: o produto não confere o cancelamento entre a
        // preparação e o `spawn`, então as duas saídas são aceitas.
        let resultado = chamada.join().unwrap();
        assert!(
            matches!(&resultado, Err(AiError::Cancelled))
                || matches!(&resultado, Err(AiError::Cli(m)) if m.contains("não foi possível iniciar")),
            "{resultado:?}"
        );
        // nenhum processo fica aberto: se o filho chegou a ser criado, ele sai do slot já recolhido
        let slot = cancel.child.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(slot) = slot {
            let mut filho = slot.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                filho.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(Some(_)))),
                "o processo do Grok ficou aberto"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn grok_entrega_utf8_partido_e_quebras_de_linha_sem_cortar() {
        let _guard = CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // "Olá" parte o "á" (C3 A1) entre dois blocos; a última linha não tem quebra no fim
        let script = write_fake_script(
            "grok_utf8.sh",
            "printf 'Ol\\303'\nsleep 0.2\nprintf '\\241, a\\303\\247\\303\\243o\\n\\nfim sem barra'",
        );
        let cfg = cli_cfg_for("grok-cli", &script.to_string_lossy(), "");
        let mut partes = Vec::new();
        let text = stream_cli(&cfg, &Prompt { system: "s".into(), user: "u".into() }, &Cancel::new(), false, |t| {
            partes.push(t.to_string())
        })
        .unwrap();
        assert_eq!(text, "Olá, ação\n\nfim sem barra");
        assert_eq!(partes.concat(), text);
        assert_eq!(partes.first().map(String::as_str), Some("Ol"), "o primeiro pedaço não pode cortar o caractere");
        assert!(partes.len() >= 2, "esperava entrega em mais de um pedaço: {partes:?}");
    }

    #[test]
    #[ignore = "executa o claude CLI real instalado na máquina"]
    fn streaming_real_com_claude_cli() {
        let cfg = Config::from_vars(|k| (k == "MYGUI_AI_PROVIDER").then(|| "claude-cli".into())).unwrap().unwrap();
        assert_eq!(cfg.provider, Provider::ClaudeCli);
        let prompt = crate::fix_error(
            "SELEC 1 FROM clientes",
            "ERROR 1064 (42000): You have an error in your SQL syntax",
            "MySQL 8.4",
            "clientes(id int, nome varchar(80))\n",
        );
        let mut chunks = Vec::new();
        let text = crate::stream(&cfg, &prompt, &Cancel::new(), |c| chunks.push(c.to_string())).unwrap();
        assert!(!chunks.is_empty(), "esperava chunks em streaming");
        let extracted = crate::extract_sql(&text).expect("esperava bloco ```sql na resposta");
        assert!(extracted.to_ascii_uppercase().contains("SELECT"), "{extracted}");
    }
}
