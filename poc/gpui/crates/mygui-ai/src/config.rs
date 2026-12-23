//! Configuração do assistente de IA: interface (cofre + `state.json`) e variáveis de ambiente.
//!
//! | Variável | Efeito |
//! |---|---|
//! | `ANTHROPIC_API_KEY` ou `MYGUI_AI_KEY` | chave; sozinha já liga o assistente com a Anthropic |
//! | `GEMINI_API_KEY` (ou `GOOGLE_API_KEY`) | chave do Gemini (endpoint compatível com OpenAI) |
//! | `MYGUI_AI_PROVIDER` | `off`, `claude-cli`, `gemini-cli`, `codex-cli`, `grok-cli`, `anthropic`, `gemini`, `openai` ou `ollama` |
//! | `MYGUI_AI_URL` | endpoint completo (obrigatório em `openai`) |
//! | `MYGUI_AI_MODEL` | modelo (obrigatório em `openai` e `ollama`; opcional nos CLIs) |
//! | `MYGUI_AI_CLI` | caminho personalizado do executável do CLI (`claude`, `gemini`, `codex` ou `grok`) |
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

pub const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
pub const ANTHROPIC_MODEL: &str = "claude-opus-5-5";
pub const GEMINI_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions";
pub const GEMINI_MODEL: &str = "gemini-2.5-flash";
pub const OLLAMA_URL: &str = "http://localhost:11434/v1/chat/completions";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    /// Claude Code CLI local (`claude -p`): usa a autenticação local, sem API Key.
    ClaudeCli,
    /// Gemini CLI local (`gemini --output-format stream-json`): usa a autenticação local.
    GeminiCli,
    /// OpenAI Codex CLI local (`codex exec --json --sandbox read-only … -`): usa a autenticação local.
    CodexCli,
    /// Grok Build CLI local (`grok --output-format plain --prompt-file …`): usa a conta autenticada.
    GrokCli,
    /// API Messages da Anthropic (`x-api-key`, eventos `content_block_delta`).
    Anthropic,
    /// Google Gemini via endpoint compatível com OpenAI.
    Gemini,
    /// Qualquer `/v1/chat/completions` compatível com OpenAI.
    OpenAi,
    /// Ollama local, pelo endpoint compatível com OpenAI: nada sai da máquina.
    Ollama,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Provider::ClaudeCli => "Claude local (CLI)",
            Provider::GeminiCli => "Gemini local (CLI)",
            Provider::CodexCli => "OpenAI / Codex local (CLI)",
            Provider::GrokCli => "Grok local (CLI)",
            Provider::Anthropic => "Anthropic",
            Provider::Gemini => "Gemini",
            Provider::OpenAi => "endpoint compatível",
            Provider::Ollama => "Ollama (local)",
        }
    }

    /// Nome padrão do executável quando o provedor roda por CLI local.
    pub fn cli_binary(self) -> Option<&'static str> {
        match self {
            Provider::ClaudeCli => Some("claude"),
            Provider::GeminiCli => Some("gemini"),
            Provider::CodexCli => Some("codex"),
            Provider::GrokCli => Some("grok"),
            Provider::Anthropic | Provider::Gemini | Provider::OpenAi | Provider::Ollama => None,
        }
    }

    pub fn is_cli(self) -> bool {
        self.cli_binary().is_some()
    }

    /// Este provedor usa chave de API (guardada no cofre do sistema)?
    pub fn uses_api_key(self) -> bool {
        matches!(self, Provider::Anthropic | Provider::Gemini | Provider::OpenAi)
    }
}

/// Opção escolhida pelo usuário nas Configurações (inclui `Off`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProviderChoice {
    #[default]
    Off,
    ClaudeCli,
    GeminiCli,
    CodexCli,
    GrokCli,
    Anthropic,
    Gemini,
    OpenAi,
    Ollama,
}

impl ProviderChoice {
    pub const ALL: [ProviderChoice; 9] = [
        ProviderChoice::Off,
        ProviderChoice::ClaudeCli,
        ProviderChoice::GeminiCli,
        ProviderChoice::CodexCli,
        ProviderChoice::GrokCli,
        ProviderChoice::Anthropic,
        ProviderChoice::Gemini,
        ProviderChoice::OpenAi,
        ProviderChoice::Ollama,
    ];

