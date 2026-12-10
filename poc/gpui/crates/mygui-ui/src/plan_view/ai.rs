//! Assistente sob demanda do plano aberto. A única leitura do banco aqui é do catálogo.
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::text::TextView;
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Div, FontWeight, ImageSource, InteractiveElement as _, ParentElement,
    SharedString, StatefulInteractiveElement as _, Styled, Task, div, px,
};
use mygui_ai::{
    AiError, Cancel, MAX_PLAN_SQL_BYTES, MAX_SCHEMA_BYTES, PlanAdvice, analyze_plan, plan_advice, plan_tables,
};
use mygui_db::{ConnInfo, Session};

use super::{PlanEvent, PlanView};
use crate::theme::Palette;
use crate::widgets::button;
use crate::window::{AiRuntime, read_ai_secret};

enum State {
    Running,
    Done(PlanAdvice),
    Failed(SharedString),
}

pub(super) struct PlanAi {
    destination: Option<String>,
    text: Arc<Mutex<String>>,
    state: State,
    cancel: Arc<Cancel>,
    _work: Task<()>,
    _tick: Task<()>,
}

impl Drop for PlanAi {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl PlanAi {
    fn new() -> Self {
        Self {
            destination: None,
            text: Arc::default(),
            state: State::Running,
            cancel: Arc::new(Cancel::new()),
            _work: Task::ready(()),
            _tick: Task::ready(()),
        }
    }
}

impl PlanView {
    fn start_plan_ai(&mut self, cx: &mut Context<Self>) {
        let runtime = cx.try_global::<AiRuntime>().cloned().unwrap_or_default();
        if self.ai.is_some() || !runtime.is_enabled() {
            return;
        }
        self.ai = Some(PlanAi::new());
        cx.notify();
        if let Some(provider) = runtime.vault_lookup_needed() {
            let read = read_ai_secret(provider, cx);
            let work = cx.spawn(async move |this, cx| {
                let key = read.await;
                _ = this.update(cx, |v, cx| {
                    if v.ai.is_none() {
                        return;
                    }
                    let mut runtime = cx.try_global::<AiRuntime>().cloned().unwrap_or_default();
                    if runtime.vault_lookup_needed() == Some(provider) {
                        match key {
                            Ok(key) => {
                                runtime.record_vault_key(provider, key);
                                cx.set_global(runtime.clone());
                            }
                            Err(e) => {
                                v.plan_ai_failed(format!("Não deu para ler a chave no cofre do sistema ({e})."), cx);
                                return;
                            }
                        }
                    }
                    v.start_plan_ai_stream(runtime, cx);
                });
            });
            if let Some(ai) = &mut self.ai {
                ai._work = work;
            }
        } else {
            self.start_plan_ai_stream(runtime, cx);
        }
    }

