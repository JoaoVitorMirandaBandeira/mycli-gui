//! "✨ Corrigir com IA" na mensagem de erro do servidor (#40).
//!
//! Vai ao modelo só o SQL que falhou, a mensagem do servidor e os nomes e tipos das colunas das
//! tabelas citadas; linhas nunca. A resposta chega em streaming abaixo do erro e a instrução
//! corrigida só entra no editor quando o usuário clica em "Aplicar" (Ctrl+Z desfaz): nada é
//! executado sozinho. Sem configuração (`MYGUI_AI_*`, `ANTHROPIC_API_KEY`) não há botão.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Task, Window, div, px,
};
use mygui_ai::{
    Config, ConfigError, MAX_SCHEMA_BYTES, TableSchema, cited_tables, extract_sql, fix_error, schema_text,
    server_error_code,
};
use mygui_db::Session;

use super::Tab;
use super::output::Output;
use crate::connection::Status;
use crate::theme::Palette;
use crate::widgets::button;

/// Quantas tabelas citadas entram no contexto.
const MAX_TABLES: usize = 20;

/// Lida uma vez por processo: sem variável, o recurso não existe (nem rede nem RAM).
fn config() -> &'static Result<Option<Config>, ConfigError> {
    static CONFIG: OnceLock<Result<Option<Config>, ConfigError>> = OnceLock::new();
    CONFIG.get_or_init(Config::from_env)
}

/// O assistente foi configurado (mesmo que errado: o clique mostra o que falta).
pub(super) fn enabled() -> bool {
    !matches!(config(), Ok(None))
}

enum State {
    Running,
    /// O SQL do bloco ```sql da resposta, se veio.
    Done(Option<String>),
    Failed(SharedString),
}

pub(super) struct AiFix {
    /// O erro a que esta correção responde: outro resultado na tela esconde o painel.
    error: SharedString,
    /// O que foi enviado e para onde.
    sent: SharedString,
    text: Arc<Mutex<String>>,
    state: State,
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
    _tick: Task<()>,
}

impl Drop for AiFix {
    /// Painel fechado ou trocado: a thread da chamada para no próximo pedaço recebido.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl AiFix {
    fn failed(error: SharedString, message: impl Into<SharedString>) -> Self {
        AiFix {
            error,
            sent: SharedString::default(),
            text: Arc::default(),
            state: State::Failed(message.into()),
            cancel: Arc::default(),
            _task: Task::ready(()),
            _tick: Task::ready(()),
        }
    }
}

impl Tab {
    /// Clique em "✨ Corrigir com IA".
    pub(super) fn fix_with_ai(&mut self, cx: &mut Context<Self>) {
        let Output::Error(error) = &self.output else { return };
        let error = error.clone();
        let cfg = match config() {
            Ok(Some(cfg)) => cfg.clone(),
            Ok(None) => return,
            Err(e) => {
                self.ai = Some(AiFix::failed(error, e.to_string()));
                cx.notify();
                return;
            }
        };
        let sql = self.last_raw.clone();
        let connection = self.connection.read(cx);
        let schema = connection.schema.clone();
        let info = connection.info.clone();
        let server = match &connection.status {
            Status::Connected { version, .. } => version.to_string(),
            _ => String::new(),
        };
        let mut cited = cited_tables(&sql, schema.tables.iter().map(|t| t.name.as_str()));
        cited.truncate(MAX_TABLES);
        let sent = format!(
            "Enviado a {} ({}, {}): o SQL, a mensagem de erro e nomes e tipos das colunas de {} tabela(s){}. Nenhuma linha de dados.",
            cfg.host(),
            cfg.provider.label(),
            cfg.model,
            cited.len(),
            if cited.is_empty() { String::new() } else { format!(" ({})", cited.join(", ")) },
        );
        let text: Arc<Mutex<String>> = Arc::default();
        let cancel: Arc<AtomicBool> = Arc::default();
        let work = {
            let (text, cancel, error) = (text.clone(), cancel.clone(), error.to_string());
            cx.background_spawn(async move {
                // colunas que o autocomplete ainda não leu: uma consulta ao information_schema
                let missing: Vec<String> =
                    cited.iter().filter(|t| schema.table(t).is_none_or(|t| !t.loaded)).cloned().collect();
                let fetched = if missing.is_empty() {
                    vec![]
                } else {
                    Session::connect(&info).and_then(|mut s| s.columns(&schema.db, &missing)).unwrap_or_default()
                };
                let tables: Vec<TableSchema> = cited
                    .iter()
                    .map(|name| {
                        let columns = match schema.table(name).filter(|t| t.loaded) {
                            Some(t) => t.columns.iter().map(|c| (c.name.clone(), c.ty.clone())).collect(),
                            None => fetched
                                .iter()
                                .filter(|(t, _)| t == name)
                                .map(|(_, c)| (c.name.clone(), c.ty.clone()))
                                .collect(),
                        };
                        TableSchema { name: name.clone(), columns }
                    })
                    .collect();
                let prompt = fix_error(&sql, &error, &server, &schema_text(&tables, MAX_SCHEMA_BYTES));
                mygui_ai::stream(&cfg, &prompt, &cancel, |t| {
                    if let Ok(mut s) = text.lock() {
                        s.push_str(t);
                    }
                })
            })
        };
        let task = cx.spawn(async move |this, cx| {
            let r = work.await;
            _ = this.update(cx, |this, cx| {
                let Some(ai) = this.ai.as_mut() else { return };
                ai.state = match r {
                    Ok(full) => State::Done(extract_sql(&full)),
                    Err(mygui_ai::AiError::Cancelled) => return,
                    Err(e) => State::Failed(e.to_string().into()),
                };
                cx.notify();
            });
        });
        // redesenha o texto que chega a cada 0,1 s (sem animar a cada pedaço)
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let running = this.update(cx, |t, cx| {
                    cx.notify();
                    t.ai.as_ref().is_some_and(|ai| matches!(ai.state, State::Running))
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        });
        self.ai =
            Some(AiFix { error, sent: sent.into(), text, state: State::Running, cancel, _task: task, _tick: tick });
        cx.notify();
    }

