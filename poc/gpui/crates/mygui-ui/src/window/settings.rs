//! Popup de Configurações (botão ⚙ no cabeçalho, #209):
//! - "Linhas máx. por resultado" da aba ativa (migrado do dropdown anterior);
//! - "✨ Assistente de IA" (#40): Desligado, CLIs locais (Claude, Gemini, OpenAI/Codex, Grok),
//!   Anthropic (API Key), Gemini (API Key), OpenAI compatível e Ollama (local), com botão
//!   "Testar", aviso de privacidade e armazenamento exclusivo de chaves no cofre do sistema (#22);
//! - "Claude (MCP)" (#41): conectar ao Claude Code e ver a atividade do MCP (em `settings_mcp.rs`).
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
    ANTHROPIC_MODEL, ANTHROPIC_URL, AiError, AiSettings, Cancel, Config, ConfigError, GEMINI_MODEL, GEMINI_URL,
    OLLAMA_URL, Prompt, Provider, ProviderChoice, allowed_url, detect_cli, stream,
};
use mygui_db::{ai_grant, state_file};
use serde_json::Value;

use super::MainWindow;
use super::settings_mcp::McpPart;
use super::vault::{delete_ai_secret, read_ai_secret, write_ai_secret};
use crate::connection::{LIMITS, limit_label};
use crate::editor::{ACCEPT_WITH_TAB, AUTO_ALIAS, AliasStyle, HIGH_CONTRAST, Preferences};
use crate::tab::{AskSession, tirar_permissao};
use crate::theme::{Palette, set_editor_contrast};
use crate::widgets::{MenuTrigger, button, primary, segmented, select_box};

pub(super) const CONNECTION_NEW_TAB: &str = "connectionNewTab";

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

struct CliFields {
    path: Entity<InputState>,
    model: Entity<InputState>,
    detected: Option<PathBuf>,
}

struct VaultSlot {
    key: Entity<InputState>,
    state: VaultKeyState,
    clear_key: bool,
}

struct HttpFields {
    url: Entity<InputState>,
    model: Entity<InputState>,
}

struct CliSpec {
    provider: Provider,
    bin: &'static str,
    model_hint: &'static str,
    /// Atalhos de modelo; o Grok só tem o padrão, porque não se sabe a lista de modelos dele.
    presets: &'static [(&'static str, &'static str)],
    note: &'static str,
}

const CLI_SPECS: [CliSpec; 4] = [
    CliSpec {
        provider: Provider::ClaudeCli,
        bin: "claude",
        model_hint: "padrão do CLI (ou ex.: sonnet, opus)",
        presets: &[("padrão", ""), ("sonnet", "sonnet"), ("opus", "opus")],
        note: "Usa a conta autenticada do Claude Code CLI, sem API Key. Prompt via stdin, --tools \"\" e sem histórico de sessão.",
    },
    CliSpec {
        provider: Provider::GeminiCli,
        bin: "gemini",
        model_hint: "padrão do CLI (ou ex.: flash, pro)",
        presets: &[("padrão", ""), ("flash", "flash"), ("pro", "pro")],
        note: "Usa a conta autenticada do Gemini CLI, sem API Key no app. Prompt via stdin em streaming (--output-format stream-json).",
    },
    CliSpec {
        provider: Provider::CodexCli,
        bin: "codex",
        model_hint: "padrão do CLI (ou ex.: gpt-5-codex, o4-mini)",
        presets: &[("padrão", ""), ("gpt-5-codex", "gpt-5-codex"), ("o4-mini", "o4-mini")],
        note: "Usa a conta autenticada do Codex CLI (OpenAI), sem API Key no app. Prompt via stdin com --sandbox read-only e --ephemeral.",
    },
    CliSpec {
        provider: Provider::GrokCli,
        bin: "grok",
        model_hint: "padrão do CLI (opcional; o mesmo nome que vai em grok -m)",
        presets: &[("padrão", "")],
        note: "Usa a conta autenticada do Grok Build, sem API Key no app. O prompt vai num arquivo temporário privado (--prompt-file) e a resposta chega como texto puro.",
    },
];

/// Aviso fixo com o Grok escolhido: as conversas dele ficam em disco e os MCP configurados podem entrar.
const AVISO_GROK: &str =
    "O Grok guarda as conversas no disco e pode carregar os servidores MCP que você configurou nele.";

