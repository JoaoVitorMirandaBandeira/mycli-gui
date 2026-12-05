//! A aba Sugestões: as reescritas e as outras ordens de JOIN, cada uma conferida com `EXPLAIN`
//! (o custo estimado) e, se a pessoa pedir, medida de verdade com `EXPLAIN ANALYZE`.
//! Segue `validate`, `measure` e `suggestions` da v1.
use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use mygui_core::plan::{self, Rewrite, Verdict};
use mygui_core::sql::format_sql;
use mygui_db::{DbError, DbResult, PlanReport};

use super::sqlcode::{accent_bar, sql_text};
use super::{PlanEvent, PlanView};
use crate::tab::runner::{Answer, Request, Runner};
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// O que o `EXPLAIN` da consulta nova disse.
pub(super) enum Check {
    /// Ainda não chegou a vez dela.
    Waiting,
    /// O custo estimado cai pelo menos 5%.
    Better,
    Flat,
    /// O servidor recusou a consulta nova (ou a ordem não foi aplicada): sai da lista.
    Failed,
}

/// A medição de verdade de uma alternativa.
pub(super) enum Real {
    Running,
    Done { before: f64, after: f64 },
    Failed(String),
}

/// A consulta atual medida de verdade, para comparar com as alternativas.
pub(super) enum Base {
    Running,
    Done(f64),
}

pub(super) struct Alt {
    pub rw: Rewrite,
    pub check: Check,
    pub before: f64,
    pub after: f64,
    /// O plano da consulta nova, para "Abrir em nova aba com o plano".
    pub report: Option<Arc<PlanReport>>,
    pub real: Option<Real>,
}

impl Alt {
    pub fn new(rw: Rewrite) -> Self {
        Alt { rw, check: Check::Waiting, before: 0.0, after: 0.0, report: None, real: None }
    }

    fn real_win(&self) -> bool {
        matches!(self.real, Some(Real::Done { before, after }) if plan::real_win(before, after))
    }

    fn shown(&self) -> bool {
        !matches!(self.check, Check::Failed)
    }

    /// Ordem dos cartões: ganho real, ganho estimado, esperando, ordens de JOIN, o resto.
    fn rank(&self) -> u8 {
        if self.real_win() {
            0
        } else if matches!(self.check, Check::Better) {
            1
        } else if matches!(self.check, Check::Waiting) {
            2
        } else if self.rw.hint {
            3
        } else {
            4
        }
    }
}

/// Reescritas que já foram medidas de verdade e ganharam, ou que ganham no custo e ainda não
/// foram medidas: o que a faixa de diagnósticos destaca em verde.
pub(super) fn highlighted(alts: &[Alt]) -> impl Iterator<Item = (usize, &Alt)> {
    alts.iter().enumerate().filter(|(_, a)| {
        a.real_win() || (matches!(a.check, Check::Better) && !matches!(a.real, Some(Real::Done { .. })))
    })
}

const CONFIRM: &str = "Isto EXECUTA a consulta atual e as alternativas no servidor, só para medir o tempo (as linhas não são trazidas).\n\nEm tabelas grandes pode demorar e pesar no banco. Continuar?";

async fn measure_once(runner: &Runner, cx: &gpui_kit::AsyncApp, sql: String) -> DbResult<f64> {
    let r = runner.clone();
    let run_id = r.begin_run();
    let answer = cx.background_executor().spawn(async move { r.execute(Some(run_id), Request::Measure { sql }) }).await;
    match answer? {
        Answer::Measure(m) => Ok(m.ms),
        _ => Err(DbError::Explain("Resposta inesperada do servidor.".into())),
    }
}

impl PlanView {
    /// Confere cada reescrita com `EXPLAIN`, uma de cada vez (só o plano, nada é executado).
    pub(super) fn start_validation(&mut self, cx: &mut Context<Self>) {
        let count = self.alts.len();
        if count == 0 {
            return;
        }
        let runner = self.runner.clone();
        self._validate = cx.spawn(async move |this, cx| {
            for k in 0..count {
                let Ok(sql) = this.read_with(cx, |v, _| v.alts[k].rw.sql.clone()) else { return };
                let r = runner.clone();
                let answer =
                    cx.background_executor().spawn(async move { r.execute(None, Request::Explain { sql }) }).await;
                if this.update(cx, |v, cx| v.apply_validation(k, answer, cx)).is_err() {
                    return;
                }
            }
        });
    }