    fn cancel_ai(&mut self, cx: &mut Context<Self>) {
        self.ai = None;
        cx.notify();
    }

    /// "Aplicar no editor": troca a instrução que falhou pela corrigida, selecionada (Ctrl+Z
    /// desfaz). Se a instrução não está mais no editor, a corrigida entra no cursor.
    fn apply_ai(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().to_string();
        let found = (!self.last_raw.is_empty()).then(|| text.find(&self.last_raw)).flatten();
        let len = sql.len();
        self.editor.update(cx, |state, cx| {
            let start = match found {
                Some(at) => {
                    state.set_selected_range(at..at + self.last_raw.len(), cx);
                    at
                }
                None => state.selected_range().start,
            };
            state.replace(sql, window, cx);
            state.set_selected_range(start..start + len, cx);
            state.focus(window, cx);
        });
        self.toast("Correção aplicada no editor (Ctrl+Z desfaz); revise antes de executar", window, cx);
    }

    /// O botão ao lado do erro, quando o assistente está configurado.
    pub(super) fn ai_button(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !enabled() || self.last_raw.trim().is_empty() || self.ai_panel_visible() {
            return None;
        }
        let Output::Error(e) = &self.output else { return None };
        server_error_code(e)?;
        Some(
            button("ai-fix", p)
                .py(px(3.))
                .px(px(10.))
                .on_click(cx.listener(|this, _, _, cx| this.fix_with_ai(cx)))
                .child("✨ Corrigir com IA")
                .into_any_element(),
        )
    }

    fn ai_panel_visible(&self) -> bool {
        matches!((&self.ai, &self.output), (Some(ai), Output::Error(e)) if ai.error == *e)
    }

    /// O painel com a resposta, abaixo do erro a que responde.
    pub(super) fn ai_panel(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.ai_panel_visible() {
            return None;
        }
        let ai = self.ai.as_ref()?;
        let text = ai.text.lock().map(|s| s.clone()).unwrap_or_default();
        let small = |id: &'static str| button(id, p).py(px(3.)).px(px(10.));
        let actions = div().flex().flex_wrap().gap_2().children(match &ai.state {
            State::Running => {
                vec![small("ai-cancel").on_click(cx.listener(|t, _, _, cx| t.cancel_ai(cx))).child("Cancelar")]
            }
            State::Done(Some(sql)) => {
                let (apply, copy) = (sql.clone(), sql.clone());
                vec![
                    small("ai-apply")
                        .on_click(cx.listener(move |t, _, window, cx| t.apply_ai(apply.clone(), window, cx)))
                        .child("Aplicar no editor"),
                    small("ai-copy")
                        .on_click(cx.listener(move |t, _, window, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            t.toast("SQL copiado", window, cx);
                        }))
                        .child("Copiar SQL"),
                    small("ai-close").on_click(cx.listener(|t, _, _, cx| t.cancel_ai(cx))).child("Fechar"),
                ]
            }
            State::Done(None) | State::Failed(_) => {
                vec![small("ai-close").on_click(cx.listener(|t, _, _, cx| t.cancel_ai(cx))).child("Fechar")]
            }
        });
        let status: Option<(SharedString, gpui_kit::Hsla)> = match &ai.state {
            State::Running if text.is_empty() => Some(("Pensando…".into(), p.mut_)),
            State::Running => None,
            State::Done(None) => Some(("A resposta não trouxe um bloco de SQL.".into(), p.warn)),
            State::Done(Some(_)) => None,
            State::Failed(e) => Some((e.clone(), p.err)),
        };
        Some(
            div()
                .id("ai-panel")
                .mx_3()
                .mb_3()
                .px(px(14.))
                .py(px(10.))
                .flex()
                .flex_col()
                .gap_2()
                .border_l_4()
                .border_color(p.acc)
                .bg(p.bg2)
                .max_h(px(420.))
                .overflow_y_scroll()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(13.))
                        .text_color(p.fg)
                        .child("✨ Assistente de IA"),
                )
                .when(!ai.sent.is_empty(), |d| {
                    d.child(div().text_size(px(12.)).text_color(p.mut_).child(ai.sent.clone()))
                })
                .when(!text.is_empty(), |d| {
                    d.child(
                        div()
                            .font_family(Palette::mono(cx))
                            .text_size(px(13.))
                            .text_color(p.fg)
                            .child(SharedString::from(text)),
                    )
                })
                .when_some(status, |d, (s, color)| d.child(div().text_size(px(12.5)).text_color(color).child(s)))
                .child(actions)
                .into_any_element(),
        )
    }
}
