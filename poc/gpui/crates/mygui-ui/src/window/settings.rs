//! Popup de Configurações (botão ⚙ no cabeçalho, #209):
//! - "Linhas máx. por resultado" da aba ativa (migrado do dropdown anterior);
//! - "✨ Assistente de IA" (#40): Desligado, Claude local (CLI), Anthropic (API Key),
//!   OpenAI compatível e Ollama (local), com botão "Testar", aviso de privacidade e
//!   armazenamento exclusivo de chaves no cofre do sistema (#22).
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, Global, InteractiveElement as _, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled, Subscription, Task, WeakEntity,
    Window, div, px,
};
use mygui_ai::{
    ANTHROPIC_MODEL, ANTHROPIC_URL, AiError, AiSettings, Cancel, Config, ConfigError, OLLAMA_URL, Prompt, Provider,
    ProviderChoice, allowed_url, detect_claude_cli, stream,
};
use mygui_db::state_file;
use serde_json::Value;

use super::MainWindow;
use super::vault::{delete_ai_secret, read_ai_secret, write_ai_secret};
use crate::connection::{LIMITS, limit_label};
use crate::theme::Palette;
use crate::widgets::{MenuTrigger, button, primary, segmented, select_box};

/// Estado vivo do Assistente de IA na janela (#209). Fica num `Global` em vez de `OnceLock` para
/// que ligar, alterar ou desligar nas Configurações valha na hora em todas as abas abertas.
#[derive(Clone, Default)]
pub(crate) struct AiRuntime {
    pub ui: Option<AiSettings>,
    /// O usuário salvou configurações na interface nesta sessão (vence até `MYGUI_AI_PROVIDER` do shell).
    pub ui_session_override: bool,
    /// Chaves de API lidas do cofre ou recém-salvas no popup (só em memória).
    pub vault_keys: HashMap<Provider, String>,
    /// Provedores cuja consulta ao cofre já foi concluída nesta sessão.
    pub vault_checked: HashSet<Provider>,
}

impl Global for AiRuntime {}

impl AiRuntime {
    pub(crate) fn from_doc(doc: &Value) -> Self {
        AiRuntime { ui: AiSettings::from_doc(doc), ..Default::default() }
    }

    fn clean_env(get: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
        get(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    }

    fn env_provider_with(get: &impl Fn(&str) -> Option<String>) -> Option<String> {
        Self::clean_env(get, "MYGUI_AI_PROVIDER")
    }

    pub(crate) fn is_env_overriding_with(&self, get: &impl Fn(&str) -> Option<String>) -> bool {
        !self.ui_session_override && Self::env_provider_with(get).is_some()
    }

    /// O assistente está ligado (mesmo que falte algo, o clique no botão mostra o que falta)?
    pub(crate) fn is_enabled(&self) -> bool {
        self.is_enabled_with(|k| std::env::var(k).ok())
    }

    pub(crate) fn is_enabled_with(&self, get: impl Fn(&str) -> Option<String>) -> bool {
        if self.ui_session_override {
            return self.ui.as_ref().is_some_and(|u| u.provider != ProviderChoice::Off);
        }
        if let Some(p) = Self::env_provider_with(&get) {
            return !matches!(p.to_ascii_lowercase().as_str(), "off" | "desligado" | "none");
        }
        if let Some(ui) = &self.ui {
            return ui.provider != ProviderChoice::Off;
        }
        !matches!(Config::from_vars(get), Ok(None))
    }

    /// Se o provedor ativo usa chave do cofre e ainda não foi consultado nesta sessão, devolve-o.
    pub(crate) fn vault_lookup_needed(&self) -> Option<Provider> {
        self.vault_lookup_needed_with(|k| std::env::var(k).ok())
    }

    pub(crate) fn vault_lookup_needed_with(&self, get: impl Fn(&str) -> Option<String>) -> Option<Provider> {
        if self.is_env_overriding_with(&get) {
            return None;
        }
        let provider = self.ui.as_ref()?.provider.as_provider()?;
        (provider.uses_api_key() && !self.vault_checked.contains(&provider)).then_some(provider)
    }

    pub(crate) fn record_vault_key(&mut self, provider: Provider, key: Option<String>) {
        self.vault_checked.insert(provider);
        match key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
            Some(k) => {
                self.vault_keys.insert(provider, k);
            }
            None => {
                self.vault_keys.remove(&provider);
            }
        }
    }

    pub(crate) fn resolve_config(&self) -> Result<Option<Config>, ConfigError> {
        self.resolve_config_with(|k| std::env::var(k).ok())
    }