    fn apply_validation(&mut self, k: usize, answer: DbResult<Answer>, cx: &mut Context<Self>) {
        let base = self.plan.total;
        let alt = &mut self.alts[k];
        alt.check = match answer {
            Ok(Answer::Plan(report)) => match plan::parse(&report.plan) {
                Ok(p2) => {
                    alt.before = base;
                    alt.after = p2.total;
                    // hint ignorado pelo servidor (versão antiga, LEFT JOIN que obriga a ordem…)
                    // não é alternativa
                    let check = if alt.rw.hint && !plan::order_applied(&p2, &alt.rw.expect) {
                        Check::Failed
                    } else {
                        match plan::verdict(base, p2.total) {
                            Verdict::Better => Check::Better,
                            Verdict::Flat => Check::Flat,
                        }
                    };
                    alt.report = Some(Arc::new(*report));
                    check
                }
                Err(_) => Check::Failed,
            },
            Ok(_) => Check::Failed,
            Err(_) => Check::Failed,
        };
        cx.notify();
    }

    /// Pergunta antes: medir EXECUTA as consultas.
    pub(super) fn ask_measure(&mut self, ks: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.measuring || ks.is_empty() {
            return;
        }
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (view, ks) = (view.clone(), ks.clone());
            alert
                .title("Medir de verdade?")
                .description(CONFIRM)
                .ok_text("Medir")
                .cancel_text("Cancelar")
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    _ = view.update(cx, |v, cx| v.run_measure(ks.clone(), cx));
                    true
                })
        });
    }

    /// Mede a consulta atual (se ainda não mediu) e depois cada alternativa, uma de cada vez.
    fn run_measure(&mut self, ks: Vec<usize>, cx: &mut Context<Self>) {
        if self.measuring {
            return;
        }
        self.measuring = true;
        self.stop_measure = false;
        let known = match self.base {
            Some(Base::Done(ms)) => Some(ms),
            _ => None,
        };
        if known.is_none() {
            self.base = Some(Base::Running);
        }
        for &k in &ks {
            self.alts[k].real = Some(Real::Running);
        }
        let jobs: Vec<(usize, String)> = ks.iter().map(|&k| (k, self.alts[k].rw.sql.clone())).collect();
        let (runner, base_sql) = (self.runner.clone(), self.report.sql.clone());
        cx.notify();
        self._measure = cx.spawn(async move |this, cx| {
            let mut base_ms = known;
            if base_ms.is_none() {
                match measure_once(&runner, cx, base_sql).await {
                    Ok(ms) => {
                        base_ms = Some(ms);
                        _ = this.update(cx, |v, cx| {
                            v.base = Some(Base::Done(ms));
                            cx.notify();
                        });
                    }
                    Err(e) => {
                        _ = this.update(cx, |v, cx| v.abort_measure(&e, cx));
                        return;
                    }
                }
            }
            let Some(before) = base_ms else { return };
            for (k, sql) in jobs {
                let stop = this.read_with(cx, |v, _| v.stop_measure).unwrap_or(true);
                if stop {
                    _ = this.update(cx, |v, cx| v.abort_measure(&DbError::Cancelled, cx));
                    return;
                }
                match measure_once(&runner, cx, sql).await {
                    Ok(after) => {
                        _ = this.update(cx, |v, cx| {
                            v.alts[k].real = Some(Real::Done { before, after });
                            cx.notify();
                        });
                    }
                    Err(DbError::Cancelled) => {
                        _ = this.update(cx, |v, cx| v.abort_measure(&DbError::Cancelled, cx));
                        return;
                    }
                    Err(e) => {
                        _ = this.update(cx, |v, cx| {
                            v.alts[k].real = Some(Real::Failed(e.to_string()));
                            cx.notify();
                        });
                    }
                }
            }
            _ = this.update(cx, |v, cx| {
                v.measuring = false;
                cx.notify();
            });
        });
    }

    /// A medição parou (cancelada ou com erro na consulta atual): o que estava em andamento volta
    /// ao estado de antes, ou mostra o erro.
    fn abort_measure(&mut self, e: &DbError, cx: &mut Context<Self>) {
        self.measuring = false;
        if matches!(self.base, Some(Base::Running)) {
            self.base = None;
        }
        let cancelled = matches!(e, DbError::Cancelled);
        for alt in &mut self.alts {
            if matches!(alt.real, Some(Real::Running)) {
                alt.real = if cancelled { None } else { Some(Real::Failed(e.to_string())) };
            }
        }
        cx.notify();
    }

    /// "cancelar" no badge "medindo…".
    pub(super) fn cancel_measure(&mut self, cx: &mut Context<Self>) {
        self.stop_measure = true;
        if let crate::tab::runner::CancelAction::Kill(id) = self.runner.request_cancel() {
            let runner = self.runner.clone();
            cx.background_spawn(async move { runner.kill(id) }).detach();
        }
    }

    fn open_alt(&mut self, k: usize, cx: &mut Context<Self>) {
        let Some(report) = self.alts[k].report.clone() else { return };
        cx.emit(PlanEvent::OpenTab { sql: format!("{};\n", format_sql(&self.alts[k].rw.sql)), report: Some(report) });
    }

    /// Quantas sugestões a aba tem (as que o servidor recusou ficam de fora).
    pub(super) fn suggestion_count(&self) -> usize {
        self.alts.iter().filter(|a| a.shown()).count()
    }

    pub(super) fn suggestions(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut order: Vec<usize> = (0..self.alts.len()).filter(|&k| self.alts[k].shown()).collect();
        if order.is_empty() {
            return div()
                .p(px(14.))
                .line_height(px(20.))
                .text_color(p.mut_)
                .child("Nenhuma reescrita ou alternativa de plano se aplica a esta consulta.")
                .child(div().mt(px(10.)).child("O app procura: subquery correlacionada com agregação (vira JOIN), DATE()/YEAR() sobre a coluna (vira faixa), texto comparado com número e, em JOINs, outras ordens de leitura das tabelas. Veja também os diagnósticos acima: índices na coluna de junção, histogramas para estimativas chutadas, OFFSET grande e ORDER BY … LIMIT."))
                .into_any_element();
        }
        order.sort_by_key(|&k| self.alts[k].rank());
        let read_only = plan::is_read_only(&self.report.sql);
        let running = self.alts.iter().any(|a| matches!(a.real, Some(Real::Running)));
        let measurable: Vec<usize> = (0..self.alts.len())
            .filter(|&k| self.alts[k].shown() && self.alts[k].report.is_some() && self.alts[k].real.is_none())
            .collect();
        let count = order.len();
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .mx(px(12.))
            .mt(px(12.))
            .text_size(px(12.5))
            .text_color(p.mut_)
            .child(div().child(format!("{count} sugest{}", if count > 1 { "ões" } else { "ão" })).when_some(
                match self.base {
                    Some(Base::Done(ms)) => Some(ms),
                    _ => None,
                },
                |d, ms| d.child(format!(" · consulta atual: {} de verdade", plan::fmt_ms(ms))),
            ))
            .child(div().flex_1())
            .child(if read_only {
                let off = running || measurable.is_empty();
                let all = measurable.clone();
                button("pv-measure-all", p)
                    .px(px(8.))
                    .py(px(3.))
                    .when(off, |b| b.opacity(0.5).cursor_default())
                    .child("⏱ Medir todas de verdade")
                    .when(!off, |b| {
                        b.on_click(cx.listener(move |v, _, window, cx| v.ask_measure(all.clone(), window, cx)))
                    })
                    .into_any_element()
            } else {
                div().child("Medir só está disponível para SELECT.").into_any_element()
            });
        let orig = format_sql(&self.report.sql);
        let cards: Vec<AnyElement> = order.into_iter().map(|k| self.alt_card(k, &orig, read_only, p, cx)).collect();
        div()
            .child(head)
            .children(cards)
            .child(div().px(px(14.)).pt(px(4.)).pb(px(14.)).text_size(px(12.5)).text_color(p.mut_).child("Os custos são estimativas do otimizador; os tempos reais vêm do EXPLAIN ANALYZE. Confira o resultado da consulta nova antes de trocar a original."))
            .into_any_element()
    }

    fn alt_card(&mut self, k: usize, orig: &str, read_only: bool, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let alt = &self.alts[k];
        let win = alt.real_win();
        let hint = alt.rw.hint;
        let green = Palette::access("green", cx);
        let red = Palette::access("red", cx);
        let badge = |text: String, tone: Option<gpui_kit::Hsla>, filled: bool| {
            let b = div()
                .px(px(8.))
                .rounded(px(10.))
                .border_1()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap();
            match (tone, filled) {
                (Some(c), true) => b.bg(c).border_color(c).text_color(gpui_kit::white()),
                (Some(c), false) => b.bg(p.bg).border_color(c).text_color(c),
                (None, _) => b.bg(p.bg).border_color(p.line).text_color(p.mut_),
            }
            .child(text)
        };
        let check_badge = match &alt.check {
            Check::Waiting => badge("conferindo com EXPLAIN…".into(), None, false),
            Check::Better => badge(
                format!(
                    "custo {} → {} · {}",
                    plan::fmt_n(Some(alt.before)),
                    plan::fmt_n(Some(alt.after)),
                    plan::delta_pct(alt.before, alt.after)
                ),
                Some(green),
                true,
            ),
            _ => badge(
                format!(
                    "{} {} → {}",
                    if hint { "custo estimado" } else { "sem ganho estimado" },
                    plan::fmt_n(Some(alt.before)),
                    plan::fmt_n(Some(alt.after))
                ),
                None,
                false,
            ),
        };
        let real_badge: Option<AnyElement> = match &alt.real {
            None => None,
            Some(Real::Running) => Some(
                div()
                    .flex()
                    .gap(px(4.))
                    .child(badge("medindo…".into(), None, false))
                    .child(
                        div()
                            .id(("pv-mcancel", k))
                            .text_size(px(11.5))
                            .text_color(p.acc)
                            .cursor_pointer()
                            .child("cancelar")
                            .on_click(cx.listener(|v, _, _, cx| v.cancel_measure(cx))),
                    )
                    .into_any_element(),
            ),
            Some(Real::Failed(e)) => {
                Some(badge(format!("não foi possível medir: {e}"), Some(red), false).into_any_element())
            }
            Some(Real::Done { before, after }) => Some(
                badge(
                    format!(
                        "tempo real {} → {} · {}",
                        plan::fmt_ms(*before),
                        plan::fmt_ms(*after),
                        plan::delta_pct(*before, *after)
                    ),
                    if win {
                        Some(green)
                    } else if *after > before * 1.1 {
                        Some(red)
                    } else {
                        None
                    },
                    win,
                )
                .into_any_element(),
            ),
        };
        let note: Option<&str> = match (&alt.check, &alt.real) {
            (Check::Flat, None) if hint => Some(
                "O otimizador estima um custo maior para esta ordem (por isso não a escolheu). Se as estimativas dele estiverem erradas, ela pode ser mais rápida: só a medição real decide.",
            ),
            (Check::Flat, None) => Some(
                "O otimizador não estima ganho, mas as estimativas erram bastante com tabelas derivadas e subqueries. Meça de verdade antes de descartar.",
            ),
            _ => None,
        };
        let sql = format_sql(&alt.rw.sql);
        let accent = if win || matches!(alt.check, Check::Better) { green } else { p.line };
        let faded = matches!(alt.check, Check::Flat) && alt.real.is_none();
        let (title, why, caveat) = (alt.rw.title.clone(), alt.rw.why.clone(), alt.rw.caveat.clone());
        let has_report = alt.report.is_some();
        let measuring_this = matches!(alt.real, Some(Real::Running));
        let sql_copy = format!("{sql};");
        let col = |label: &'static str, body: Div| {
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div().mb(px(4.)).text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(p.mut_).child(label),
                )
                .child(body)
        };
        div()
            .relative()
            .overflow_hidden()
            .m(px(12.))
            .py(px(12.))
            .pl(px(18.))
            .pr(px(14.))
            .rounded(px(8.))
            .border_1()
            .border_color(p.line)
            .bg(p.bg2)
            .child(accent_bar(accent))
            .when(faded, |d| d.opacity(0.8))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .mb(px(6.))
                    .text_size(px(14.))
                    .font_weight(FontWeight::BOLD)
                    .when(hint, |d| {
                        d.child(
                            div()
                                .px(px(5.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(p.acc)
                                .text_color(p.acc)
                                .text_size(px(10.5))
                                .child("ALTERNATIVA DE PLANO"),
                        )
                    })
                    .child(title)
                    .child(check_badge)
                    .children(real_badge),
            )
            .children(note.map(|n| div().mb(px(6.)).text_size(px(12.5)).text_color(p.mut_).child(n)))
            .child(div().mb(px(6.)).text_size(px(12.5)).text_color(p.mut_).child(why))
            .children(caveat.map(|c| div().mb(px(6.)).text_size(px(12.5)).text_color(p.warn).child(format!("⚠ {c}"))))
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .child(col("ATUAL", sql_text(orig, p, cx)))
                    .child(col(if hint { "COM A ORDEM FORÇADA" } else { "SUGERIDA" }, sql_text(&sql, p, cx))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .mt(px(8.))
                    .child({
                        let b = primary(("pv-alt-open", k), p)
                            .px(px(8.))
                            .py(px(3.))
                            .text_size(px(12.))
                            .child("Abrir em nova aba com o plano");
                        if has_report {
                            b.on_click(cx.listener(move |v, _, _, cx| v.open_alt(k, cx)))
                        } else {
                            b.opacity(0.5).cursor_default()
                        }
                    })
                    .child(
                        button(("pv-alt-copy", k), p)
                            .px(px(8.))
                            .py(px(3.))
                            .text_size(px(12.))
                            .child("Copiar")
                            .on_click(cx.listener(move |v, _, _, cx| v.copy_text(sql_copy.clone(), cx))),
                    )
                    .when(has_report && read_only, |d| {
                        d.child({
                            let b = button(("pv-alt-measure", k), p)
                                .px(px(8.))
                                .py(px(3.))
                                .text_size(px(12.))
                                .child("⏱ Medir de verdade");
                            if measuring_this || self.measuring {
                                b.opacity(0.5).cursor_default()
                            } else {
                                b.on_click(cx.listener(move |v, _, window, cx| v.ask_measure(vec![k], window, cx)))
                            }
                        })
                    }),
            )
            .into_any_element()
    }
}