fn cli_spec(provider: Provider) -> Option<&'static CliSpec> {
    CLI_SPECS.iter().find(|s| s.provider == provider)
}

const AI_PRIVACY_BULLETS: [&str; 5] = [
    "• Corrigir com IA envia o SQL, o erro do servidor e os nomes e tipos das colunas das tabelas citadas.",
    "• Analisar com IA (Ctrl+E) usa Claude local sem ferramentas, provedores por API ou Ollama. Envia o SQL original, estimativas e diagnósticos do plano aberto, códigos de aviso, colunas, tipos e índices.",
    "• A análise lê apenas metadados do catálogo. Nenhum resultado de tabela ou credencial da conexão é enviado.",
    "• Perguntar ao resultado envia até 200 linhas já carregadas na grade (32 KB), só com permissão desta conexão e nunca de Produção.",
    "• Você pode revisar as sugestões no editor antes de executá-las.",
];

/// Uma conexão com permissão para "Perguntar ao resultado": `alias` se é salva (no `state.json`), ou
/// `None` se vale só nesta sessão. O dono é `usuário@host:porta`, com ` via <ssh_host>` se há túnel SSH.
#[derive(Clone)]
struct PermissaoLinha {
    alias: Option<String>,
    owner: String,
}

/// As permissões listadas: as salvas no `state.json` (`ai.result_grants`) e as desta sessão.
fn permissoes_salvas(cx: &App) -> Vec<PermissaoLinha> {
    let salvas = state_file::path().map(|p| ai_grant::grants(&state_file::load(&p))).unwrap_or_default();
    let mut linhas: Vec<PermissaoLinha> =
        salvas.into_iter().map(|g| PermissaoLinha { alias: Some(g.alias), owner: g.owner }).collect();
    let mut sessao: Vec<String> =
        cx.try_global::<AskSession>().map(|s| s.0.iter().cloned().collect()).unwrap_or_default();
    sessao.sort();
    linhas.extend(sessao.into_iter().map(|owner| PermissaoLinha { alias: None, owner }));
    linhas
}

pub struct SettingsDialog {
    win: WeakEntity<MainWindow>,
    tab_title: SharedString,
    limit: usize,
    provider: ProviderChoice,
    env_notice: Option<SharedString>,
    cli_fields: HashMap<Provider, CliFields>,
    http_fields: HashMap<Provider, HttpFields>,
    vault_slots: HashMap<Provider, VaultSlot>,
    probe: Probe,
    error: Option<SharedString>,
    connection_error: Option<SharedString>,
    editor_error: Option<SharedString>,
    /// Parte "Claude (MCP)" (#41), em `settings_mcp.rs`.
    pub(super) mcp: McpPart,
    /// "Perguntar ao resultado" (#40): as conexões com permissão, com "Remover".
    permissoes: Vec<PermissaoLinha>,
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
        self.mcp.stop();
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
        let env_provider = env_var("MYGUI_AI_PROVIDER");
        let env_has_anthropic = env_var("ANTHROPIC_API_KEY").is_some() || env_var("MYGUI_AI_KEY").is_some();
        let env_has_gemini = env_var("GEMINI_API_KEY").is_some() || env_var("GOOGLE_API_KEY").is_some();

        let env_notice = if !runtime.ui_session_override && env_provider.is_some() {
            Some(SharedString::from(
                "Variável MYGUI_AI_PROVIDER ativa no ambiente; salvar aqui passa a usar a configuração da janela.",
            ))
        } else if runtime.ui.is_none() && (env_has_anthropic || env_has_gemini) {
            let var_name = if env_has_anthropic { "ANTHROPIC_API_KEY" } else { "GEMINI_API_KEY" };
            Some(SharedString::from(format!(
                "Ativo no momento por chave de ambiente ({var_name}). Salvar aqui passa a controlar pela interface."
            )))
        } else {
            None
        };