    fn start_plan_ai_stream(&mut self, runtime: AiRuntime, cx: &mut Context<Self>) {
        let cfg = match runtime.resolve_config() {
            Ok(Some(cfg)) if !cfg.provider.is_cli() || cfg.provider == mygui_ai::Provider::ClaudeCli => cfg,
            Ok(Some(_)) => {
                self.plan_ai_failed("Selecione Claude local, um provedor por API ou Ollama em Configurações.", cx);
                return;
            }
            Ok(None) => {
                self.close_plan_ai(cx);
                return;
            }
            Err(e) => {
                self.plan_ai_failed(e.to_string(), cx);
                return;
            }
        };
        if self.report.sql.len() > MAX_PLAN_SQL_BYTES {
            self.plan_ai_failed("A consulta passou do limite de 8 KiB para análise com IA.", cx);
            return;
        }
        let Some(ai) = &mut self.ai else { return };
        ai.destination = Some(format!("{} · {} · {}", cfg.provider.label(), cfg.model_label(), cfg.host()));
        let info = self.runner.info().clone();
        let report = self.report.clone();
        let plan = self.plan.clone();
        let (text, cancel) = (ai.text.clone(), ai.cancel.clone());
        let work = cx.background_spawn(async move {
            let schema = metadata(&report.sql, &info, &cancel);
            let prompt = analyze_plan(&report.sql, &plan, report.notes.iter().map(|w| w.code), &schema)
                .ok_or(AiError::TooLarge)?;
            mygui_ai::stream_plan(&cfg, &prompt, &cancel, |part| {
                if let Ok(mut text) = text.lock() {
                    text.push_str(part);
                }
            })
        });
        ai._work = cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |v, cx| {
                let Some(ai) = &mut v.ai else { return };
                ai.state = match result {
                    Ok(text) => State::Done(plan_advice(&text)),
                    Err(e) => State::Failed(e.to_string().into()),
                };
                cx.notify();
            });
        });
        ai._tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                if !matches!(
                    this.update(cx, |v, cx| {
                        let running = v.ai.as_ref().is_some_and(|ai| matches!(ai.state, State::Running));
                        if running {
                            cx.notify();
                        }
                        running
                    }),
                    Ok(true)
                ) {
                    break;
                }
            }
        });
        cx.notify();
    }

    fn plan_ai_failed(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        if let Some(ai) = &mut self.ai {
            ai.state = State::Failed(error.into());
            cx.notify();
        }
    }

    pub(crate) fn close_plan_ai(&mut self, cx: &mut Context<Self>) {
        if self.ai.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn plan_ai_button(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let enabled =
            cx.try_global::<AiRuntime>().map_or_else(|| AiRuntime::default().is_enabled(), AiRuntime::is_enabled);
        if self.ai.is_some() || !enabled {
            return None;
        }
        Some(
            div().flex_none().child(
                button("pv-ai-start", p)
                    .child("✨ Analisar com IA")
                    .on_click(cx.listener(|v, _, _, cx| v.start_plan_ai(cx))),
            ),
        )
    }

    pub(super) fn plan_ai_panel(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let ai = self.ai.as_ref()?;
        let running = matches!(ai.state, State::Running);
        let destination = ai.destination.as_ref().map(|d| format!(
            "Contexto para {d}: SQL original, estimativas, diagnósticos, códigos de aviso e metadados das tabelas citadas."
        ));
        let mut panel = div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(p.line)
            .bg(p.bg2)
            .text_color(p.fg)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p(px(12.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Análise com IA"))
                    .child(
                        button("pv-ai-stop", p)
                            .child(if running { "Cancelar" } else { "Fechar" })
                            .on_click(cx.listener(|v, _, _, cx| v.close_plan_ai(cx))),
                    ),
            )
            .children(destination.map(|d| div().px(px(12.)).pb(px(8.)).text_size(px(12.)).text_color(p.mut_).child(d)));
        let mut body = div()
            .id("pv-ai-result")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(12.))
            .flex()
            .flex_col()
            .gap_2();
        match &ai.state {
            State::Running => {
                let text = ai.text.lock().map(|t| t.clone()).unwrap_or_default();
                body = if text.is_empty() {
                    body.child("Preparando análise…")
                } else {
                    body.child(analysis_markdown(text))
                };
            }
            State::Failed(error) => {
                body = body.child(div().text_color(p.err).child(error.clone()));
            }
            State::Done(advice) => {
                if !advice.explanation.is_empty() {
                    body = body.child(analysis_markdown(advice.explanation.clone()));
                }
                if !advice.rewrites.is_empty() {
                    body = body.child(div().font_weight(FontWeight::SEMIBOLD).child("Reescritas para revisar")).child(
                        div()
                            .text_color(p.mut_)
                            .text_size(px(12.))
                            .child("As sugestões são estimativas da IA e ficam prontas para revisão no editor."),
                    );
                    for (i, sql) in advice.rewrites.iter().enumerate() {
                        let open_sql = sql.clone();
                        body = body.child(self.plan_ai_sql(sql, "rewrite", i, p, cx).child(
                            button(("pv-ai-open", i), p).child("Abrir em nova aba").on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.emit(PlanEvent::OpenTab { sql: format!("{open_sql}\n"), report: None });
                                },
                            )),
                        ));
                    }
                }
                if !advice.indexes.is_empty() {
                    body = body.child(div().font_weight(FontWeight::SEMIBOLD).child("Índices para revisar"));
                    for (i, sql) in advice.indexes.iter().enumerate() {
                        body = body.child(self.plan_ai_sql(sql, "index", i, p, cx));
                    }
                }
            }
        }
        panel = panel.child(body);
        Some(panel)
    }

    fn plan_ai_sql(&self, sql: &str, kind: &'static str, i: usize, p: &Palette, cx: &mut Context<Self>) -> Div {
        let copy = sql.to_owned();
        div()
            .p(px(8.))
            .rounded(px(6.))
            .bg(p.bg)
            .border_1()
            .border_color(p.line)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id((kind, i))
                    .overflow_x_scroll()
                    .font_family(Palette::mono(cx))
                    .whitespace_nowrap()
                    .child(sql.to_owned()),
            )
            .child(
                button((if kind == "rewrite" { "pv-ai-copy-rewrite" } else { "pv-ai-copy-index" }, i), p)
                    .child("Copiar")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        cx.emit(PlanEvent::Toast("Copiado".into()));
                    })),
            )
    }
}

fn analysis_markdown(text: String) -> TextView {
    TextView::markdown("pv-ai-markdown", text)
        // A resposta do modelo pode conter URLs. Renderizar o texto não deve abrir o recurso.
        .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
        .scrollable(false)
        .w_full()
        .min_w_0()
        .flex_none()
}

fn metadata(sql: &str, info: &ConnInfo, cancel: &Cancel) -> String {
    let tables = plan_tables(sql, info.db.as_deref());
    if tables.is_empty() || cancel.is_cancelled() {
        return "Sem referências de tabela identificadas.".into();
    }
    let Ok(mut session) = Session::connect(info) else {
        return "Metadados indisponíveis.".into();
    };
    let mut schema = String::new();
    for (db, table) in tables {
        if cancel.is_cancelled() || schema.len() >= MAX_SCHEMA_BYTES {
            break;
        }
        // Ambas usam parâmetros e projetam campos de information_schema. Estatísticas de
        // cardinalidade, valores DEFAULT e dados das tabelas ficam fora do contexto.
        let _ = writeln!(schema, "\n{db}.{table}");
        match session.columns(&db, std::slice::from_ref(&table)) {
            Ok(rows) => {
                for (_, col) in rows.into_iter().filter(|(name, _)| name == &table) {
                    let _ = writeln!(schema, "  coluna {:?}: {}", col.name, col.ty);
                    if schema.len() >= MAX_SCHEMA_BYTES {
                        return schema;
                    }
                }
            }
            Err(_) => schema.push_str("  Colunas indisponíveis.\n"),
        }
        if cancel.is_cancelled() {
            break;
        }
        match session.indexes(&db, &table) {
            Ok(indexes) => {
                for index in indexes {
                    let _ = writeln!(
                        schema,
                        "  índice {:?}, único: {}, colunas: {:?}",
                        index.name, index.unique, index.columns
                    );
                    if schema.len() >= MAX_SCHEMA_BYTES {
                        return schema;
                    }
                }
            }
            Err(_) => schema.push_str("  Índices indisponíveis.\n"),
        }
    }
    schema
}