    pub(crate) fn resolve_config_with(
        &self,
        env_get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Config>, ConfigError> {
        if self.ui_session_override {
            return match &self.ui {
                Some(ui) => {
                    let key = ui.provider.as_provider().and_then(|p| self.vault_keys.get(&p).cloned());
                    Config::from_settings(ui, key, env_get)
                }
                None => Ok(None),
            };
        }
        let key =
            self.ui.as_ref().and_then(|u| u.provider.as_provider()).and_then(|p| self.vault_keys.get(&p).cloned());
        Config::resolve(self.ui.as_ref(), key, env_get)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum VaultKeyState {
    Idle,
    Loading,
    Found(String),
    Missing,
    Failed(String),
}

#[derive(Clone, Debug)]
enum KeyAction {
    Write(String),
    Delete,
    Keep(Option<String>),
}

enum Probe {
    Idle,
    Running(Arc<Cancel>),
    Ok(String),
    Failed(String),
}

const AI_PRIVACY_BULLETS: [&str; 3] = [
    "• Ajuda somente em erros do servidor (botão “✨ Corrigir com IA”).",
    "• Nunca consulta nem envia dados do banco (linhas ou senhas) — envia no máximo o SQL, a mensagem de erro e o schema (nomes e tipos das colunas das tabelas citadas).",
    "• Nunca executa consultas sozinha: a sugestão só vai para o editor se você clicar em “Aplicar no editor”.",
];

pub struct SettingsDialog {
    win: WeakEntity<MainWindow>,
    tab_title: SharedString,
    limit: usize,
    provider: ProviderChoice,
    env_notice: Option<SharedString>,
    cli_path: Entity<InputState>,
    cli_model: Entity<InputState>,
    cli_detected: Option<PathBuf>,
    anthropic_key: Entity<InputState>,
    anthropic_model: Entity<InputState>,
    anthropic_url: Entity<InputState>,
    openai_url: Entity<InputState>,
    openai_model: Entity<InputState>,
    openai_key: Entity<InputState>,
    ollama_url: Entity<InputState>,
    ollama_model: Entity<InputState>,
    anthropic_vault: VaultKeyState,
    openai_vault: VaultKeyState,
    anthropic_clear_key: bool,
    openai_clear_key: bool,
    probe: Probe,
    error: Option<SharedString>,
    saving: bool,
    save_queued: bool,
    _probe: Task<()>,
    _save: Task<()>,
    _vault: Vec<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Drop for SettingsDialog {
    fn drop(&mut self) {
        self.cancel_probe();
    }
}

impl SettingsDialog {
    fn new(
        win: WeakEntity<MainWindow>,
        tab_title: SharedString,
        limit: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let runtime = cx.try_global::<AiRuntime>().cloned().unwrap_or_default();
        let env_cfg = Config::from_env().ok().flatten();
        let env_provider =
            std::env::var("MYGUI_AI_PROVIDER").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let env_has_anthropic = std::env::var("ANTHROPIC_API_KEY").ok().is_some_and(|s| !s.trim().is_empty())
            || std::env::var("MYGUI_AI_KEY").ok().is_some_and(|s| !s.trim().is_empty());

        let env_notice = if !runtime.ui_session_override && env_provider.is_some() {
            Some(SharedString::from(
                "Variável MYGUI_AI_PROVIDER ativa no ambiente; salvar aqui passa a usar a configuração da janela.",
            ))
        } else if runtime.ui.is_none() && env_has_anthropic {
            Some(SharedString::from(
                "Ativo no momento por chave de ambiente (ANTHROPIC_API_KEY). Salvar aqui passa a controlar pela interface.",
            ))
        } else {
            None
        };

        let initial_ui = if !runtime.ui_session_override && env_provider.is_some() {
            env_cfg.as_ref().map(|c| AiSettings {
                provider: ProviderChoice::from_provider(c.provider),
                model: c.model.clone(),
                url: c.url.clone(),
                cli_path: if std::env::var("MYGUI_AI_CLI").ok().is_some_and(|s| !s.trim().is_empty()) {
                    c.cli_path.clone()
                } else {
                    String::new()
                },
            })
        } else {
            runtime.ui.clone()
        };

        let provider = initial_ui
            .as_ref()
            .map(|s| s.provider)
            .or_else(|| env_cfg.as_ref().map(|c| ProviderChoice::from_provider(c.provider)))
            .unwrap_or(ProviderChoice::Off);

        let initial_for =
            |choice: ProviderChoice| -> Option<&AiSettings> { initial_ui.as_ref().filter(|s| s.provider == choice) };

        let field = |window: &mut Window, cx: &mut Context<Self>, text: &str, hint: &str| {
            let (text, hint) = (text.to_string(), hint.to_string());
            cx.new(|cx| InputState::new(window, cx).default_value(text).placeholder(hint))
        };
        let secret_field = |window: &mut Window, cx: &mut Context<Self>, hint: &str| {
            let hint = hint.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(hint).masked(true))
        };

        let cli_path_val = initial_for(ProviderChoice::ClaudeCli).map(|s| s.cli_path.as_str()).unwrap_or("");
        let cli_model_val = initial_for(ProviderChoice::ClaudeCli).map(|s| s.model.as_str()).unwrap_or("");
        let cli_path = field(window, cx, cli_path_val, "automático (PATH ou ~/.local/bin/claude)");
        let cli_model = field(window, cx, cli_model_val, "padrão do CLI (ou ex.: sonnet, opus)");

        let ant_model_val = initial_for(ProviderChoice::Anthropic)
            .map(|s| s.model.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(ANTHROPIC_MODEL);
        let ant_url_val = initial_for(ProviderChoice::Anthropic)
            .map(|s| s.url.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(ANTHROPIC_URL);
        let anthropic_key = secret_field(window, cx, "sk-ant-…");
        let anthropic_model = field(window, cx, ant_model_val, ANTHROPIC_MODEL);
        let anthropic_url = field(window, cx, ant_url_val, ANTHROPIC_URL);

        let oai_url_val = initial_for(ProviderChoice::OpenAi).map(|s| s.url.as_str()).unwrap_or("");
        let oai_model_val = initial_for(ProviderChoice::OpenAi).map(|s| s.model.as_str()).unwrap_or("");
        let openai_url = field(window, cx, oai_url_val, "https://api.openai.com/v1/chat/completions");
        let openai_model = field(window, cx, oai_model_val, "ex.: gpt-4o-mini");
        let openai_key = secret_field(window, cx, "opcional (salva no cofre)");

        let oll_url_val =
            initial_for(ProviderChoice::Ollama).map(|s| s.url.as_str()).filter(|s| !s.is_empty()).unwrap_or(OLLAMA_URL);
        let oll_model_val = initial_for(ProviderChoice::Ollama).map(|s| s.model.as_str()).unwrap_or("");
        let ollama_url = field(window, cx, oll_url_val, OLLAMA_URL);
        let ollama_model = field(window, cx, oll_model_val, "ex.: qwen2.5-coder");

        let cli_detected = detect_claude_cli(Some(cli_path_val).filter(|s| !s.trim().is_empty()));

        let subs = vec![
            cx.subscribe(&cli_path, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    this.refresh_cli_detection(cx);
                    cx.notify();
                }
            }),
            cx.subscribe(&anthropic_key, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) && !this.anthropic_key.read(cx).value().trim().is_empty() {
                    this.anthropic_clear_key = false;
                    cx.notify();
                }
            }),
            cx.subscribe(&openai_key, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) && !this.openai_key.read(cx).value().trim().is_empty() {
                    this.openai_clear_key = false;
                    cx.notify();
                }
            }),
        ];