    pub fn id(self) -> &'static str {
        match self {
            ProviderChoice::Off => "off",
            ProviderChoice::ClaudeCli => "claude-cli",
            ProviderChoice::GeminiCli => "gemini-cli",
            ProviderChoice::CodexCli => "codex-cli",
            ProviderChoice::GrokCli => "grok-cli",
            ProviderChoice::Anthropic => "anthropic",
            ProviderChoice::Gemini => "gemini",
            ProviderChoice::OpenAi => "openai",
            ProviderChoice::Ollama => "ollama",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "off" | "desligado" | "none" => Some(ProviderChoice::Off),
            "claude-cli" | "claude_cli" | "claude-local" | "local-claude" | "cli" => Some(ProviderChoice::ClaudeCli),
            "gemini-cli" | "gemini_cli" | "gemini-local" => Some(ProviderChoice::GeminiCli),
            "codex-cli" | "codex_cli" | "codex" | "openai-cli" | "openai_cli" => Some(ProviderChoice::CodexCli),
            "grok-cli" | "grok_cli" | "grok-local" => Some(ProviderChoice::GrokCli),
            "anthropic" => Some(ProviderChoice::Anthropic),
            "gemini" => Some(ProviderChoice::Gemini),
            "openai" | "compat" => Some(ProviderChoice::OpenAi),
            "ollama" => Some(ProviderChoice::Ollama),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProviderChoice::Off => "Desligado",
            ProviderChoice::ClaudeCli => "Claude local (CLI)",
            ProviderChoice::GeminiCli => "Gemini local (CLI)",
            ProviderChoice::CodexCli => "OpenAI / Codex local (CLI)",
            ProviderChoice::GrokCli => "Grok local (CLI)",
            ProviderChoice::Anthropic => "Anthropic (API Key)",
            ProviderChoice::Gemini => "Gemini (API Key)",
            ProviderChoice::OpenAi => "OpenAI compatível",
            ProviderChoice::Ollama => "Ollama (local)",
        }
    }

    pub fn as_provider(self) -> Option<Provider> {
        match self {
            ProviderChoice::Off => None,
            ProviderChoice::ClaudeCli => Some(Provider::ClaudeCli),
            ProviderChoice::GeminiCli => Some(Provider::GeminiCli),
            ProviderChoice::CodexCli => Some(Provider::CodexCli),
            ProviderChoice::GrokCli => Some(Provider::GrokCli),
            ProviderChoice::Anthropic => Some(Provider::Anthropic),
            ProviderChoice::Gemini => Some(Provider::Gemini),
            ProviderChoice::OpenAi => Some(Provider::OpenAi),
            ProviderChoice::Ollama => Some(Provider::Ollama),
        }
    }

    pub fn from_provider(provider: Provider) -> Self {
        match provider {
            Provider::ClaudeCli => ProviderChoice::ClaudeCli,
            Provider::GeminiCli => ProviderChoice::GeminiCli,
            Provider::CodexCli => ProviderChoice::CodexCli,
            Provider::GrokCli => ProviderChoice::GrokCli,
            Provider::Anthropic => ProviderChoice::Anthropic,
            Provider::Gemini => ProviderChoice::Gemini,
            Provider::OpenAi => ProviderChoice::OpenAi,
            Provider::Ollama => ProviderChoice::Ollama,
        }
    }
}

/// Preferências do assistente gravadas em `state.json` (sem a chave de API, que fica só no cofre).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiSettings {
    pub provider: ProviderChoice,
    pub model: String,
    pub url: String,
    pub cli_path: String,
}

impl AiSettings {
    /// Lê a seção `ai` do `state.json`. Sem a seção (ou com formato inválido), devolve `None`.
    pub fn from_doc(doc: &Value) -> Option<Self> {
        let obj = doc.get("ai")?.as_object()?;
        let provider = obj.get("provider").and_then(Value::as_str).and_then(ProviderChoice::from_id)?;
        let str_field = |k: &str| obj.get(k).and_then(Value::as_str).map(|s| s.trim().to_string()).unwrap_or_default();
        Some(AiSettings { provider, model: str_field("model"), url: str_field("url"), cli_path: str_field("cli_path") })
    }

    /// Converte para JSON sem nenhuma chave ou segredo.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("provider".into(), json!(self.provider.id()));
        if !self.model.trim().is_empty() {
            map.insert("model".into(), json!(self.model.trim()));
        }
        if !self.url.trim().is_empty() {
            map.insert("url".into(), json!(self.url.trim()));
        }
        if !self.cli_path.trim().is_empty() {
            map.insert("cli_path".into(), json!(self.cli_path.trim()));
        }
        Value::Object(map)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub provider: Provider,
    pub url: String,
    pub model: String,
    pub cli_path: String,
    key: Option<String>,
}

/// A chave nunca aparece em `{:?}` (logs, mensagens de erro).
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("provider", &self.provider)
            .field("url", &self.url)
            .field("model", &self.model)
            .field("cli_path", &self.cli_path)
            .field("key", &self.key.as_ref().map(|_| "…"))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error(
        "MYGUI_AI_PROVIDER inválido: {0} (use off, claude-cli, gemini-cli, codex-cli, grok-cli, anthropic, gemini, openai ou ollama)"
    )]
    Provider(String),
    #[error("falta {0} para o assistente de IA")]
    Missing(&'static str),
    #[error("MYGUI_AI_URL recusada: {0} (só https://, ou http:// para localhost)")]
    Url(String),
    #[error("executável do CLI de IA não encontrado: {0}")]
    CliNotFound(String),
}

