//! Executar o script inteiro (Ctrl+Shift+Enter): divide em instruções (`DELIMITER`, rotinas),
//! manda uma por vez pela sessão da aba, mede cada uma e para no primeiro erro ou no cancelamento,
//! sem perder o que já voltou.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gpui_kit::{Context, Task, Window};
use mygui_core::sql::{danger_reason, statements};
use mygui_core::target::use_database;
use mygui_db::DbResult;

use super::output::Output;
use super::runner::{Answer, Request, Runner};
use super::{Tab, TabEvent};

/// Uma instrução já executada: o texto, quanto demorou e o que o servidor respondeu.
pub(super) struct Step {
    pub sql: String,
    pub ms: f64,
    pub answer: DbResult<Answer>,
}

/// O script da aba enquanto roda.
pub(super) struct ScriptRun {
    pub total: usize,
    pub steps: Vec<Step>,
    /// Ligado por `cancel`: o laço confere antes de mandar a próxima instrução.
    pub cancel: Arc<AtomicBool>,
}

/// As instruções de `sql` na ordem, sem o delimitador e sem as vazias.
pub(super) fn split(sql: &str) -> Result<Vec<String>, String> {
    let list = statements(sql).map_err(|e| e.0)?;
    Ok(list.iter().map(|s| sql[s.from..s.body_end].trim().to_string()).filter(|s| !s.is_empty()).collect())
}

/// Seleção que pede o script: várias instruções ou uma linha `DELIMITER`. Se não dá para dividir,
/// fica como consulta única (o servidor devolve o erro dele).
pub(super) fn is_script(sql: &str) -> bool {
    has_delimiter_line(sql) || statements(sql).is_ok_and(|list| list.len() > 1)
}

/// Uma linha `DELIMITER` no texto (ela só existe para o cliente: o servidor não a entende).
pub(super) fn has_delimiter_line(sql: &str) -> bool {
    sql.lines().any(|l| l.trim_start().get(..9).is_some_and(|w| w.eq_ignore_ascii_case("delimiter")))
}

impl Tab {
    /// Ctrl+Shift+Enter: a seleção ou, sem seleção, o documento inteiro.
    pub fn run_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let sql = {
            let state = self.editor.read(cx);
            let text = state.value();
            let selection = state.selected_range();
            if selection.is_empty() { text.to_string() } else { text[selection].to_string() }
        };
        self.execute_script(sql, window, cx);
    }

    /// Divide `sql` e executa as instruções. Pergunta antes se há alterações pendentes na grade
    /// ou comando perigoso.
    pub(super) fn execute_script(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let items = match split(&sql) {
            Ok(items) if items.is_empty() => return,
            Ok(items) => items,
            Err(e) => {
                self.output = Output::Error(e.into());
                cx.notify();
                return;
            }
        };
        if self.has_pending_edits(cx) {
            self.confirm_discard(move |t, window, cx| t.execute_script(sql.clone(), window, cx), window, cx);
            return;
        }
        if let Some((reason, statement)) = items.iter().find_map(|s| danger_reason(s).map(|r| (r, s.clone()))) {
            self.confirm_danger(
                reason,
                &statement,
                move |t, window, cx| t.start_script(items.clone(), window, cx),
                window,
                cx,
            );
            return;
        }
        self.start_script(items, window, cx);
    }

    /// Manda as instruções, uma de cada vez, em segundo plano: a interface nunca espera o banco.
    fn start_script(&mut self, items: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        self.begin_execution(items.last().map_or("", String::as_str), cx);
        let cancel = Arc::new(AtomicBool::new(false));
        self.script = Some(ScriptRun { total: items.len(), steps: Vec::new(), cancel: cancel.clone() });
        let runner = self.runner.clone();
        let limit = self.limit;
        let total = items.len();
        let started = Instant::now();
        self.output = Output::Running { started, cancelling: false, step: Some((1, total)) };
        cx.notify();
        self.spawn_tick(cx);
        self.task = cx.spawn_in(window, async move |this, cx| {
            for (i, sql) in items.into_iter().enumerate() {
                _ = this.update(cx, |t, cx| t.set_script_step(i + 1, cx));
                let Some(step) = run_step(&runner, &cancel, sql, limit, cx).await else { break };
                let stop = step.answer.is_err();
                if this.update(cx, |t, _| t.script.as_mut().map(|s| s.steps.push(step))).is_err() || stop {
                    break;
                }
            }
            _ = this.update_in(cx, |t, window, cx| t.finish_script(started, window, cx));
        });
    }

    fn set_script_step(&mut self, n: usize, cx: &mut Context<Self>) {
        if let (Output::Running { step, .. }, Some(script)) = (&mut self.output, &self.script) {
            *step = Some((n, script.total));
            cx.notify();
        }
    }

    /// Mostra como terminou: o último resultado, o erro que parou o script ou o cancelamento.
    pub(super) fn finish_script(&mut self, started: Instant, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ScriptRun { total, mut steps, .. }) = self.script.take() else { return };
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        let done = steps.len();
        // um `USE` no meio do script vale para a aba, como numa sessão do cliente
        if let Some(db) = steps.iter().rev().filter(|s| s.answer.is_ok()).find_map(|s| use_database(&s.sql)) {
            cx.emit(TabEvent::UseDb { db });
        }
        match steps.pop() {
            // parou entre duas instruções (Esc): o laço só sai assim ou por erro
            Some(last) if last.answer.is_err() || done == total => {
                self.last_raw = last.sql.clone();
                self.last_sql = last.sql.split_whitespace().collect::<Vec<_>>().join(" ").into();
                self.show_with(last.answer, last.ms, window, cx);
                if let Output::Error(e) = &self.output {
                    self.output = Output::Error(format!("Comando {done} de {total}: {e}").into());
                }
            }
            _ => self.finish_cancelled(done, total, total_ms, cx),
        }
        cx.notify();
    }

    fn finish_cancelled(&mut self, done: usize, total: usize, ms: f64, cx: &mut Context<Self>) {
        self._tick_task = Task::ready(());
        self.output = Output::Cancelled {
            sql: self.last_sql.clone(),
            meta: format!("Script cancelado após {done} de {total} comando(s) · {ms:.0} ms").into(),
        };
        cx.notify();
    }
}

/// Executa uma instrução. `None` quando o cancelamento chegou antes de ela sair.
async fn run_step(
    runner: &Runner,
    cancel: &AtomicBool,
    sql: String,
    limit: usize,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Option<Step> {
    let run_id = runner.begin_run();
    // O Esc liga a marca antes de pedir o `KILL`: ou o laço vê a marca aqui, ou o `KILL` já
    // encontra esta execução registrada.
    if cancel.load(Ordering::SeqCst) {
        runner.end_run(run_id);
        return None;
    }
    let started = Instant::now();
    let (r, q) = (runner.clone(), sql.clone());
    let answer =
        cx.background_executor().spawn(async move { r.execute(Some(run_id), Request::Query { sql: q, limit }) }).await;
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    Some(Step { sql, ms, answer })
}