        let mut dialog = SettingsDialog {
            win,
            tab_title,
            limit,
            provider,
            env_notice,
            cli_path,
            cli_model,
            cli_detected,
            anthropic_key,
            anthropic_model,
            anthropic_url,
            openai_url,
            openai_model,
            openai_key,
            ollama_url,
            ollama_model,
            anthropic_vault: VaultKeyState::Idle,
            openai_vault: VaultKeyState::Idle,
            anthropic_clear_key: false,
            openai_clear_key: false,
            probe: Probe::Idle,
            error: None,
            saving: false,
            save_queued: false,
            _probe: Task::ready(()),
            _save: Task::ready(()),
            _vault: Vec::new(),
            _subs: subs,
        };
        if let Some(p) = provider.as_provider()
            && p.uses_api_key()
        {
            dialog.ensure_vault(p, window, cx);
        }
        dialog
    }

    fn refresh_cli_detection(&mut self, cx: &App) {
        let raw = self.cli_path.read(cx).value().to_string();
        let custom = (!raw.trim().is_empty()).then_some(raw.as_str());
        self.cli_detected = detect_claude_cli(custom);
    }

    fn cancel_probe(&mut self) {
        if let Probe::Running(cancel) = &self.probe {
            cancel.cancel();
        }
        self.probe = Probe::Idle;
        self._probe = Task::ready(());
    }

    fn vault_state_mut(&mut self, provider: Provider) -> Option<&mut VaultKeyState> {
        match provider {
            Provider::Anthropic => Some(&mut self.anthropic_vault),
            Provider::OpenAi => Some(&mut self.openai_vault),
            Provider::ClaudeCli | Provider::Ollama => None,
        }
    }

    fn vault_state(&self, provider: Provider) -> &VaultKeyState {
        match provider {
            Provider::Anthropic => &self.anthropic_vault,
            Provider::OpenAi => &self.openai_vault,
            Provider::ClaudeCli | Provider::Ollama => &VaultKeyState::Idle,
        }
    }

    fn ensure_vault(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        if !provider.uses_api_key() {
            return;
        }
        if !matches!(self.vault_state(provider), VaultKeyState::Idle) {
            return;
        }
        if let Some(runtime) = cx.try_global::<AiRuntime>()
            && runtime.vault_checked.contains(&provider)
        {
            let next = match runtime.vault_keys.get(&provider) {
                Some(k) => VaultKeyState::Found(k.clone()),
                None => VaultKeyState::Missing,
            };
            if let Some(slot) = self.vault_state_mut(provider) {
                *slot = next;
            }
            return;
        }
        if let Some(slot) = self.vault_state_mut(provider) {
            *slot = VaultKeyState::Loading;
        }
        let read = read_ai_secret(provider, cx);
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = read.await;
            _ = this.update_in(cx, |d, window, cx| {
                let next = match &res {
                    Ok(Some(k)) => VaultKeyState::Found(k.clone()),
                    Ok(None) => VaultKeyState::Missing,
                    Err(e) => VaultKeyState::Failed(e.clone()),
                };
                if let Some(slot) = d.vault_state_mut(provider) {
                    *slot = next;
                }
                if let Ok(found) = &res
                    && let Some(rt) = cx.try_global::<AiRuntime>().cloned()
                {
                    let mut rt = rt;
                    rt.record_vault_key(provider, found.clone());
                    cx.set_global(rt);
                }
                if std::mem::take(&mut d.save_queued) {
                    d.save(window, cx);
                }
                cx.notify();
            });
        });
        self._vault.push(task);
    }

    fn current_settings(&self, cx: &App) -> AiSettings {
        let val = |e: &Entity<InputState>| e.read(cx).value().trim().to_string();
        match self.provider {
            ProviderChoice::Off => AiSettings { provider: ProviderChoice::Off, ..Default::default() },
            ProviderChoice::ClaudeCli => AiSettings {
                provider: ProviderChoice::ClaudeCli,
                model: val(&self.cli_model),
                url: String::new(),
                cli_path: val(&self.cli_path),
            },
            ProviderChoice::Anthropic => AiSettings {
                provider: ProviderChoice::Anthropic,
                model: val(&self.anthropic_model),
                url: val(&self.anthropic_url),
                cli_path: String::new(),
            },
            ProviderChoice::OpenAi => AiSettings {
                provider: ProviderChoice::OpenAi,
                model: val(&self.openai_model),
                url: val(&self.openai_url),
                cli_path: String::new(),
            },
            ProviderChoice::Ollama => AiSettings {
                provider: ProviderChoice::Ollama,
                model: val(&self.ollama_model),
                url: val(&self.ollama_url),
                cli_path: String::new(),
            },
        }
    }

    fn typed_key(&self, provider: Provider, cx: &App) -> Option<String> {
        let entity = match provider {
            Provider::Anthropic => &self.anthropic_key,
            Provider::OpenAi => &self.openai_key,
            Provider::ClaudeCli | Provider::Ollama => return None,
        };
        let v = entity.read(cx).value().trim().to_string();
        (!v.is_empty()).then_some(v)
    }

    fn clear_key_flag(&self, provider: Provider) -> bool {
        match provider {
            Provider::Anthropic => self.anthropic_clear_key,
            Provider::OpenAi => self.openai_clear_key,
            Provider::ClaudeCli | Provider::Ollama => false,
        }
    }

    /// Monta um `Config` para validação / botão "Testar" sem gravar nada em disco ou cofre.
    fn build_draft_config(&self, cx: &App) -> Result<Option<Config>, String> {
        let settings = self.current_settings(cx);
        let Some(provider) = settings.provider.as_provider() else {
            return Ok(None);
        };
        validate_draft_fields(&settings)?;
        let key = if provider.uses_api_key() {
            if let Some(typed) = self.typed_key(provider, cx) {
                Some(typed)
            } else if self.clear_key_flag(provider) {
                None
            } else {
                match self.vault_state(provider) {
                    VaultKeyState::Found(k) => Some(k.clone()),
                    VaultKeyState::Loading => return Err("Consultando o cofre do sistema; tente em instantes.".into()),
                    VaultKeyState::Missing | VaultKeyState::Idle | VaultKeyState::Failed(_) => None,
                }
            }
        } else {
            None
        };
        if provider == Provider::Anthropic && key.is_none() && env_anthropic_key().is_none() {
            return Err("Informe a chave de API da Anthropic.".into());
        }
        Config::from_settings(&settings, key, |k| std::env::var(k).ok()).map_err(|e| e.to_string())
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        if matches!(self.probe, Probe::Running(_)) {
            self.cancel_probe();
            cx.notify();
            return;
        }
        self.error = None;
        let cfg = match self.build_draft_config(cx) {
            Ok(Some(c)) => c,
            Ok(None) => return,
            Err(msg) => {
                self.probe = Probe::Failed(msg);
                cx.notify();
                return;
            }
        };
        let cancel = Arc::new(Cancel::new());
        let cancel_bg = cancel.clone();
        self.probe = Probe::Running(cancel);
        let started = Instant::now();
        let work = cx.background_spawn(async move {
            let prompt = Prompt {
                system: "Teste de conexão do my-gui. Responda em uma única linha curta.".into(),
                user: "Responda apenas: OK".into(),
            };
            stream(&cfg, &prompt, &cancel_bg, |_| {})
        });
        self._probe = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |d, cx| {
                if !matches!(d.probe, Probe::Running(_)) {
                    return;
                }
                d.probe = match r {
                    Ok(reply) => {
                        let ms = started.elapsed().as_millis().max(1);
                        let snippet: String =
                            reply.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(48).collect();
                        if snippet.is_empty() {
                            Probe::Ok(format!("Respondendo ({ms} ms)"))
                        } else {
                            Probe::Ok(format!("Respondendo ({ms} ms): “{snippet}”"))
                        }
                    }
                    Err(AiError::Cancelled) => Probe::Idle,
                    Err(e) => Probe::Failed(e.to_string()),
                };
                cx.notify();
            });
        });
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.error = None;
        let settings = self.current_settings(cx);
        if let Err(msg) = validate_draft_fields(&settings) {
            self.error = Some(msg.into());
            cx.notify();
            return;
        }
        let Some(state_path) = state_file::path() else {
            self.error = Some("Não achei a pasta pessoal (HOME) para gravar as configurações.".into());
            cx.notify();
            return;
        };

        let key_action = if let Some(provider) = settings.provider.as_provider().filter(|p| p.uses_api_key()) {
            let typed = self.typed_key(provider, cx);
            let clear = self.clear_key_flag(provider);
            if typed.is_none() && !clear && matches!(self.vault_state(provider), VaultKeyState::Loading) {
                self.save_queued = true;
                return;
            }
            if let Some(k) = typed {
                KeyAction::Write(k)
            } else if clear {
                if provider == Provider::Anthropic && env_anthropic_key().is_none() {
                    self.error = Some("A Anthropic precisa de uma chave de API (ou escolha outro provedor).".into());
                    cx.notify();
                    return;
                }
                KeyAction::Delete
            } else {
                match self.vault_state(provider) {
                    VaultKeyState::Found(k) => KeyAction::Keep(Some(k.clone())),
                    VaultKeyState::Missing | VaultKeyState::Idle | VaultKeyState::Loading => {
                        if provider == Provider::Anthropic && env_anthropic_key().is_none() {
                            self.error =
                                Some("Informe a chave de API da Anthropic (vai só para o cofre do sistema).".into());
                            cx.notify();
                            return;
                        }
                        KeyAction::Keep(None)
                    }
                    VaultKeyState::Failed(e) => {
                        if provider == Provider::Anthropic && env_anthropic_key().is_none() {
                            self.error = Some(
                                format!(
                                    "Cofre do sistema indisponível ({e}). Digite a chave ou configure uma variável de ambiente."
                                )
                                .into(),
                            );
                            cx.notify();
                            return;
                        }
                        KeyAction::Keep(None)
                    }
                }
            }
        } else {
            KeyAction::Keep(None)
        };

        self.cancel_probe();
        self.saving = true;
        let vault_op = match (settings.provider.as_provider(), &key_action) {
            (Some(p), KeyAction::Write(k)) if p.uses_api_key() => Some(EitherVault::Write(write_ai_secret(p, k, cx))),
            (Some(p), KeyAction::Delete) if p.uses_api_key() => Some(EitherVault::Delete(delete_ai_secret(p, cx))),
            _ => None,
        };
        self._save = cx.spawn_in(window, async move |this, cx| {
            let vault_res = match vault_op {
                Some(EitherVault::Write(f)) => f.await,
                Some(EitherVault::Delete(f)) => f.await,
                None => Ok(()),
            };
            _ = this
                .update_in(cx, |d, window, cx| d.finish_save(state_path, settings, key_action, vault_res, window, cx));
        });
        cx.notify();
    }

    fn finish_save(
        &mut self,
        state_path: PathBuf,
        settings: AiSettings,
        key_action: KeyAction,
        vault_res: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saving = false;
        if let Err(e) = vault_res {
            self.error = Some(
                format!(
                    "Cofre do sistema indisponível ({e}). A chave não foi gravada (nunca vai para texto puro em state.json)."
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if let Err(e) = state_file::set_section(&state_path, "ai", settings.to_json()) {
            self.error = Some(format!("Não deu para gravar {}: {e}", state_path.display()).into());
            cx.notify();
            return;
        }

        let limit = self.limit;
        let mut rt = cx.try_global::<AiRuntime>().cloned().unwrap_or_default();
        let prev_provider = rt.ui.as_ref().map(|u| u.provider);
        if let Some(p) = settings.provider.as_provider().filter(|p| p.uses_api_key()) {
            match key_action {
                KeyAction::Write(k) => rt.record_vault_key(p, Some(k)),
                KeyAction::Delete => rt.record_vault_key(p, None),
                KeyAction::Keep(k) => {
                    if k.is_some() || matches!(self.vault_state(p), VaultKeyState::Missing) {
                        rt.record_vault_key(p, k);
                    }
                }
            }
        }
        let clear_active = settings.provider == ProviderChoice::Off || prev_provider != Some(settings.provider);
        rt.ui = Some(settings);
        rt.ui_session_override = true;
        cx.set_global(rt);

        _ = self.win.update(cx, |w, cx| {
            w.choose_limit(limit, cx);
            w.refresh_ai_tabs(clear_active, cx);
        });
        window.close_dialog(cx);
    }

    fn render_vault_row(
        &self,
        provider: Provider,
        key_input: &Entity<InputState>,
        clear_flag: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.vault_state(provider);
        let hint = match state {
            VaultKeyState::Loading => Some((p.mut_, "Consultando o cofre do sistema…".to_string())),
            VaultKeyState::Found(_) if clear_flag => {
                Some((p.warn, "A chave do cofre será removida ao salvar.".to_string()))
            }
            VaultKeyState::Found(_) => {
                Some((p.ok, "🔒 Chave guardada no cofre do sistema (em branco mantém a atual).".to_string()))
            }
            VaultKeyState::Failed(e) => Some((p.warn, format!("Cofre indisponível ({e})."))),
            VaultKeyState::Idle | VaultKeyState::Missing => None,
        };
        let clear_btn = matches!(state, VaultKeyState::Found(_)).then(|| {
            let label = if clear_flag { "Manter chave" } else { "Remover chave" };
            button(("settings-ai-clear-key", provider as usize), p)
                .py(px(2.))
                .px(px(8.))
                .text_size(px(12.))
                .on_click(cx.listener(move |d, _, _, cx| {
                    match provider {
                        Provider::Anthropic => d.anthropic_clear_key = !d.anthropic_clear_key,
                        Provider::OpenAi => d.openai_clear_key = !d.openai_clear_key,
                        _ => {}
                    }
                    cx.notify();
                }))
                .child(label)
        });
        let field_label = if provider == Provider::Anthropic { "Chave de API" } else { "Chave de API (opcional)" };
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(row(field_label, p, Input::new(key_input).mask_toggle()))
            .when(hint.is_some() || clear_btn.is_some(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .children(hint.map(|(c, t)| div().flex_1().min_w_0().text_size(px(12.)).text_color(c).child(t)))
                        .children(clear_btn),
                )
            })
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.mut_)
                    .child("Salva apenas no cofre do sistema (Secret Service / Keychain / Credential Manager), nunca em state.json."),
            )
            .into_any_element()
    }
}