        let initial_ui = if !runtime.ui_session_override && env_provider.is_some() {
            env_cfg.as_ref().map(|c| AiSettings {
                provider: ProviderChoice::from_provider(c.provider),
                model: c.model.clone(),
                url: c.url.clone(),
                cli_path: if env_var("MYGUI_AI_CLI").is_some() { c.cli_path.clone() } else { String::new() },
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

        let mut subs = Vec::new();
        let mut cli_fields = HashMap::new();
        for spec in CLI_SPECS {
            let choice = ProviderChoice::from_provider(spec.provider);
            let path_val = initial_for(choice).map(|s| s.cli_path.as_str()).unwrap_or("");
            let model_val = initial_for(choice).map(|s| s.model.as_str()).unwrap_or("");
            let path_hint = format!("automático (PATH ou ~/.local/bin/{})", spec.bin);
            let path_input = field(window, cx, path_val, &path_hint);
            let model_input = field(window, cx, model_val, spec.model_hint);
            let detected = detect_cli(spec.bin, Some(path_val).filter(|s| !s.trim().is_empty()));
            let prov = spec.provider;
            subs.push(cx.subscribe(&path_input, move |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    this.refresh_cli_detection(prov, cx);
                    cx.notify();
                }
            }));
            cli_fields.insert(spec.provider, CliFields { path: path_input, model: model_input, detected });
        }

        let mut http_fields = HashMap::new();
        let http_defaults: [(Provider, &str, &str, &str, &str); 4] = [
            (Provider::Anthropic, ANTHROPIC_URL, ANTHROPIC_MODEL, ANTHROPIC_URL, ANTHROPIC_MODEL),
            (Provider::Gemini, GEMINI_URL, GEMINI_MODEL, GEMINI_URL, GEMINI_MODEL),
            (Provider::OpenAi, "", "", "https://api.openai.com/v1/chat/completions", "ex.: gpt-4o-mini"),
            (Provider::Ollama, OLLAMA_URL, "", OLLAMA_URL, "ex.: qwen2.5-coder"),
        ];
        for (prov, def_url, def_model, url_hint, model_hint) in http_defaults {
            let choice = ProviderChoice::from_provider(prov);
            let url_val = initial_for(choice).map(|s| s.url.as_str()).filter(|s| !s.is_empty()).unwrap_or(def_url);
            let model_val =
                initial_for(choice).map(|s| s.model.as_str()).filter(|s| !s.is_empty()).unwrap_or(def_model);
            http_fields.insert(
                prov,
                HttpFields {
                    url: field(window, cx, url_val, url_hint),
                    model: field(window, cx, model_val, model_hint),
                },
            );
        }

        let mut vault_slots = HashMap::new();
        for (prov, hint) in [
            (Provider::Anthropic, "sk-ant-…"),
            (Provider::Gemini, "AIza…"),
            (Provider::OpenAi, "opcional (salva no cofre)"),
        ] {
            let key_input = secret_field(window, cx, hint);
            let key_obs = key_input.clone();
            subs.push(cx.subscribe(&key_input, move |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change)
                    && !key_obs.read(cx).value().trim().is_empty()
                    && let Some(slot) = this.vault_slots.get_mut(&prov)
                {
                    slot.clear_key = false;
                    cx.notify();
                }
            }));
            vault_slots.insert(prov, VaultSlot { key: key_input, state: VaultKeyState::Idle, clear_key: false });
        }

        let mut dialog = SettingsDialog {
            win,
            tab_title,
            limit,
            provider,
            env_notice,
            cli_fields,
            http_fields,
            vault_slots,
            probe: Probe::Idle,
            error: None,
            connection_error: None,
            editor_error: None,
            mcp: McpPart::new(),
            permissoes: permissoes_salvas(cx),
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

    fn refresh_cli_detection(&mut self, provider: Provider, cx: &App) {
        let Some(spec) = cli_spec(provider) else { return };
        let Some(fields) = self.cli_fields.get_mut(&provider) else { return };
        let raw = fields.path.read(cx).value().to_string();
        let custom = (!raw.trim().is_empty()).then_some(raw.as_str());
        fields.detected = detect_cli(spec.bin, custom);
    }

    pub(super) fn cancel_probe(&mut self) {
        if let Probe::Running(cancel) = &self.probe {
            cancel.cancel();
        }
        self.probe = Probe::Idle;
        self._probe = Task::ready(());
    }

    fn vault_state(&self, provider: Provider) -> &VaultKeyState {
        self.vault_slots.get(&provider).map_or(&VaultKeyState::Idle, |s| &s.state)
    }

    fn ensure_vault(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        if !provider.uses_api_key() || !matches!(self.vault_state(provider), VaultKeyState::Idle) {
            return;
        }
        if let Some(runtime) = cx.try_global::<AiRuntime>()
            && runtime.vault_checked.contains(&provider)
        {
            let next = match runtime.vault_keys.get(&provider) {
                Some(k) => VaultKeyState::Found(k.clone()),
                None => VaultKeyState::Missing,
            };
            if let Some(slot) = self.vault_slots.get_mut(&provider) {
                slot.state = next;
            }
            return;
        }
        if let Some(slot) = self.vault_slots.get_mut(&provider) {
            slot.state = VaultKeyState::Loading;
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
                if let Some(slot) = d.vault_slots.get_mut(&provider) {
                    slot.state = next;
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
        let Some(provider) = self.provider.as_provider() else {
            return AiSettings { provider: ProviderChoice::Off, ..Default::default() };
        };
        if provider.is_cli() {
            let Some(cli) = self.cli_fields.get(&provider) else {
                return AiSettings { provider: self.provider, ..Default::default() };
            };
            return AiSettings {
                provider: self.provider,
                model: val(&cli.model),
                url: String::new(),
                cli_path: val(&cli.path),
            };
        }
        let Some(http) = self.http_fields.get(&provider) else {
            return AiSettings { provider: self.provider, ..Default::default() };
        };
        AiSettings { provider: self.provider, model: val(&http.model), url: val(&http.url), cli_path: String::new() }
    }

    fn typed_key(&self, provider: Provider, cx: &App) -> Option<String> {
        let slot = self.vault_slots.get(&provider)?;
        let v = slot.key.read(cx).value().trim().to_string();
        (!v.is_empty()).then_some(v)
    }

    fn clear_key_flag(&self, provider: Provider) -> bool {
        self.vault_slots.get(&provider).is_some_and(|s| s.clear_key)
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
        if let Some(err) = missing_required_key_error(provider, key.is_some()) {
            return Err(err);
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
                if let Some(err) = missing_required_key_error(provider, false) {
                    self.error = Some(err.into());
                    cx.notify();
                    return;
                }
                KeyAction::Delete
            } else {
                match self.vault_state(provider) {
                    VaultKeyState::Found(k) => KeyAction::Keep(Some(k.clone())),
                    VaultKeyState::Missing | VaultKeyState::Idle | VaultKeyState::Loading => {
                        if let Some(err) = missing_required_key_error(provider, false) {
                            self.error = Some(err.into());
                            cx.notify();
                            return;
                        }
                        KeyAction::Keep(None)
                    }
                    VaultKeyState::Failed(e) => {
                        if missing_required_key_error(provider, false).is_some() {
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
        // mantém as permissões de "Perguntar ao resultado" (`result_grants`): salvar a configuração não as apaga
        if let Err(e) = state_file::set_ai_settings(&state_path, settings.to_json()) {
            self.error = Some(format!("Não deu para gravar {}: {e}", state_path.display()).into());
            cx.notify();
            return;
        }

        let limit = self.limit;
        let mut rt = cx.try_global::<AiRuntime>().cloned().unwrap_or_default();
        let prev_provider = rt.ui.as_ref().map(|u| u.provider);
        let plan_settings_changed =
            rt.ui.as_ref() != Some(&settings) || matches!(&key_action, KeyAction::Write(_) | KeyAction::Delete);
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
            w.refresh_ai_tabs(clear_active, plan_settings_changed, cx);
        });
        window.close_dialog(cx);
    }

    fn set_editor_preference(
        &mut self,
        key: &str,
        value: impl Into<Value>,
        update: impl FnOnce(&mut Preferences),
        cx: &mut Context<Self>,
    ) {
        let result = state_file::path()
            .ok_or_else(|| "Pasta pessoal indisponível.".to_string())
            .and_then(|path| state_file::set_pref(&path, key, value.into()).map_err(|e| e.to_string()));
        if let Err(error) = result {
            self.editor_error = Some(format!("Não foi possível salvar a preferência do editor. {error}").into());
        } else {
            self.editor_error = None;
            let previous = Preferences::of(cx);
            let mut prefs = previous;
            update(&mut prefs);
            if prefs.high_contrast != previous.high_contrast {
                set_editor_contrast(prefs.high_contrast, cx);
            }
            cx.set_global(prefs);
        }
        cx.notify();
    }

    fn set_connection_new_tab(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let result = state_file::path()
            .ok_or_else(|| "Pasta pessoal indisponível.".to_string())
            .and_then(|path| state_file::set_pref_flag(&path, CONNECTION_NEW_TAB, enabled).map_err(|e| e.to_string()));
        match result {
            Ok(()) => {
                self.connection_error = None;
                _ = self.win.update(cx, |win, cx| {
                    win.connection_new_tab = enabled;
                    cx.notify();
                });
            }
            Err(error) => {
                self.connection_error =
                    Some(format!("Não foi possível salvar a preferência de conexão. {error}").into());
            }
        }
        cx.notify();
    }

    fn render_connection_preferences(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.win.upgrade().is_some_and(|win| win.read(cx).connection_new_tab);
        let settings = cx.entity();
        let picker = segmented(
            "settings-connection-new-tab",
            &[(false, "Aba atual"), (true, "Nova aba")],
            enabled,
            p,
            move |value, _, cx| {
                settings.update(cx, |this, cx| this.set_connection_new_tab(value, cx));
            },
        );
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(p.fg).child("Conexões"))
            .child(row("Ao trocar de conexão", p, div().flex().child(picker)))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(p.mut_)
                    .child("Em “Nova aba”, a aba atual mantém a conexão e o SQL. Salva ao selecionar."),
            )
            .children(self.connection_error.clone().map(|e| div().text_size(px(13.)).text_color(p.err).child(e)))
    }

    fn render_editor_preferences(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let prefs = Preferences::of(cx);
        let autocomplete = cx.entity();
        let contrast = cx.entity();
        let alias = cx.entity();
        let key_picker = segmented(
            "settings-sql-autocomplete",
            &[(false, "Enter"), (true, "Tab")],
            prefs.accept_with_tab,
            p,
            move |value, _, cx| {
                autocomplete.update(cx, |this, cx| {
                    this.set_editor_preference(ACCEPT_WITH_TAB, value, |p| p.accept_with_tab = value, cx);
                });
            },
        );
        let theme_picker = segmented(
            "settings-sql-theme",
            &[(false, "Padrão"), (true, "Alto contraste")],
            prefs.high_contrast,
            p,
            move |value, _, cx| {
                contrast.update(cx, |this, cx| {
                    this.set_editor_preference(HIGH_CONTRAST, value, |p| p.high_contrast = value, cx);
                });
            },
        );
        let alias_picker = segmented(
            "settings-sql-alias",
            &[(AliasStyle::Off, "Desligado"), (AliasStyle::WithAs, "Com AS"), (AliasStyle::WithoutAs, "Sem AS")],
            prefs.auto_alias,
            p,
            move |style, _, cx| {
                alias.update(cx, |this, cx| {
                    this.set_editor_preference(AUTO_ALIAS, style.key(), |p| p.auto_alias = style, cx);
                });
            },
        );
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(p.fg).child("Editor SQL"))
            .child(row("Aceitar sugestão do autocomplete", p, div().flex().child(key_picker)))
            .child(row("Alias automático de tabelas", p, div().flex().child(alias_picker)))
            .child(row("Tema do editor", p, div().flex().child(theme_picker)))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(p.mut_)
                    .child("As preferências do editor são salvas ao selecionar."),
            )
            .children(self.editor_error.clone().map(|e| div().text_size(px(13.)).text_color(p.err).child(e)))
    }

    fn render_cli_fields(&self, provider: Provider, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(spec) = cli_spec(provider) else { return div().into_any_element() };
        let Some(fields) = self.cli_fields.get(&provider) else { return div().into_any_element() };
        let custom_entered = !fields.path.read(cx).value().trim().is_empty();
        let (det_color, det_text) = match &fields.detected {
            Some(path) => (p.ok, format!("✓ Detectado em {}", path.display())),
            None if custom_entered => {
                (p.err, "✗ Executável não encontrado ou sem permissão no caminho informado.".into())
            }
            None => (p.warn, format!("⚠ “{}” não encontrado no PATH nem em ~/.local/bin/{}.", spec.bin, spec.bin)),
        };
        let current_model = fields.model.read(cx).value().trim().to_string();
        let model_entity = fields.model.clone();
        let chips = spec.presets.iter().copied().enumerate().map(|(i, (label, value))| {
            let active = current_model == value;
            let model_entity = model_entity.clone();
            button(("cli-model-preset", (provider as usize) * 8 + i), p)
                .py(px(2.))
                .px(px(8.))
                .text_size(px(12.))
                .when(active, |b| b.border_color(p.acc).text_color(p.acc))
                .on_click(cx.listener(move |_, _, window, cx| {
                    model_entity.update(cx, |m, cx| m.set_value(value, window, cx));
                    cx.notify();
                }))
                .child(label)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().text_size(px(12.5)).text_color(det_color).child(det_text))
            .child(row("Caminho do CLI (opcional)", p, Input::new(&fields.path)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(row("Modelo (opcional)", p, Input::new(&fields.model)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().text_size(px(12.)).text_color(p.mut_).child("Atalhos:"))
                            .children(chips),
                    ),
            )
            .child(div().text_size(px(12.)).text_color(p.mut_).child(spec.note))
            .when(provider == Provider::GrokCli, |d| {
                d.child(div().text_size(px(12.)).text_color(p.warn).child(AVISO_GROK))
            })
            .into_any_element()
    }

    fn render_vault_row(&self, provider: Provider, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(slot) = self.vault_slots.get(&provider) else { return div().into_any_element() };
        let clear_flag = slot.clear_key;
        let hint = match &slot.state {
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
        let clear_btn = matches!(slot.state, VaultKeyState::Found(_)).then(|| {
            let label = if clear_flag { "Manter chave" } else { "Remover chave" };
            button(("settings-ai-clear-key", provider as usize), p)
                .py(px(2.))
                .px(px(8.))
                .text_size(px(12.))
                .on_click(cx.listener(move |d, _, _, cx| {
                    if let Some(s) = d.vault_slots.get_mut(&provider) {
                        s.clear_key = !s.clear_key;
                    }
                    cx.notify();
                }))
                .child(label)
        });
        let field_label = if provider == Provider::OpenAi { "Chave de API (opcional)" } else { "Chave de API" };
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(row(field_label, p, Input::new(&slot.key).mask_toggle()))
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

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn env_key_for(provider: Provider) -> Option<String> {
    let vars: &[&str] = match provider {
        Provider::Anthropic => &["MYGUI_AI_KEY", "ANTHROPIC_API_KEY"],
        Provider::Gemini => &["MYGUI_AI_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY"],
        Provider::OpenAi => &["MYGUI_AI_KEY"],
        Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli | Provider::Ollama => &[],
    };
    vars.iter().find_map(|k| env_var(k))
}

fn missing_required_key_error(provider: Provider, has_explicit_key: bool) -> Option<String> {
    if has_explicit_key || env_key_for(provider).is_some() {
        return None;
    }
    match provider {
        Provider::Anthropic => Some("Informe a chave de API da Anthropic (vai só para o cofre do sistema).".into()),
        Provider::Gemini => Some("Informe a chave de API do Gemini (vai só para o cofre do sistema).".into()),
        _ => None,
    }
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
    let Some(provider) = settings.provider.as_provider() else {
        return Ok(());
    };
    if let Some(bin) = provider.cli_binary() {
        if !settings.cli_path.is_empty() && detect_cli(bin, Some(&settings.cli_path)).is_none() {
            return Err(format!("Executável ({bin}) não encontrado em “{}”.", settings.cli_path));
        }
        return Ok(());
    }
    match provider {
        Provider::Anthropic => validate_http_fields(
            &settings.url,
            &settings.model,
            "Informe a URL da API da Anthropic.",
            "Informe o modelo da Anthropic.",
        ),
        Provider::Gemini => validate_http_fields(
            &settings.url,
            &settings.model,
            "Informe a URL da API do Gemini.",
            "Informe o modelo do Gemini (ex.: gemini-2.5-flash).",
        ),
        Provider::OpenAi => validate_http_fields(
            &settings.url,
            &settings.model,
            "Informe a URL do endpoint compatível.",
            "Informe o modelo.",
        ),
        Provider::Ollama => validate_http_fields(
            &settings.url,
            &settings.model,
            "Informe a URL do Ollama.",
            "Informe o modelo do Ollama (ex.: qwen2.5-coder).",
        ),
        Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli => unreachable!(),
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
                                if let Some(prov) = choice.as_provider() {
                                    if prov.is_cli() {
                                        this.refresh_cli_detection(prov, cx);
                                    }
                                    if prov.uses_api_key() {
                                        this.ensure_vault(prov, window, cx);
                                    }
                                }
                                cx.notify();
                            });
                        },
                    ))
                })
            });

        let provider_fields: AnyElement = match self.provider.as_provider() {
            None => div()
                .text_size(px(12.5))
                .text_color(p.mut_)
                .child("Desligado por padrão: nenhum processo, rede ou memória usados pelo assistente.")
                .into_any_element(),
            Some(prov) if prov.is_cli() => self.render_cli_fields(prov, &p, cx),
            Some(prov) => {
                let http = &self.http_fields[&prov];
                match prov {
                    Provider::Anthropic | Provider::Gemini => div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(self.render_vault_row(prov, &p, cx))
                        .child(row("Modelo", &p, Input::new(&http.model)))
                        .child(row("URL da API", &p, Input::new(&http.url)))
                        .into_any_element(),
                    Provider::OpenAi => div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(row("URL do endpoint (/v1/chat/completions)", &p, Input::new(&http.url)))
                        .child(row("Modelo", &p, Input::new(&http.model)))
                        .child(self.render_vault_row(prov, &p, cx))
                        .into_any_element(),
                    Provider::Ollama => div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(row("URL do Ollama", &p, Input::new(&http.url)))
                        .child(row("Modelo", &p, Input::new(&http.model)))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(p.mut_)
                                .child("Executa localmente pelo Ollama: nada sai da máquina e não usa chave."),
                        )
                        .into_any_element(),
                    Provider::ClaudeCli | Provider::GeminiCli | Provider::CodexCli | Provider::GrokCli => {
                        unreachable!()
                    }
                }
            }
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
            .child(self.render_connection_preferences(&p, cx))
            .child(div().h(px(1.)).bg(p.line))
            .child(self.render_editor_preferences(&p, cx))
            .child(div().h(px(1.)).bg(p.line))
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
            .child(self.render_permissoes(&p, cx))
            .child(div().h(px(1.)).bg(p.line))
            .child(self.render_mcp(&p, cx))
            .children(self.error.clone().map(|e| div().text_size(px(13.)).text_color(p.err).child(e)))
    }
}

