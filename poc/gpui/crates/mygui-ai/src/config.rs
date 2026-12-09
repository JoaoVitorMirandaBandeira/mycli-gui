//! Configuração por variáveis de ambiente (o cofre do sistema para a chave vem com #22).
//!
//! | Variável | Efeito |
//! |---|---|
//! | `ANTHROPIC_API_KEY` ou `MYGUI_AI_KEY` | chave; sozinha já liga o assistente com a Anthropic |
//! | `MYGUI_AI_PROVIDER` | `anthropic` (padrão), `openai` (endpoint compatível) ou `ollama` (local) |
//! | `MYGUI_AI_URL` | endpoint completo (obrigatório em `openai`) |
//! | `MYGUI_AI_MODEL` | modelo (obrigatório em `openai` e `ollama`) |
use std::fmt;

pub const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
pub const ANTHROPIC_MODEL: &str = "claude-opus-5-5";
pub const OLLAMA_URL: &str = "http://localhost:11434/v1/chat/completions";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    /// API Messages da Anthropic (`x-api-key`, eventos `content_block_delta`).
    Anthropic,
    /// Qualquer `/v1/chat/completions` compatível com OpenAI.
    OpenAi,
    /// Ollama local, pelo endpoint compatível com OpenAI: nada sai da máquina.
    Ollama,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic",
            Provider::OpenAi => "endpoint compatível",
            Provider::Ollama => "Ollama (local)",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub provider: Provider,
    pub url: String,
    pub model: String,
    key: Option<String>,
}

/// A chave nunca aparece em `{:?}` (logs, mensagens de erro).
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("provider", &self.provider)
            .field("url", &self.url)
            .field("model", &self.model)
            .field("key", &self.key.as_ref().map(|_| "…"))
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("MYGUI_AI_PROVIDER inválido: {0} (use anthropic, openai ou ollama)")]
    Provider(String),
    #[error("falta {0} para o assistente de IA")]
    Missing(&'static str),
    #[error("MYGUI_AI_URL recusada: {0} (só https://, ou http:// para localhost)")]
    Url(String),
}

impl Config {
    /// Lê do ambiente do processo. `Ok(None)`: o assistente fica desligado.
    pub fn from_env() -> Result<Option<Config>, ConfigError> {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    /// Como `from_env`, com as variáveis vindas de `get` (testes).
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Option<Config>, ConfigError> {
        let var = |k: &str| get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let key = var("MYGUI_AI_KEY");
        let provider = match var("MYGUI_AI_PROVIDER").map(|p| p.to_ascii_lowercase()) {
            None => {
                let key = key.or_else(|| var("ANTHROPIC_API_KEY"));
                if key.is_none() {
                    return Ok(None);
                }
                return Self::build(Provider::Anthropic, var("MYGUI_AI_URL"), var("MYGUI_AI_MODEL"), key).map(Some);
            }
            Some(p) => match p.as_str() {
                "anthropic" | "claude" => Provider::Anthropic,
                "openai" | "compat" => Provider::OpenAi,
                "ollama" => Provider::Ollama,
                _ => return Err(ConfigError::Provider(p)),
            },
        };
        let key = match provider {
            Provider::Anthropic => key.or_else(|| var("ANTHROPIC_API_KEY")),
            _ => key,
        };
        Self::build(provider, var("MYGUI_AI_URL"), var("MYGUI_AI_MODEL"), key).map(Some)
    }

    fn build(
        provider: Provider,
        url: Option<String>,
        model: Option<String>,
        key: Option<String>,
    ) -> Result<Config, ConfigError> {
        let url = match (provider, url) {
            (_, Some(u)) => u,
            (Provider::Anthropic, None) => ANTHROPIC_URL.into(),
            (Provider::Ollama, None) => OLLAMA_URL.into(),
            (Provider::OpenAi, None) => return Err(ConfigError::Missing("MYGUI_AI_URL")),
        };
        if !allowed_url(&url) {
            return Err(ConfigError::Url(url));
        }
        let model = match (provider, model) {
            (_, Some(m)) => m,
            (Provider::Anthropic, None) => ANTHROPIC_MODEL.into(),
            _ => return Err(ConfigError::Missing("MYGUI_AI_MODEL")),
        };
        if provider == Provider::Anthropic && key.is_none() {
            return Err(ConfigError::Missing("ANTHROPIC_API_KEY"));
        }
        Ok(Config { provider, url, model, key })
    }

    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// O host para onde o contexto vai (mostrado antes de enviar).
    pub fn host(&self) -> &str {
        let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, r)| r);
        rest.split(['/', '?', '#']).next().unwrap_or_default()
    }

    /// O endpoint oficial da Anthropic (os recursos só dela, como `fallbacks`, valem aqui).
    pub fn is_official_anthropic(&self) -> bool {
        self.provider == Provider::Anthropic && self.url == ANTHROPIC_URL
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

    #[test]
    fn sem_variavel_fica_desligado() {
        assert_eq!(Config::from_vars(vars(&[])), Ok(None));
        assert_eq!(Config::from_vars(vars(&[("ANTHROPIC_API_KEY", "  ")])), Ok(None));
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
    fn erros_de_configuracao() {
        assert_eq!(
            Config::from_vars(vars(&[("MYGUI_AI_PROVIDER", "gemini")])),
            Err(ConfigError::Provider("gemini".into()))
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
        assert!(matches!(
            Config::from_vars(vars(&[("ANTHROPIC_API_KEY", "k"), ("MYGUI_AI_URL", "http://exemplo.com/v1")])),
            Err(ConfigError::Url(_))
        ));
    }

    #[test]
    fn urls_permitidas() {
        assert!(allowed_url("https://api.anthropic.com/v1/messages"));
        assert!(allowed_url("http://localhost:11434/v1/chat/completions"));
        assert!(allowed_url("http://127.0.0.1:8080/x"));
        assert!(allowed_url("http://[::1]:8080/x"));
        assert!(!allowed_url("http://10.0.0.1/x"));
        assert!(!allowed_url("http://localhost.exemplo.com/x"));
        assert!(!allowed_url("https://user:senha@host/x"));
        assert!(!allowed_url("ftp://host/x"));
        assert!(!allowed_url("api.anthropic.com"));
    }
}