enum EitherVault<F1, F2> {
    Write(F1),
    Delete(F2),
}

fn env_anthropic_key() -> Option<String> {
    ["MYGUI_AI_KEY", "ANTHROPIC_API_KEY"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
}

fn validate_http_fields(url: &str, model: &str, missing_url: &str, missing_model: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err(missing_url.into());
    }
    if !allowed_url(url) {
        return Err(format!("URL recusada: {url} (só https://, ou http:// para localhost)."));
    }
    if model.is_empty() {
        return Err(missing_model.into());
    }
    Ok(())
}

fn validate_draft_fields(settings: &AiSettings) -> Result<(), String> {
    match settings.provider {
        ProviderChoice::Off => Ok(()),
        ProviderChoice::ClaudeCli => {
            if !settings.cli_path.is_empty() && detect_claude_cli(Some(&settings.cli_path)).is_none() {
                return Err(format!("Executável do Claude CLI não encontrado em “{}”.", settings.cli_path));
            }
            Ok(())
        }
        ProviderChoice::Anthropic => validate_http_fields(
            &settings.url,
            &settings.model,
            "Informe a URL da API da Anthropic.",
            "Informe o modelo da Anthropic.",
        ),
        ProviderChoice::OpenAi => validate_http_fields(
            &settings.url,
            &settings.model,
            "Informe a URL do endpoint compatível.",
            "Informe o modelo.",
        ),
        ProviderChoice::Ollama => validate_http_fields(
            &settings.url,
            &settings.model,
            "Informe a URL do Ollama.",
            "Informe o modelo do Ollama (ex.: qwen2.5-coder).",
        ),
    }
}