impl SettingsDialog {
    /// "Remover": tira a permissão (salva ou desta sessão). A próxima pergunta dessa conexão pede de novo.
    fn remover_permissao(&mut self, indice: usize, cx: &mut Context<Self>) {
        let Some(linha) = self.permissoes.get(indice).cloned() else { return };
        let state = state_file::path();
        let sessao = &mut cx.default_global::<AskSession>().0;
        if let Err(e) = tirar_permissao(sessao, state.as_deref(), linha.alias.as_deref(), &linha.owner) {
            self.error = Some(e.into());
        }
        self.permissoes = permissoes_salvas(cx);
        cx.notify();
    }

    /// A lista de "Perguntar ao resultado" na seção da IA: quem pode receber linhas, com "Remover".
    fn render_permissoes(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bloco = div()
            .px(px(10.))
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .bg(p.bg2)
            .border_l_4()
            .border_color(p.acc)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(12.))
                    .text_color(p.fg)
                    .child("Conexões que podem receber linhas do resultado"),
            );
        if self.permissoes.is_empty() {
            bloco =
                bloco.child(div().text_size(px(12.)).text_color(p.mut_).child(
                    "Nenhuma. Sem permissão, nenhuma linha sai do app; cada conexão pede a sua na primeira vez.",
                ));
        }
        for (i, linha) in self.permissoes.iter().enumerate() {
            let quem = match &linha.alias {
                Some(alias) => format!("{alias} · {}", linha.owner),
                None => format!("{} (só nesta sessão)", linha.owner),
            };
            bloco = bloco.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(p.fg).child(quem))
                    .child(
                        button(("perm-remover", i), p)
                            .py(px(2.))
                            .px(px(8.))
                            .on_click(cx.listener(move |d, _, _, cx| d.remover_permissao(i, cx)))
                            .child("Remover"),
                    ),
            );
        }
        bloco
    }
}

