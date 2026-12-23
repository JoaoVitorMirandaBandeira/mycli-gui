//! Executar o script inteiro (Ctrl+Shift+Enter): divide em instruções (`DELIMITER`, rotinas),
//! manda uma por vez pela sessão da aba, mede cada uma e para no primeiro erro ou no cancelamento,
//! sem perder o que já voltou.
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gpui_kit::{Context, Window};
use mygui_core::sql::{danger_reason, statements};
use mygui_core::target::use_database;
use mygui_db::DbResult;

use super::output::Output;
use super::params::{Prepared, Then};
use super::results::{Built, Executed, Health};
use super::runner::{Answer, Request, Runner};
use super::{Tab, TabEvent};

/// Uma instrução já executada: o texto enviado, como o usuário a escreveu, quanto demorou e o que o
/// servidor respondeu.
pub(super) struct Step {
    pub sql: String,
    pub source: String,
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
        if self.comparing() {
            return;
        }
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

    /// Divide `sql` e executa as instruções. Com parâmetros, o formulário pede os valores antes.
    pub(super) fn execute_script(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let then: Then = Rc::new(|t, prepared, window, cx| t.execute_script_prepared(prepared, window, cx));
        if self.ask_params(&sql, then, window, cx) {
            return;
        }
        self.execute_script_prepared(Prepared::plain(sql), window, cx);
    }

    /// Como `execute_script`, com o SQL já substituído. Pergunta antes se há alterações pendentes na
    /// grade ou comando perigoso; as proteções veem o SQL que vai ao servidor.
    pub(super) fn execute_script_prepared(&mut self, prepared: Prepared, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() || self.comparing() {
            return;
        }
        let sql = prepared.sql.clone();
        let items = match split(&sql) {
            Ok(items) if items.is_empty() => return,
            Ok(items) => items,
            Err(e) => {
                self.output = Output::Error(e.into());
                cx.notify();
                return;
            }
        };
        // o texto com os marcadores divide nas mesmas instruções que o texto substituído
        let sources = match split(&prepared.source) {
            Ok(sources) if sources.len() == items.len() => sources,
            _ => {
                self.protection_error("Não foi possível preparar o script com os parâmetros.", cx);
                return;
            }
        };
        let steps: Vec<Prepared> =
            items.iter().zip(sources).map(|(sql, source)| Prepared { sql: sql.clone(), source }).collect();
        if self.refuse_write(&sql, cx) {
            return;
        }
        if self.has_pending_edits(cx) {
            let again = prepared.clone();
            self.confirm_discard(move |t, window, cx| t.execute_script_prepared(again.clone(), window, cx), window, cx);
            return;
        }
        if self.is_production(cx) {
            let to_run = steps.clone();
            if self.confirm_production(
                &items,
                move |t, window, cx| {
                    t.start_script(to_run.clone(), window, cx);
                },
                window,
                cx,
            ) {
                return;
            }
        }
        if let Some((reason, statement)) = items.iter().find_map(|s| danger_reason(s).map(|r| (r, s.clone()))) {
            self.confirm_danger(
                reason,
                &statement,
                move |t, window, cx| t.start_script(steps.clone(), window, cx),
                window,
                cx,
            );
            return;
        }
        self.start_script(steps, window, cx);
    }