fn row(label: &'static str, p: &Palette, input: impl IntoElement) -> impl IntoElement {
    div().flex().flex_col().gap(px(3.)).child(div().text_size(px(12.5)).text_color(p.mut_).child(label)).child(input)
}

impl Render for SettingsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        let limit_items: Vec<(usize, String)> = LIMITS.iter().map(|&n| (n, limit_label(n))).collect();
        let dialog_entity = cx.entity();
        let limit_picker = segmented("settings-limit", &limit_items, self.limit, &p, move |n, _, cx| {
            dialog_entity.update(cx, |d, cx| {
                d.limit = n;
                cx.notify();
            });
        });

        let (dialog_for_provider, current_provider) = (cx.entity(), self.provider);
        let provider_menu = MenuTrigger::new(select_box("settings-ai-provider", current_provider.label(), &p))
            .dropdown_menu(move |menu, _, _| {
                ProviderChoice::ALL.into_iter().fold(menu, |menu, choice| {
                    let d = dialog_for_provider.clone();
                    menu.item(PopupMenuItem::new(choice.label()).checked(choice == current_provider).on_click(
                        move |_, window: &mut Window, cx: &mut App| {
                            d.update(cx, |this, cx| {
                                this.provider = choice;
                                this.error = None;
                                this.cancel_probe();
                                if choice == ProviderChoice::ClaudeCli {
                                    this.refresh_cli_detection(cx);
                                }
                                if let Some(prov) = choice.as_provider()
                                    && prov.uses_api_key()
                                {
                                    this.ensure_vault(prov, window, cx);
                                }
                                cx.notify();
                            });
                        },
                    ))
                })
            });

        let provider_fields: AnyElement = match self.provider {
            ProviderChoice::Off => div()
                .text_size(px(12.5))
                .text_color(p.mut_)
                .child("Desligado por padrão: nenhum processo, rede ou memória usados pelo assistente.")
                .into_any_element(),
            ProviderChoice::ClaudeCli => {
                let custom_entered = !self.cli_path.read(cx).value().trim().is_empty();
                let (det_color, det_text) = match &self.cli_detected {
                    Some(path) => (p.ok, format!("✓ Detectado em {}", path.display())),
                    None if custom_entered => {
                        (p.err, "✗ Executável não encontrado ou sem permissão no caminho informado.".into())
                    }
                    None => (p.warn, "⚠ “claude” não encontrado no PATH nem em ~/.local/bin/claude.".into()),
                };
                let current_model = self.cli_model.read(cx).value().trim().to_string();
                let preset_chip =
                    |id: &'static str, label: &'static str, value: &'static str, cx: &mut Context<Self>| {
                        let active = current_model == value;
                        button(id, &p)
                            .py(px(2.))
                            .px(px(8.))
                            .text_size(px(12.))
                            .when(active, |b| b.border_color(p.acc).text_color(p.acc))
                            .on_click(cx.listener(move |d, _, window, cx| {
                                d.cli_model.update(cx, |m, cx| m.set_value(value, window, cx));
                                cx.notify();
                            }))
                            .child(label)
                    };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().text_size(px(12.5)).text_color(det_color).child(det_text))
                    .child(row("Caminho do CLI (opcional)", &p, Input::new(&self.cli_path)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(row("Modelo (opcional)", &p, Input::new(&self.cli_model)))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().text_size(px(12.)).text_color(p.mut_).child("Atalhos:"))
                                    .child(preset_chip("cli-model-default", "padrão", "", cx))
                                    .child(preset_chip("cli-model-sonnet", "sonnet", "sonnet", cx))
                                    .child(preset_chip("cli-model-opus", "opus", "opus", cx)),
                            ),
                    )
                    .child(div().text_size(px(12.)).text_color(p.mut_).child(
                        "Usa a conta autenticada do Claude Code CLI, sem API Key. Prompt via stdin, --tools \"\" e sem histórico de sessão.",
                    ))
                    .into_any_element()
            }
            ProviderChoice::Anthropic => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(self.render_vault_row(
                    Provider::Anthropic,
                    &self.anthropic_key,
                    self.anthropic_clear_key,
                    &p,
                    cx,
                ))
                .child(row("Modelo", &p, Input::new(&self.anthropic_model)))
                .child(row("URL da API", &p, Input::new(&self.anthropic_url)))
                .into_any_element(),
            ProviderChoice::OpenAi => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(row("URL do endpoint (/v1/chat/completions)", &p, Input::new(&self.openai_url)))
                .child(row("Modelo", &p, Input::new(&self.openai_model)))
                .child(self.render_vault_row(Provider::OpenAi, &self.openai_key, self.openai_clear_key, &p, cx))
                .into_any_element(),
            ProviderChoice::Ollama => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(row("URL do Ollama", &p, Input::new(&self.ollama_url)))
                .child(row("Modelo", &p, Input::new(&self.ollama_model)))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.mut_)
                        .child("Executa localmente pelo Ollama: nada sai da máquina e não usa chave."),
                )
                .into_any_element(),
        };

        let probe_row =
            (self.provider != ProviderChoice::Off).then(|| {
                let running = matches!(self.probe, Probe::Running(_));
                let status = match &self.probe {
                    Probe::Idle => None,
                    Probe::Running(_) => Some((p.mut_, "Testando conexão…".to_string())),
                    Probe::Ok(msg) => Some((p.ok, format!("✓ {msg}"))),
                    Probe::Failed(err) => Some((p.err, format!("✗ {err}"))),
                };
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        button("settings-ai-test", &p)
                            .child(if running { "Cancelar teste" } else { "Testar" })
                            .on_click(cx.listener(|this, _, _, cx| this.test(cx))),
                    )
                    .children(status.map(|(color, text)| {
                        div().flex_1().min_w_0().text_size(px(12.5)).text_color(color).child(text)
                    }))
            });

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(p.fg).child("Resultados"))
                    .child(row("Linhas máx. por resultado", &p, limit_picker))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.mut_)
                            .child(format!("Vale para a aba ativa (“{}”) e fica salvo na sessão.", self.tab_title)),
                    ),
            )
            .child(div().h(px(1.)).bg(p.line))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(p.fg).child("✨ Assistente de IA"))
                    .children(self.env_notice.clone().map(|n| div().text_size(px(12.)).text_color(p.warn).child(n)))
                    .child(row("Provedor", &p, provider_menu))
                    .child(provider_fields)
                    .children(probe_row)
                    .child(
                        div()
                            .px(px(10.))
                            .py(px(8.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .bg(p.bg2)
                            .border_l_4()
                            .border_color(p.acc)
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(12.))
                                    .text_color(p.fg)
                                    .child("🔒 Privacidade e escopo"),
                            )
                            .children(
                                AI_PRIVACY_BULLETS
                                    .iter()
                                    .map(|line| div().text_size(px(12.)).text_color(p.mut_).child(*line)),
                            ),
                    ),
            )
            .children(self.error.clone().map(|e| div().text_size(px(13.)).text_color(p.err).child(e)))
    }
}