impl Config {
    /// Lê do ambiente do processo. `Ok(None)`: o assistente fica desligado.
    pub fn from_env() -> Result<Option<Config>, ConfigError> {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    /// Como `from_env`, com as variáveis vindas de `get` (testes).
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Option<Config>, ConfigError> {
        Self::from_vars_with(get, default_detect_cli)
    }

    /// Como `from_vars`, com detector de CLI injetado (testes sem depender da máquina).
    pub fn from_vars_with(
        get: impl Fn(&str) -> Option<String>,
        detect_cli: impl Fn(&str, Option<&str>) -> Option<PathBuf>,
    ) -> Result<Option<Config>, ConfigError> {
        let var = |k: &str| clean(get(k));
        let key = var("MYGUI_AI_KEY");
        let provider = match var("MYGUI_AI_PROVIDER").map(|p| p.to_ascii_lowercase()) {
            None => {
                if let Some(key) = key.or_else(|| var("ANTHROPIC_API_KEY")) {
                    return Self::build_with(
                        Provider::Anthropic,
                        var("MYGUI_AI_URL"),
                        var("MYGUI_AI_MODEL"),
                        None,
                        Some(key),
                        &detect_cli,
                    )
                    .map(Some);
                }
                if let Some(key) = var("GEMINI_API_KEY").or_else(|| var("GOOGLE_API_KEY")) {
                    return Self::build_with(
                        Provider::Gemini,
                        var("MYGUI_AI_URL"),
                        var("MYGUI_AI_MODEL"),
                        None,
                        Some(key),
                        &detect_cli,
                    )
                    .map(Some);
                }
                return Ok(None);
            }
            Some(p) => match p.as_str() {
                "off" | "desligado" | "none" => return Ok(None),
                "claude-cli" | "claude_cli" | "claude-local" | "local-claude" | "cli" => Provider::ClaudeCli,
                "gemini-cli" | "gemini_cli" | "gemini-local" => Provider::GeminiCli,
                "codex-cli" | "codex_cli" | "codex" | "openai-cli" | "openai_cli" => Provider::CodexCli,
                "grok-cli" | "grok_cli" | "grok-local" => Provider::GrokCli,
                "anthropic" | "claude" => Provider::Anthropic,
                "gemini" => Provider::Gemini,
                "openai" | "compat" => Provider::OpenAi,
                "ollama" => Provider::Ollama,
                _ => return Err(ConfigError::Provider(p)),
            },
        };
        let key = match provider {
            Provider::Anthropic => key.or_else(|| var("ANTHROPIC_API_KEY")),
            Provider::Gemini => key.or_else(|| var("GEMINI_API_KEY")).or_else(|| var("GOOGLE_API_KEY")),
            Provider::OpenAi => key,
            Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli | Provider::Ollama => {
                None
            }
        };
        Self::build_with(provider, var("MYGUI_AI_URL"), var("MYGUI_AI_MODEL"), var("MYGUI_AI_CLI"), key, &detect_cli)
            .map(Some)
    }

    /// Monta a configuração a partir das preferências da interface e da chave no cofre (com
    /// fallback opcional para a chave no ambiente quando não há chave no cofre).
    pub fn from_settings(
        settings: &AiSettings,
        vault_key: Option<String>,
        env_get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Config>, ConfigError> {
        Self::from_settings_with(settings, vault_key, env_get, default_detect_cli)
    }

    pub fn from_settings_with(
        settings: &AiSettings,
        vault_key: Option<String>,
        env_get: impl Fn(&str) -> Option<String>,
        detect_cli: impl Fn(&str, Option<&str>) -> Option<PathBuf>,
    ) -> Result<Option<Config>, ConfigError> {
        let Some(provider) = settings.provider.as_provider() else {
            return Ok(None);
        };
        let var = |k: &str| clean(env_get(k));
        let key = match provider {
            Provider::Anthropic => {
                clean(vault_key).or_else(|| var("MYGUI_AI_KEY")).or_else(|| var("ANTHROPIC_API_KEY"))
            }
            Provider::Gemini => clean(vault_key)
                .or_else(|| var("MYGUI_AI_KEY"))
                .or_else(|| var("GEMINI_API_KEY"))
                .or_else(|| var("GOOGLE_API_KEY")),
            Provider::OpenAi => clean(vault_key).or_else(|| var("MYGUI_AI_KEY")),
            Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli | Provider::Ollama => {
                None
            }
        };
        Self::build_with(
            provider,
            clean_str(&settings.url),
            clean_str(&settings.model),
            clean_str(&settings.cli_path),
            key,
            &detect_cli,
        )
        .map(Some)
    }

    /// Resolve a configuração efetiva combinando preferências da interface (`ui`), cofre e ambiente:
    /// - Se `MYGUI_AI_PROVIDER` estiver definido no ambiente (override explícito via terminal),
    ///   ele vence a config salva da interface.
    /// - Senão, se houver config salva da interface (`ui = Some(...)`), ela vale (incluindo
    ///   `Desligado` frente a chaves soltas no shell).
    /// - Senão (`ui = None`), cai no ambiente (`from_vars`).
    pub fn resolve(
        ui: Option<&AiSettings>,
        vault_key: Option<String>,
        env_get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Config>, ConfigError> {
        Self::resolve_with(ui, vault_key, env_get, default_detect_cli)
    }

    pub fn resolve_with(
        ui: Option<&AiSettings>,
        vault_key: Option<String>,
        env_get: impl Fn(&str) -> Option<String>,
        detect_cli: impl Fn(&str, Option<&str>) -> Option<PathBuf>,
    ) -> Result<Option<Config>, ConfigError> {
        if clean(env_get("MYGUI_AI_PROVIDER")).is_some() {
            return Self::from_vars_with(env_get, detect_cli);
        }
        match ui {
            Some(settings) => Self::from_settings_with(settings, vault_key, env_get, detect_cli),
            None => Self::from_vars_with(env_get, detect_cli),
        }
    }

    fn build_with(
        provider: Provider,
        url: Option<String>,
        model: Option<String>,
        cli_path: Option<String>,
        key: Option<String>,
        detect_cli: impl Fn(&str, Option<&str>) -> Option<PathBuf>,
    ) -> Result<Config, ConfigError> {
        if let Some(bin) = provider.cli_binary() {
            let custom = cli_path.as_deref();
            let resolved = detect_cli(bin, custom).ok_or_else(|| {
                let what = custom
                    .map(|p| format!("“{p}”"))
                    .unwrap_or_else(|| format!("“{bin}” no PATH nem em ~/.local/bin/{bin}"));
                ConfigError::CliNotFound(what)
            })?;
            return Ok(Config {
                provider,
                url: String::new(),
                model: model.unwrap_or_default(),
                cli_path: resolved.to_string_lossy().into_owned(),
                key: None,
            });
        }
        let url = match (provider, url) {
            (_, Some(u)) => u,
            (Provider::Anthropic, None) => ANTHROPIC_URL.into(),
            (Provider::Gemini, None) => GEMINI_URL.into(),
            (Provider::Ollama, None) => OLLAMA_URL.into(),
            (Provider::OpenAi, None) => return Err(ConfigError::Missing("MYGUI_AI_URL")),
            (Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli, None) => {
                unreachable!()
            }
        };
        if !allowed_url(&url) {
            return Err(ConfigError::Url(url));
        }
        let model = match (provider, model) {
            (_, Some(m)) => m,
            (Provider::Anthropic, None) => ANTHROPIC_MODEL.into(),
            (Provider::Gemini, None) => GEMINI_MODEL.into(),
            _ => return Err(ConfigError::Missing("MYGUI_AI_MODEL")),
        };
        match provider {
            Provider::Anthropic if key.is_none() => return Err(ConfigError::Missing("ANTHROPIC_API_KEY")),
            Provider::Gemini if key.is_none() => return Err(ConfigError::Missing("GEMINI_API_KEY")),
            _ => {}
        }
        Ok(Config { provider, url, model, cli_path: String::new(), key })
    }

    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// O destino para onde o contexto vai (mostrado antes de enviar).
    pub fn host(&self) -> &str {
        match self.provider {
            Provider::ClaudeCli => return "claude local",
            Provider::GeminiCli => return "gemini local",
            Provider::CodexCli => return "codex local",
            Provider::GrokCli => return "grok local",
            _ => {}
        }
        let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, r)| r);
        rest.split(['/', '?', '#']).next().unwrap_or_default()
    }

    /// Rótulo do modelo para exibir na interface (`padrão` quando o CLI escolhe).
    pub fn model_label(&self) -> &str {
        if self.model.is_empty() { "padrão" } else { &self.model }
    }

    /// O endpoint oficial da Anthropic (os recursos só dela, como `fallbacks`, valem aqui).
    pub fn is_official_anthropic(&self) -> bool {
        self.provider == Provider::Anthropic && self.url == ANTHROPIC_URL
    }
}

fn clean(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn clean_str(v: &str) -> Option<String> {
    let trimmed = v.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Procura o executável `bin` (`claude`, `gemini`, `codex` ou `grok`) no sistema (`PATH` e
/// `~/.local/bin/<bin>`), ou valida o caminho personalizado informado.
pub fn detect_cli(bin: &str, custom: Option<&str>) -> Option<PathBuf> {
    default_detect_cli(bin, custom)
}

/// Atalho mantido para compatibilidade: procura o executável `claude`.
pub fn detect_claude_cli(custom: Option<&str>) -> Option<PathBuf> {
    detect_cli("claude", custom)
}

fn default_detect_cli(bin: &str, custom: Option<&str>) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH");
    let home = home_dir();
    detect_cli_with(bin, custom, path_var.as_deref(), home.as_deref(), is_executable)
}

pub fn detect_claude_cli_with(
    custom: Option<&str>,
    path_var: Option<&OsStr>,
    home: Option<&Path>,
    is_exec: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    detect_cli_with("claude", custom, path_var, home, is_exec)
}

pub fn detect_cli_with(
    bin: &str,
    custom: Option<&str>,
    path_var: Option<&OsStr>,
    home: Option<&Path>,
    is_exec: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let custom = custom.map(str::trim).filter(|s| !s.is_empty());
    if let Some(raw) = custom {
        let expanded = expand_tilde(raw, home);
        if raw.contains('/') || raw.contains('\\') || raw.starts_with('~') {
            return is_exec(&expanded).then_some(expanded);
        }
        if let Some(found) = find_in_path(raw, path_var, &is_exec) {
            return Some(found);
        }
        if raw == bin
            && let Some(local) = local_bin_cli(home, bin)
            && is_exec(&local)
        {
            return Some(local);
        }
        return None;
    }
    if let Some(found) = find_in_path(bin, path_var, &is_exec) {
        return Some(found);
    }
    if let Some(local) = local_bin_cli(home, bin)
        && is_exec(&local)
    {
        return Some(local);
    }
    #[cfg(unix)]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let p = Path::new(dir).join(bin);
        if is_exec(&p) {
            return Some(p);
        }
    }
    None
}

fn find_in_path(name: &str, path_var: Option<&OsStr>, is_exec: &impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        #[cfg(windows)]
        let candidates = [dir.join(format!("{name}.exe")), dir.join(format!("{name}.cmd")), dir.join(name)];
        #[cfg(not(windows))]
        let candidates = [dir.join(name)];
        for candidate in candidates {
            if is_exec(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn local_bin_cli(home: Option<&Path>, bin: &str) -> Option<PathBuf> {
    let dir = home?.join(".local").join("bin");
    #[cfg(windows)]
    return Some(dir.join(format!("{bin}.exe")));
    #[cfg(not(windows))]
    Some(dir.join(bin))
}

pub fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    let Some(home) = home else { return PathBuf::from(raw) };
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).filter(|h| !h.is_empty()).map(PathBuf::from)
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `https://` em qualquer host; `http://` só para a própria máquina (Ollama). Sem usuário na URL.
pub fn allowed_url(url: &str) -> bool {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if authority.starts_with('[') {
        authority.split(']').next().map(|h| format!("{h}]")).unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default().to_string()
    };
    match scheme.as_str() {
        "https" => !host.is_empty(),
        "http" => matches!(host.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "[::1]"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    fn fake_cli(bin: &str, custom: Option<&str>) -> Option<PathBuf> {
        Some(PathBuf::from(custom.map(str::to_string).unwrap_or_else(|| format!("/home/u/.local/bin/{bin}"))))
    }

    #[test]
    fn sem_variavel_fica_desligado() {
        assert_eq!(Config::from_vars(vars(&[])), Ok(None));
        assert_eq!(Config::from_vars(vars(&[("ANTHROPIC_API_KEY", "  ")])), Ok(None));
        assert_eq!(Config::from_vars(vars(&[("GEMINI_API_KEY", "  ")])), Ok(None));
        assert_eq!(Config::from_vars(vars(&[("MYGUI_AI_PROVIDER", "off"), ("ANTHROPIC_API_KEY", "sk-x")])), Ok(None));
    }

    #[test]
    fn a_chave_da_anthropic_liga_com_os_padroes() {
        let c = Config::from_vars(vars(&[("ANTHROPIC_API_KEY", "sk-x")])).unwrap().unwrap();
        assert_eq!(c.provider, Provider::Anthropic);
        assert_eq!(c.url, ANTHROPIC_URL);
        assert_eq!(c.model, ANTHROPIC_MODEL);
        assert_eq!(c.key(), Some("sk-x"));
        assert!(c.is_official_anthropic());
        assert_eq!(c.host(), "api.anthropic.com");
        assert!(!format!("{c:?}").contains("sk-x"));
    }

    #[test]
    fn a_chave_do_gemini_liga_com_os_padroes() {
        let c = Config::from_vars(vars(&[("GEMINI_API_KEY", "AIza-teste")])).unwrap().unwrap();
        assert_eq!(c.provider, Provider::Gemini);
        assert_eq!(c.url, GEMINI_URL);
        assert_eq!(c.model, GEMINI_MODEL);
        assert_eq!(c.key(), Some("AIza-teste"));
        assert_eq!(c.host(), "generativelanguage.googleapis.com");
        assert!(!format!("{c:?}").contains("AIza-teste"));
    }

    #[test]
    fn ollama_local_sem_chave() {
        let c = Config::from_vars(vars(&[("MYGUI_AI_PROVIDER", "Ollama"), ("MYGUI_AI_MODEL", "qwen2.5-coder")]))
            .unwrap()
            .unwrap();
        assert_eq!(c.provider, Provider::Ollama);
        assert_eq!(c.url, OLLAMA_URL);
        assert_eq!(c.key(), None);
        assert_eq!(c.host(), "localhost:11434");
    }

    #[test]
    fn clis_locais_pelo_ambiente_e_sem_chave() {
        for (prov_env, expected_prov, expected_bin, expected_host) in [
            ("claude-cli", Provider::ClaudeCli, "claude", "claude local"),
            ("gemini-cli", Provider::GeminiCli, "gemini", "gemini local"),
            ("codex-cli", Provider::CodexCli, "codex", "codex local"),
            ("openai-cli", Provider::CodexCli, "codex", "codex local"),
            ("grok-cli", Provider::GrokCli, "grok", "grok local"),
        ] {
            let c = Config::from_vars_with(vars(&[("MYGUI_AI_PROVIDER", prov_env)]), fake_cli).unwrap().unwrap();
            assert_eq!(c.provider, expected_prov);
            assert_eq!(c.cli_path, format!("/home/u/.local/bin/{expected_bin}"));
            assert_eq!(c.model, "");
            assert_eq!(c.model_label(), "padrão");
            assert_eq!(c.host(), expected_host);
            assert_eq!(c.key(), None);
        }

        let c2 = Config::from_vars_with(
            vars(&[("MYGUI_AI_PROVIDER", "claude-cli"), ("MYGUI_AI_CLI", "/opt/claude"), ("MYGUI_AI_MODEL", "sonnet")]),
            fake_cli,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c2.cli_path, "/opt/claude");
        assert_eq!(c2.model, "sonnet");
        assert_eq!(c2.model_label(), "sonnet");
    }

    #[test]
    fn erros_de_configuracao() {
        assert_eq!(
            Config::from_vars(vars(&[("MYGUI_AI_PROVIDER", "desconhecido")])),
            Err(ConfigError::Provider("desconhecido".into()))
        );
        assert_eq!(
            Config::from_vars(vars(&[("MYGUI_AI_PROVIDER", "openai"), ("MYGUI_AI_MODEL", "m")])),
            Err(ConfigError::Missing("MYGUI_AI_URL"))
        );
        assert_eq!(
            Config::from_vars(vars(&[("MYGUI_AI_PROVIDER", "ollama")])),
            Err(ConfigError::Missing("MYGUI_AI_MODEL"))
        );
        assert_eq!(
            Config::from_vars(vars(&[("MYGUI_AI_PROVIDER", "anthropic")])),
            Err(ConfigError::Missing("ANTHROPIC_API_KEY"))
        );
        assert_eq!(
            Config::from_vars(vars(&[("MYGUI_AI_PROVIDER", "gemini")])),
            Err(ConfigError::Missing("GEMINI_API_KEY"))
        );
        assert!(matches!(
            Config::from_vars(vars(&[("ANTHROPIC_API_KEY", "k"), ("MYGUI_AI_URL", "http://exemplo.com/v1")])),
            Err(ConfigError::Url(_))
        ));
        for prov in ["claude-cli", "gemini-cli", "codex-cli", "grok-cli"] {
            assert!(matches!(
                Config::from_vars_with(vars(&[("MYGUI_AI_PROVIDER", prov)]), |_, _| None),
                Err(ConfigError::CliNotFound(_))
            ));
        }
    }

    #[test]
    fn urls_permitidas() {
        assert!(allowed_url("https://api.anthropic.com/v1/messages"));
        assert!(allowed_url(GEMINI_URL));
        assert!(allowed_url("http://localhost:11434/v1/chat/completions"));
        assert!(allowed_url("http://127.0.0.1:8080/x"));
        assert!(allowed_url("http://[::1]:8080/x"));
        assert!(!allowed_url("http://10.0.0.1/x"));
        assert!(!allowed_url("http://localhost.exemplo.com/x"));
        assert!(!allowed_url("https://user:senha@host/x"));
        assert!(!allowed_url("ftp://host/x"));
        assert!(!allowed_url("api.anthropic.com"));
    }

    #[test]
    fn deteccao_dos_clis_path_e_home() {
        let home = Path::new("/home/joao");
        let path = OsStr::new("/usr/bin:/bin");
        for bin in ["claude", "gemini", "codex", "grok"] {
            let local = PathBuf::from(format!("/home/joao/.local/bin/{bin}"));
            let usr_bin = PathBuf::from(format!("/usr/bin/{bin}"));

            assert_eq!(detect_cli_with(bin, None, Some(path), Some(home), |_| false), None);
            assert_eq!(detect_cli_with(bin, None, Some(path), Some(home), |p| p == local), Some(local.clone()));
            assert_eq!(
                detect_cli_with(bin, None, Some(path), Some(home), |p| p == usr_bin || p == local),
                Some(usr_bin.clone())
            );
            let custom = PathBuf::from(format!("/home/joao/tools/{bin}-dev"));
            assert_eq!(
                detect_cli_with(bin, Some(&format!("~/tools/{bin}-dev")), Some(path), Some(home), |p| p == custom),
                Some(custom)
            );
            assert_eq!(detect_cli_with(bin, Some("/nao/existe/cli"), Some(path), Some(home), |p| p == usr_bin), None);
        }
    }

    #[test]
    fn resolucao_ui_vs_env() {
        // 1. UI não configurada: cai no ambiente
        let c = Config::resolve_with(None, None, vars(&[("ANTHROPIC_API_KEY", "sk-env")]), fake_cli).unwrap().unwrap();
        assert_eq!(c.provider, Provider::Anthropic);
        assert_eq!(c.key(), Some("sk-env"));

        // 2. UI desligada explicitamente vence chaves ambiente
        let off = AiSettings { provider: ProviderChoice::Off, ..Default::default() };
        assert_eq!(
            Config::resolve_with(Some(&off), None, vars(&[("ANTHROPIC_API_KEY", "sk-env")]), fake_cli),
            Ok(None)
        );
        assert_eq!(Config::resolve_with(Some(&off), None, vars(&[("GEMINI_API_KEY", "AIza-env")]), fake_cli), Ok(None));

        // 3. UI configurada para ClaudeCli / GeminiCli / CodexCli vence ambiente
        let cli_ui = AiSettings {
            provider: ProviderChoice::ClaudeCli,
            model: "opus".into(),
            url: String::new(),
            cli_path: String::new(),
        };
        let c = Config::resolve_with(Some(&cli_ui), None, vars(&[("ANTHROPIC_API_KEY", "sk-env")]), fake_cli)
            .unwrap()
            .unwrap();
        assert_eq!(c.provider, Provider::ClaudeCli);
        assert_eq!(c.model, "opus");

        let gem_cli_ui =
            AiSettings { provider: ProviderChoice::GeminiCli, model: "flash".into(), ..Default::default() };
        let c = Config::resolve_with(Some(&gem_cli_ui), None, vars(&[]), fake_cli).unwrap().unwrap();
        assert_eq!(c.provider, Provider::GeminiCli);
        assert_eq!(c.model, "flash");

        let codex_ui = AiSettings { provider: ProviderChoice::CodexCli, ..Default::default() };
        let c = Config::resolve_with(Some(&codex_ui), None, vars(&[]), fake_cli).unwrap().unwrap();
        assert_eq!(c.provider, Provider::CodexCli);

        let grok_ui =
            AiSettings { provider: ProviderChoice::GrokCli, model: "grok-modelo".into(), ..Default::default() };
        let c = Config::resolve_with(Some(&grok_ui), None, vars(&[("ANTHROPIC_API_KEY", "sk-env")]), fake_cli)
            .unwrap()
            .unwrap();
        assert_eq!(c.provider, Provider::GrokCli);
        assert_eq!(c.model, "grok-modelo");
        assert_eq!(c.key(), None);

        // 4. UI Anthropic e Gemini usam chave do cofre com prioridade sobre ambiente, sem vazar em Debug
        let ant_ui = AiSettings {
            provider: ProviderChoice::Anthropic,
            model: ANTHROPIC_MODEL.into(),
            url: ANTHROPIC_URL.into(),
            cli_path: String::new(),
        };
        let c = Config::resolve_with(
            Some(&ant_ui),
            Some("sk-cofre-super-secreta".into()),
            vars(&[("ANTHROPIC_API_KEY", "sk-env")]),
            fake_cli,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c.key(), Some("sk-cofre-super-secreta"));
        assert!(!format!("{c:?}").contains("sk-cofre-super-secreta"));

        let gem_ui = AiSettings {
            provider: ProviderChoice::Gemini,
            model: GEMINI_MODEL.into(),
            url: GEMINI_URL.into(),
            cli_path: String::new(),
        };
        let c = Config::resolve_with(
            Some(&gem_ui),
            Some("AIza-cofre-segredo".into()),
            vars(&[("GEMINI_API_KEY", "AIza-env")]),
            fake_cli,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c.provider, Provider::Gemini);
        assert_eq!(c.key(), Some("AIza-cofre-segredo"));
        assert!(!format!("{c:?}").contains("AIza-cofre-segredo"));

        // 5. OpenAI compatível com chave opcional no cofre, sem vazar em Debug
        let oai_ui = AiSettings {
            provider: ProviderChoice::OpenAi,
            model: "gpt-4o-mini".into(),
            url: "https://api.openai.com/v1/chat/completions".into(),
            cli_path: String::new(),
        };
        let c =
            Config::resolve_with(Some(&oai_ui), Some("sk-oai-segredo".into()), vars(&[]), fake_cli).unwrap().unwrap();
        assert_eq!(c.provider, Provider::OpenAi);
        assert_eq!(c.key(), Some("sk-oai-segredo"));
        assert!(!format!("{c:?}").contains("sk-oai-segredo"));
        let c_no_key = Config::resolve_with(Some(&oai_ui), None, vars(&[]), fake_cli).unwrap().unwrap();
        assert_eq!(c_no_key.key(), None);

        // 6. MYGUI_AI_PROVIDER explícito no shell faz override na config da UI
        let c = Config::resolve_with(
            Some(&ant_ui),
            Some("sk-cofre".into()),
            vars(&[("MYGUI_AI_PROVIDER", "ollama"), ("MYGUI_AI_MODEL", "qwen2.5-coder")]),
            fake_cli,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c.provider, Provider::Ollama);
        assert_eq!(c.model, "qwen2.5-coder");
        assert_eq!(c.key(), None);

        // 7. MYGUI_AI_PROVIDER=off desliga mesmo com UI configurada
        assert_eq!(
            Config::resolve_with(
                Some(&ant_ui),
                Some("sk-cofre".into()),
                vars(&[("MYGUI_AI_PROVIDER", "off")]),
                fake_cli
            ),
            Ok(None)
        );
    }

    /// Cada escolha da interface vai ao `state.json` e volta igual; o id do Grok é `grok-cli`.
    #[test]
    fn escolhas_da_interface_fazem_ida_e_volta_pelo_json() {
        assert_eq!(ProviderChoice::GrokCli.id(), "grok-cli");
        for choice in ProviderChoice::ALL {
            assert_eq!(ProviderChoice::from_id(choice.id()), Some(choice));
            let s = AiSettings { provider: choice, model: "m".into(), ..Default::default() };
            assert_eq!(AiSettings::from_doc(&json!({ "ai": s.to_json() })), Some(s));
        }
        assert_eq!(ProviderChoice::from_id("grok_cli"), Some(ProviderChoice::GrokCli));
        assert_eq!(ProviderChoice::from_id("grok-local"), Some(ProviderChoice::GrokCli));
    }

    #[test]
    fn settings_json_nunca_leva_chave() {
        let s = AiSettings {
            provider: ProviderChoice::Anthropic,
            model: "claude-opus-5-5".into(),
            url: ANTHROPIC_URL.into(),
            cli_path: String::new(),
        };
        let v = s.to_json();
        assert!(v.get("key").is_none());
        assert!(v.get("api_key").is_none());
        let doc = json!({ "ai": v });
        assert_eq!(AiSettings::from_doc(&doc), Some(s));
        assert_eq!(AiSettings::from_doc(&json!({ "ai": { "provider": "invalido" } })), None);
    }

    /// A lista de permissões (`ai.result_grants`) convive com a configuração: só com ela ausente a IA
    /// fica desligada, e a permissão não cria configuração nenhuma.
    #[test]
    fn result_grants_nao_liga_a_ia_e_nao_some_com_a_configuracao() {
        let so_permissoes = json!({ "ai": { "result_grants": [{ "alias": "local", "owner": "ana@127.0.0.1:3398" }] } });
        assert_eq!(AiSettings::from_doc(&so_permissoes), None);
        let com_config = json!({
            "ai": {
                "provider": "ollama",
                "model": "qwen2.5-coder",
                "url": "http://127.0.0.1:11434/api/chat",
                "result_grants": [{ "alias": "local", "owner": "ana@127.0.0.1:3398" }]
            }
        });
        let s = AiSettings::from_doc(&com_config).expect("configuração presente");
        assert_eq!(s.provider, ProviderChoice::Ollama);
        assert_eq!(s.model, "qwen2.5-coder");
    }
}