    /// Manda as instruções, uma de cada vez, em segundo plano: a interface nunca espera o banco.
    pub(super) fn start_script(&mut self, items: Vec<Prepared>, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running()
            || self.comparing()
            || !self.sync_runner(cx)
            || items.iter().any(|p| self.refuse_write(&p.sql, cx))
        {
            return;
        }
        if items.len() > 1 && self.runner.policy().1 && items.iter().any(|p| use_database(&p.sql).is_some()) {
            self.protection_error("Execute USE separadamente no modo transação manual.", cx);
            return;
        }
        self.begin_execution(&items.last().cloned().unwrap_or_default(), cx);
        for item in &items {
            cx.emit(TabEvent::Ran { sql: item.source.clone() });
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.script = Some(ScriptRun { total: items.len(), steps: Vec::new(), cancel: cancel.clone() });
        let runner = self.runner.clone();
        let limit = self.query_limit();
        let total = items.len();
        let started = Instant::now();
        self.output = Output::Running { started, cancelling: false, step: Some((1, total)) };
        cx.notify();
        self.spawn_tick(cx);
        self.task = cx.spawn_in(window, async move |this, cx| {
            for (i, item) in items.into_iter().enumerate() {
                _ = this.update(cx, |t, cx| t.set_script_step(i + 1, cx));
                let (r, c) = (runner.clone(), cancel.clone());
                let (sql, source) = (item.sql, item.source);
                let work = cx.background_executor().spawn(async move { run_step(&r, &c, sql, limit) });
                let Some(mut step) = work.await else { break };
                step.source = source;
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
        let Some(ScriptRun { total, steps, .. }) = self.script.take() else { return };
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        let done = steps.len();
        // um `USE` no meio do script vale para a aba, como numa sessão do cliente; com parâmetro, não
        // (o nome do banco viria do formulário)
        let last_use =
            steps.iter().rev().filter(|s| s.answer.is_ok() && s.sql == s.source).find_map(|s| use_database(&s.source));
        if let Some(db) = last_use {
            cx.emit(TabEvent::UseDb { db });
        }
        // cada instrução vira um ou mais resultados (sub-abas), na ordem em que rodaram
        let mut built = Built::default();
        let mut failed = false;
        for (i, step) in steps.into_iter().enumerate() {
            failed = step.answer.is_err();
            let done = Executed::new(step.sql, step.ms).with_source(step.source);
            self.push_answer(&mut built, step.answer, done, window, cx);
            if failed && let Some(e) = built.last_error_mut() {
                *e = format!("Comando {} de {total}: {e}", i + 1).into();
            }
        }
        // o laço só sai antes do fim por erro ou por Esc entre duas instruções
        if !failed && done < total {
            let meta = format!("Script cancelado após {done} de {total} comando(s) · {total_ms:.0} ms");
            built.push_output(
                String::new(),
                String::new(),
                "script".into(),
                Health::Cancelled,
                Output::Cancelled { sql: "script".into(), meta: meta.into() },
            );
        }
        self.set_results(built, cx);
        cx.notify();
    }
}

/// Executa uma instrução (bloqueia: chamar fora da thread da interface). `None` quando o
/// cancelamento chegou antes de ela sair.
pub(super) fn run_step(runner: &Runner, cancel: &AtomicBool, sql: String, limit: usize) -> Option<Step> {
    let run_id = runner.begin_run();
    // O Esc liga a marca antes de pedir o `KILL`: ou esta conferência vê a marca, ou o `KILL`
    // já encontra a execução registrada.
    if cancel.load(Ordering::SeqCst) {
        runner.end_run(run_id);
        return None;
    }
    let started = Instant::now();
    let answer = runner.execute(Some(run_id), Request::Query { sql: sql.clone(), limit });
    // quem chama põe o texto como o usuário escreveu (com os marcadores)
    Some(Step { source: sql.clone(), sql, ms: started.elapsed().as_secs_f64() * 1000.0, answer })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tab::runner::CancelAction;

    fn runner() -> Runner {
        Runner::new(Arc::new(mygui_db::ConnInfo::from_url("mysql://root@127.0.0.1:1/demo").expect("url")))
    }

    #[test]
    fn divide_em_instrucoes_e_respeita_delimiter() {
        assert_eq!(split("select 1; select 2;\n\n").unwrap(), ["select 1", "select 2"]);
        let routine = "DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END$$\nDELIMITER ;\nCALL p();";
        let items = split(routine).unwrap();
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(items[0].starts_with("CREATE PROCEDURE") && items[0].ends_with("END"), "{items:?}");
        assert_eq!(items[1], "CALL p()");
    }

    #[test]
    fn rotina_sem_delimiter_e_erro_claro() {
        let e = split("CREATE PROCEDURE p() BEGIN SELECT 1; END;").unwrap_err();
        assert!(e.contains("DELIMITER"), "{e}");
    }

    #[test]
    fn so_comentario_ou_espaco_nao_tem_instrucao() {
        assert!(split("  \n-- nada\n").unwrap().is_empty());
    }

    #[test]
    fn selecao_vira_script_so_com_varias_instrucoes_ou_delimiter() {
        assert!(!is_script("select 1"));
        assert!(!is_script("select 1;"));
        assert!(is_script("select 1; select 2"));
        assert!(is_script("DELIMITER $$\nselect 1$$"));
        assert!(is_script("  delimiter //\nselect 1//"));
        // não dá para dividir: segue como consulta única (o servidor responde)
        assert!(!is_script("CREATE PROCEDURE p() BEGIN SELECT 1; END;"));
    }

    #[test]
    fn cancelar_antes_de_enviar_nao_toca_o_servidor() {
        let runner = runner();
        let cancel = AtomicBool::new(true);
        // a conexão (porta 1) nem existe: se tentasse enviar, voltaria erro de conexão
        assert!(run_step(&runner, &cancel, "select 1".into(), 10).is_none());
        // a execução foi desfeita: um novo Esc não acha nada para cancelar
        assert_eq!(runner.request_cancel(), CancelAction::None);
    }

    #[test]
    fn sem_cancelamento_a_instrucao_sai_e_leva_o_resultado() {
        let runner = runner();
        let step = run_step(&runner, &AtomicBool::new(false), "select 1".into(), 10).expect("saiu");
        assert_eq!(step.sql, "select 1");
        assert!(step.answer.is_err(), "sem servidor na porta 1");
        assert_eq!(runner.request_cancel(), CancelAction::None, "a execução terminou");
    }

    /// Integração: `MYGUI_TEST_DSN=mysql://root:demo@127.0.0.1:3398/demo`.
    #[test]
    fn script_no_servidor_mantem_a_sessao_e_para_no_erro() {
        let Ok(url) = std::env::var("MYGUI_TEST_DSN") else { return };
        let runner = Runner::new(Arc::new(mygui_db::ConnInfo::from_url(&url).expect("DSN")));
        let cancel = AtomicBool::new(false);
        let script = "SET @v = 41;\nSELECT @v + 1 AS r;\nSELECT * FROM mygui_tabela_que_nao_existe;\nSELECT 99;";
        let mut steps = Vec::new();
        for sql in split(script).expect("divide") {
            let step = run_step(&runner, &cancel, sql, 100).expect("sem cancelamento");
            let stop = step.answer.is_err();
            steps.push(step);
            if stop {
                break;
            }
        }
        assert_eq!(steps.len(), 3, "o erro para o script antes do quarto comando");
        match &steps[1].answer {
            Ok(Answer::Sets(sets, _)) => {
                assert_eq!(sets[0].rows[0][0].as_deref(), Some("42"), "a variável persiste na sessão")
            }
            Ok(_) => panic!("resposta inesperada"),
            Err(e) => panic!("{e}"),
        }
        assert!(steps[2].answer.is_err());
        assert!(steps.iter().all(|s| s.ms >= 0.0));
    }
}