impl MainWindow {
    /// Abre o modal de Configurações (botão ⚙ no cabeçalho).
    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let win = cx.entity().downgrade();
        let tab = self.active_tab().read(cx);
        let (tab_title, limit) = (tab.title.clone(), tab.limit);
        let form = cx.new(|cx| SettingsDialog::new(win, tab_title, limit, window, cx));
        let max_body_h = (f32::from(window.viewport_size().height) - 180.).clamp(200., 540.);
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (save, enter, cancel_probe, close_probe) = (form.clone(), form.clone(), form.clone(), form.clone());
            dialog
                .title("Configurações")
                .w(px(560.))
                .on_ok(move |_, window, cx| {
                    enter.update(cx, |f, cx| f.save(window, cx));
                    false
                })
                .on_close(move |_, _, cx| {
                    close_probe.update(cx, |f, _| f.cancel_probe());
                })
                .child(div().id("settings-scroll").max_h(px(max_body_h)).overflow_y_scroll().child(form.clone()))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("settings-cancel", &p).child("Cancelar").on_click(move |_, window, cx| {
                            cancel_probe.update(cx, |f, _| f.cancel_probe());
                            window.close_dialog(cx);
                        }))
                        .child(
                            primary("settings-save", &p)
                                .child("Salvar")
                                .on_click(move |_, window, cx| save.update(cx, |f, cx| f.save(window, cx))),
                        ),
                )
        });
    }

    /// Atualiza as abas abertas após alterar o Assistente de IA nas Configurações.
    pub(super) fn refresh_ai_tabs(&mut self, clear_active: bool, cx: &mut Context<Self>) {
        for tab in self.tabs().to_vec() {
            tab.update(cx, |t, cx| {
                if clear_active {
                    t.cancel_ai(cx);
                } else {
                    cx.notify();
                }
            });
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vars<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn runtime_aplica_ui_session_override_e_desliga_imediatamente() {
        let mut rt = AiRuntime::from_doc(&json!({}));
        // Sem UI: env liga
        assert!(rt.is_enabled_with(vars(&[("MYGUI_AI_PROVIDER", "ollama"), ("MYGUI_AI_MODEL", "m")])));
        // Mesmo com MYGUI_AI_PROVIDER no shell, salvar Off na sessão atual desliga na hora
        rt.ui = Some(AiSettings { provider: ProviderChoice::Off, ..Default::default() });
        rt.ui_session_override = true;
        assert!(!rt.is_enabled_with(vars(&[("MYGUI_AI_PROVIDER", "ollama"), ("MYGUI_AI_MODEL", "m")])));
        assert_eq!(rt.resolve_config_with(vars(&[("MYGUI_AI_PROVIDER", "ollama"), ("MYGUI_AI_MODEL", "m")])), Ok(None));
    }

    #[test]
    fn runtime_solicita_cofre_apenas_quando_provedor_usa_chave() {
        let rt_cli = AiRuntime::from_doc(&json!({ "ai": { "provider": "claude-cli" } }));
        assert_eq!(rt_cli.vault_lookup_needed_with(vars(&[])), None);

        let mut rt_ant = AiRuntime::from_doc(&json!({ "ai": { "provider": "anthropic" } }));
        assert!(rt_ant.is_enabled_with(vars(&[])));
        assert_eq!(rt_ant.vault_lookup_needed_with(vars(&[])), Some(Provider::Anthropic));
        rt_ant.record_vault_key(Provider::Anthropic, Some("sk-vault".into()));
        assert_eq!(rt_ant.vault_lookup_needed_with(vars(&[])), None);
        let cfg = rt_ant.resolve_config_with(vars(&[])).unwrap().unwrap();
        assert_eq!(cfg.key(), Some("sk-vault"));
    }

    #[test]
    fn validate_draft_fields_valida_urls_e_campos_obrigatorios() {
        let bad_url = AiSettings {
            provider: ProviderChoice::OpenAi,
            url: "http://remoto.com/v1".into(),
            model: "gpt".into(),
            cli_path: String::new(),
        };
        assert!(validate_draft_fields(&bad_url).is_err());

        let missing_model = AiSettings {
            provider: ProviderChoice::Ollama,
            url: OLLAMA_URL.into(),
            model: String::new(),
            cli_path: String::new(),
        };
        assert!(validate_draft_fields(&missing_model).is_err());

        let good_cli = AiSettings { provider: ProviderChoice::ClaudeCli, ..Default::default() };
        assert!(validate_draft_fields(&good_cli).is_ok());
    }
}
