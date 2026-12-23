//! Execução dos CLIs locais de IA (`claude`, `gemini`, `codex`).
//!
//! O prompt vai sempre via `stdin` (nunca em argumentos de linha de comando, para não aparecer no
//! `ps`) e o processo filho é encerrado imediatamente em qualquer cancelamento ou fechamento
//! (`Cancel` ou [`close_all`]), garantindo zero processos órfãos.
use std::io::{BufRead, BufReader, Read as _, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;

use serde_json::Value;

use crate::client::{AiError, MAX_TEXT};
use crate::sse::{Event, parse_anthropic_value};
use crate::{Config, Prompt, Provider};

const MAX_STDERR: usize = 16 * 1024;

pub(crate) type ChildSlot = Arc<Mutex<Option<Child>>>;

static ACTIVE: Mutex<Vec<Weak<Mutex<Option<Child>>>>> = Mutex::new(Vec::new());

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

/// Encerra e recolhe todos os processos do Claude CLI ainda ativos (chamado ao fechar o app).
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

/// Argumentos de linha de comando para o provedor CLI configurado.
pub fn cli_args(provider: Provider, model: &str) -> Vec<String> {
    match provider {
        Provider::ClaudeCli => claude_args(model),
        Provider::GeminiCli => gemini_args(model),
        Provider::CodexCli => codex_args(model),
        Provider::Anthropic | Provider::Gemini | Provider::OpenAi | Provider::Ollama => Vec::new(),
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
        Provider::Anthropic | Provider::Gemini | Provider::OpenAi | Provider::Ollama => CliEvent::Ignore,
    }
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
    let mut cmd = Command::new(&cfg.cli_path);
    let args = if plan_analysis {
        assert_eq!(cfg.provider, Provider::ClaudeCli);
        claude_plan_args(&cfg.model)
    } else {
        cli_args(cfg.provider, &cfg.model)
    };
    cmd.args(args)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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

    let mut raw = Vec::new();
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