impl MainWindow {
    /// Abre o modal de Configurações (botão ⚙ no cabeçalho).
    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let win = cx.entity().downgrade();
        let tab = self.active_tab().read(cx);
        let (tab_title, limit) = (tab.title.clone(), tab.limit);
        let form = cx.new(|cx| SettingsDialog::new(win, tab_title, limit, window, cx));
        self.ajustes = Some(form.downgrade());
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
                    close_probe.update(cx, |f, _| {
                        f.cancel_probe();
                        f.mcp.stop();
                    });
                })
                .child(div().id("settings-scroll").max_h(px(max_body_h)).overflow_y_scroll().child(form.clone()))
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button("settings-cancel", &p).child("Cancelar").on_click(move |_, window, cx| {
                            cancel_probe.update(cx, |f, _| {
                                f.cancel_probe();
                                f.mcp.stop();
                            });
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
    pub(super) fn refresh_ai_tabs(&mut self, clear_active: bool, plan_settings_changed: bool, cx: &mut Context<Self>) {
        for tab in self.tabs().to_vec() {
            tab.update(cx, |t, cx| {
                // o pedido do assistente guarda a configuração do envio: qualquer troca (chave, modelo
                // ou provedor) fecha o painel, para não enviar com a configuração antiga
                t.fechar_assist(cx);
                if clear_active {
                    t.cancel_ai(cx);
                } else {
                    t.refresh_plan_ai(plan_settings_changed, cx);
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

    /// Encerrar a IA cancela o teste de conexão das Configurações abertas: o `Drop` do diálogo só viria depois
    /// do `close_all`, então sem isto o Grok poderia criar a pasta do prompt depois de limpa.
    #[gpui_kit::test]
    fn encerrar_ia_cancela_o_teste_de_conexao_das_configuracoes(cx: &mut gpui_kit::TestAppContext) {
        let Some(_casa) = crate::tab::teste_casa::em_casa_temporaria(
            "window::settings::tests::encerrar_ia_cancela_o_teste_de_conexao_das_configuracoes",
        ) else {
            return;
        };
        let (handle, main) = crate::window::tests::janela_de_estado(cx);
        let cancel = Arc::new(Cancel::new());
        // o diálogo fica segurado até depois do assert: se soltasse antes, o `Drop` cancelaria e o teste não provaria nada
        let form = cx
            .update_window(handle, |_, window, cx| {
                main.update(cx, |w, cx| w.open_settings(window, cx));
                let form = main.read(cx).ajustes.as_ref().and_then(|f| f.upgrade()).expect("as Configurações abertas");
                form.update(cx, |f, _| f.probe = Probe::Running(cancel.clone()));
                form
            })
            .unwrap();
        cx.update_window(handle, |_, _, cx| main.update(cx, |w, cx| w.encerrar_ia(cx))).unwrap();
        assert!(cancel.is_cancelled(), "encerrar a IA deixou o teste de conexão andando");
        drop(form);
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
        for cli_prov in ["claude-cli", "gemini-cli", "codex-cli", "grok-cli"] {
            let rt_cli = AiRuntime::from_doc(&json!({ "ai": { "provider": cli_prov } }));
            assert_eq!(rt_cli.vault_lookup_needed_with(vars(&[])), None);
        }

        for (id, prov, secret) in
            [("anthropic", Provider::Anthropic, "sk-vault"), ("gemini", Provider::Gemini, "AIza-vault")]
        {
            let mut rt = AiRuntime::from_doc(&json!({ "ai": { "provider": id } }));
            assert!(rt.is_enabled_with(vars(&[])));
            assert_eq!(rt.vault_lookup_needed_with(vars(&[])), Some(prov));
            rt.record_vault_key(prov, Some(secret.into()));
            assert_eq!(rt.vault_lookup_needed_with(vars(&[])), None);
            let cfg = rt.resolve_config_with(vars(&[])).unwrap().unwrap();
            assert_eq!(cfg.provider, prov);
            assert_eq!(cfg.key(), Some(secret));
        }
    }

    /// O Grok aparece na lista de CLIs com o executável `grok` e só o atalho "padrão" de modelo.
    #[test]
    fn grok_na_lista_de_clis_so_com_o_padrao() {
        let spec = cli_spec(Provider::GrokCli).expect("Grok na lista de CLIs");
        assert_eq!(spec.bin, "grok");
        assert_eq!(spec.presets, &[("padrão", "")]);
        assert!(cli_spec(Provider::Ollama).is_none());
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

        let bad_gemini_url = AiSettings {
            provider: ProviderChoice::Gemini,
            url: "http://generativelanguage.googleapis.com/v1beta/openai/chat/completions".into(),
            model: GEMINI_MODEL.into(),
            cli_path: String::new(),
        };
        assert!(validate_draft_fields(&bad_gemini_url).is_err());

        for cli_choice in
            [ProviderChoice::ClaudeCli, ProviderChoice::GeminiCli, ProviderChoice::CodexCli, ProviderChoice::GrokCli]
        {
            let good = AiSettings { provider: cli_choice, ..Default::default() };
            assert!(validate_draft_fields(&good).is_ok());
            let bad_path = AiSettings {
                provider: cli_choice,
                cli_path: "/caminho/inexistente/cli-que-nao-existe".into(),
                ..Default::default()
            };
            assert!(validate_draft_fields(&bad_path).is_err());
        }
    }
}
