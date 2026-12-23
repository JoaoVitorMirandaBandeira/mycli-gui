//! Parte "Claude (MCP)" das Configurações (#41): conecta o my-gui ao Claude Code com `claude mcp add`
//! (e tira com `claude mcp remove`), sempre depois de confirmação, e mostra a atividade do MCP lida do
//! log. Achar o `claude` e checar a entrada rodam em segundo plano, só quando a seção é aberta, e
//! nunca em Snap/Flatpak (lá a seção só copia o comando).
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Local};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Task, div, px,
};
use mygui_ai::claude_mcp::{self, Connect, Registration, TIMEOUT};
use mygui_ai::{Cancel, detect_cli};
use mygui_core::mcp_log::{self, Activity};
use mygui_core::redact::redact;
use mygui_db::applog;

use super::settings::SettingsDialog;
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// O que a tela lê do fim do log: 1 MiB, somando o arquivo atual e o `.1`.
const LOG_BUDGET: u64 = 1024 * 1024;
/// Quantas chamadas aparecem de uma vez (o log pode ter até `mcp_log::MAX_ITEMS`).
const SHOWN: usize = 100;
/// Quanto do SQL aparece em cada item.
const SQL_CHARS: usize = 300;
/// Quanto da mensagem do `claude` aparece.
const MESSAGE_CHARS: usize = 400;

/// Como o my-gui é lançado, para o comando que vai para o Claude Code.
pub(super) struct Launch {
    /// Argumentos do programa (`mygui_update::mcp_program`).
    pub(super) program: Vec<String>,
    /// Pacote de loja com sandbox (Snap ou Flatpak): nele só dá para copiar o comando.
    pub(super) sandbox: Option<&'static str>,
}

/// O que se sabe sobre o `claude` e a entrada, depois da checagem.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Check {
    /// A seção ainda não foi aberta.
    Idle,
    Checking,
    /// Sem `claude` no PATH nem em ~/.local/bin.
    NoCli,
    Found {
        cli: PathBuf,
        registration: Registration,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Connect,
    Disconnect,
}

/// A atividade do MCP lida do log.
pub(super) enum LogView {
    Closed,
    Loading,
    Shown(Vec<Activity>),
    Failed(String),
}

/// Estado da seção nas Configurações.
pub(super) struct McpPart {
    /// A seção está aberta.
    pub(super) open: bool,
    pub(super) check: Check,
    pub(super) launch: Result<Launch, String>,
    /// Ação esperando o "Confirmar".
    pub(super) pending: Option<Action>,
    /// Ação rodando agora.
    pub(super) running: Option<Action>,
    /// Resultado da última ação: (deu certo, texto).
    pub(super) message: Option<(bool, String)>,
    pub(super) log: LogView,
    cancel: Option<Arc<Cancel>>,
    _task: Option<Task<()>>,
    _log: Option<Task<()>>,
}

/// Uma ação com tudo o que ela precisa, pronta para rodar em segundo plano.
enum Job {
    Connect { cli: PathBuf, program: Vec<String> },
    Disconnect { cli: PathBuf },
}

impl Job {
    /// Roda a ação e confere a entrada de novo: (mensagem, estado da entrada).
    fn run(&self, cancel: &Cancel) -> (Result<String, String>, Registration) {
        match self {
            Job::Connect { cli, program } => {
                let result = claude_mcp::connect(cli, program, TIMEOUT, cancel).map(|done| match done {
                    Connect::Added => "Conectado. Abra uma nova sessão do Claude Code para usar o my-gui.".to_string(),
                    Connect::AlreadyRegistered => {
                        "Já existe uma entrada “my-gui” no Claude Code, e ela não foi alterada.".to_string()
                    }
                });
                (result.map_err(|e| e.to_string()), claude_mcp::status(cli, TIMEOUT, cancel))
            }
            Job::Disconnect { cli } => {
                let result = claude_mcp::disconnect(cli, TIMEOUT, cancel)
                    .map(|()| "Desconectado: o my-gui saiu do Claude Code.".to_string());
                (result.map_err(|e| e.to_string()), claude_mcp::status(cli, TIMEOUT, cancel))
            }
        }
    }
}

impl McpPart {
    pub(super) fn new() -> Self {
        Self {
            open: false,
            check: Check::Idle,
            launch: launch(),
            pending: None,
            running: None,
            message: None,
            log: LogView::Closed,
            cancel: None,
            _task: None,
            _log: None,
        }
    }

    /// Para o `claude` que estiver rodando (a janela fechou).
    pub(super) fn stop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self._task = None;
        self._log = None;
    }

    /// Pacote de loja com sandbox (Snap ou Flatpak): dentro dele o app não alcança o `claude`, então a
    /// seção só copia o comando.
    fn sandboxed(&self) -> bool {
        self.launch.as_ref().is_ok_and(|l| l.sandbox.is_some())
    }

    /// Se ao abrir a seção vale checar o `claude` e a entrada: ainda não foi checado e não é sandbox.
    fn needs_check(&self) -> bool {
        self.check == Check::Idle && !self.sandboxed()
    }

    /// Se "Verificar de novo" aparece: não se sabe se o `claude` existe ou se a entrada está certa.
    /// Em sandbox a checagem nunca roda, então o botão não aparece.
    fn can_recheck(&self) -> bool {
        !self.sandboxed()
            && matches!(self.check, Check::NoCli | Check::Found { registration: Registration::Unknown(_), .. })
    }

    /// O `claude` e o programa, se dá para conectar daqui: a entrada não existe, o pacote não é de
    /// loja com sandbox e o executável está no lugar.
    fn connectable(&self) -> Option<(PathBuf, Vec<String>)> {
        let Check::Found { cli, registration: Registration::Absent } = &self.check else { return None };
        let launch = self.launch.as_ref().ok()?;
        let exists = launch.program.first().is_some_and(|p| Path::new(p).is_file());
        (launch.sandbox.is_none() && exists).then(|| (cli.clone(), launch.program.clone()))
    }

    /// O `claude`, se a entrada existe e pode ser tirada. Em pacote de loja com sandbox, a seção só
    /// copia o comando, então nada é tirado daqui.
    fn disconnectable(&self) -> Option<PathBuf> {
        if self.sandboxed() {
            return None;
        }
        match &self.check {
            Check::Found { cli, registration: Registration::Registered } => Some(cli.clone()),
            _ => None,
        }
    }

    fn job(&self, action: Action) -> Option<Job> {
        match action {
            Action::Connect => self.connectable().map(|(cli, program)| Job::Connect { cli, program }),
            Action::Disconnect => self.disconnectable().map(|cli| Job::Disconnect { cli }),
        }
    }
}

/// Como o my-gui é lançado agora (AppImage, `.deb`, Snap, Flatpak…), para o comando do Claude Code.
fn launch() -> Result<Launch, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Não achei o executável do my-gui: {e}"))?;
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    Ok(Launch {
        program: mygui_update::mcp_program(&exe, appimage.as_deref(), appdir.as_deref()),
        sandbox: mygui_update::sandboxed_package(&exe),
    })
}

/// Acha o `claude` e checa a entrada `my-gui` (roda em segundo plano).
fn check_claude(cancel: &Cancel) -> Check {
    let Some(cli) = detect_cli("claude", None) else { return Check::NoCli };
    let registration = claude_mcp::status(&cli, TIMEOUT, cancel);
    Check::Found { cli, registration }
}

/// Lê o fim do log e devolve as chamadas do MCP, as mais novas primeiro (roda em segundo plano).
fn read_activity() -> Result<Vec<Activity>, String> {
    let Some(path) = applog::path() else {
        return Err("Não achei a pasta pessoal (HOME), então não sei onde fica o log.".into());
    };
    let text = applog::read_tail(&path, LOG_BUDGET).map_err(|e| format!("Não consegui ler {}: {e}", path.display()))?;
    Ok(mcp_log::newest_first(text.lines()))
}

/// `AAAA-MM-DDTHH:MM:SSZ` do log como `dd/mm HH:MM:SS` na hora local; sem converter, o texto cru.
fn hora_local(stamp: &str) -> String {
    match DateTime::parse_from_rfc3339(stamp) {
        Ok(utc) => utc.with_timezone(&Local).format("%d/%m %H:%M:%S").to_string(),
        Err(_) => stamp.to_string(),
    }
}

impl SettingsDialog {
    /// Abre ou fecha a seção. Na primeira abertura (fora de Snap/Flatpak), acha o `claude` e checa a
    /// entrada, em segundo plano.
    pub(super) fn toggle_mcp(&mut self, cx: &mut Context<Self>) {
        self.mcp.open = !self.mcp.open;
        if self.mcp.open && self.mcp.needs_check() {
            self.check_mcp(cx);
        }
        cx.notify();
    }

    fn check_mcp(&mut self, cx: &mut Context<Self>) {
        self.mcp.check = Check::Checking;
        let cancel = Arc::new(Cancel::new());
        self.mcp.cancel = Some(cancel.clone());
        let work = cx.background_spawn(async move { check_claude(&cancel) });
        self.mcp._task = Some(cx.spawn(async move |this, cx| {
            let check = work.await;
            _ = this.update(cx, |d, cx| {
                d.mcp.check = check;
                d.mcp.cancel = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn ask_mcp(&mut self, action: Action, cx: &mut Context<Self>) {
        self.mcp.pending = Some(action);
        self.mcp.message = None;
        cx.notify();
    }

    pub(super) fn cancel_ask_mcp(&mut self, cx: &mut Context<Self>) {
        self.mcp.pending = None;
        cx.notify();
    }

    /// Roda a ação confirmada, em segundo plano. Só roda se a entrada ainda estiver no estado que a
    /// tela mostrou; senão, avisa e não faz nada.
    pub(super) fn confirm_mcp(&mut self, cx: &mut Context<Self>) {
        let Some(action) = self.mcp.pending.take() else { return };
        let Some(job) = self.mcp.job(action) else {
            self.mcp.message = Some((false, "Nada foi feito: confira o estado do Claude Code e tente de novo.".into()));
            cx.notify();
            return;
        };
        let cancel = Arc::new(Cancel::new());
        self.mcp.cancel = Some(cancel.clone());
        self.mcp.running = Some(action);
        self.mcp.message = None;
        let work = cx.background_spawn(async move { job.run(&cancel) });
        self.follow_mcp(work, cx);
        cx.notify();
    }

    /// Espera a ação em segundo plano e aplica o resultado; se a janela já fechou, não faz nada.
    fn follow_mcp(&mut self, work: Task<(Result<String, String>, Registration)>, cx: &mut Context<Self>) {
        self.mcp._task = Some(cx.spawn(async move |this, cx| {
            let outcome = work.await;
            _ = this.update(cx, |d, cx| d.finish_mcp(outcome, cx));
        }));
    }

    fn finish_mcp(&mut self, (result, registration): (Result<String, String>, Registration), cx: &mut Context<Self>) {
        self.mcp.running = None;
        self.mcp.cancel = None;
        if let Check::Found { cli, .. } = self.mcp.check.clone() {
            self.mcp.check = Check::Found { cli, registration };
        }
        self.mcp.message = Some(match result {
            Ok(text) => (true, text),
            Err(error) => (false, mcp_log::clip(&redact(&error), MESSAGE_CHARS)),
        });
        cx.notify();
    }

    /// Mostra ou esconde a atividade. Abrir lê o log uma vez; não há atualização periódica.
    pub(super) fn toggle_mcp_log(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.mcp.log, LogView::Closed) {
            self.mcp.log = LogView::Closed;
            self.mcp._log = None;
            cx.notify();
            return;
        }
        self.reread_mcp_log(cx);
    }

    pub(super) fn reread_mcp_log(&mut self, cx: &mut Context<Self>) {
        self.mcp.log = LogView::Loading;
        let work = cx.background_spawn(async { read_activity() });
        self.mcp._log = Some(cx.spawn(async move |this, cx| {
            let read = work.await;
            _ = this.update(cx, |d, cx| {
                d.mcp.log = match read {
                    Ok(items) => LogView::Shown(items),
                    Err(error) => LogView::Failed(error),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// A parte "Claude (MCP)": estado do `claude`, conectar, desconectar, copiar e a atividade.
    pub(super) fn render_mcp(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let label = if self.mcp.open { "Ocultar" } else { "Mostrar" };
        let toggle = button("settings-mcp-toggle", p)
            .py(px(2.))
            .px(px(8.))
            .text_size(px(12.))
            .on_click(cx.listener(|d, _, _, cx| d.toggle_mcp(cx)))
            .child(label);
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(p.fg).child("Claude (MCP)"))
            .child(toggle);
        let mut col = div().flex().flex_col().gap(px(8.)).child(header);
        if self.mcp.open {
            col = col.child(self.render_mcp_body(p, cx));
        }
        col.into_any_element()
    }

    fn render_mcp_body(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut col = div().flex().flex_col().gap(px(8.));
        // em sandbox não há checagem: sem a linha, ela não fica em "Verificando…" para sempre
        if !self.mcp.sandboxed() {
            col = col.child(self.mcp_status_line(p));
        }
        match &self.mcp.launch {
            Err(error) => col = col.child(text_line(error.clone(), p.err)),
            Ok(launch) => {
                if let Some(store) = launch.sandbox {
                    col = col.child(text_line(
                        format!(
                            "Este my-gui veio da {store}: dentro desse pacote o app não alcança o `claude`, que fica fora dele. Dá para copiar o comando e colar no seu terminal, mas não conectar daqui."
                        ),
                        p.warn,
                    ));
                }
                let command = claude_mcp::command_text(&launch.program);
                col = col.child(
                    div().font_family(Palette::mono(cx)).text_size(px(12.)).text_color(p.fg).child(command.clone()),
                );
                col = col.child(self.mcp_buttons(p, command, cx));
            }
        }
        if let Some(action) = self.mcp.pending {
            col = col.child(self.mcp_confirmation(action, p, cx));
        }
        if let Some(action) = self.mcp.running {
            let what = match action {
                Action::Connect => "Conectando ao Claude Code",
                Action::Disconnect => "Desconectando do Claude Code",
            };
            col = col.child(text_line(format!("{what}… (cada passo tem teto de {} s)", TIMEOUT.as_secs()), p.mut_));
        }
        if let Some((ok, text)) = &self.mcp.message {
            col = col.child(text_line(text.clone(), if *ok { p.ok } else { p.err }));
        }
        col = col.child(self.mcp_activity(p, cx));
        col.into_any_element()
    }

    fn mcp_status_line(&self, p: &Palette) -> AnyElement {
        let (color, text) = match &self.mcp.check {
            Check::Idle | Check::Checking => (p.mut_, "Verificando o Claude Code…".to_string()),
            Check::NoCli => (
                p.warn,
                "⚠ “claude” não encontrado no PATH nem em ~/.local/bin/claude. Instale o Claude Code para conectar; “Copiar comando” funciona sem ele.".to_string(),
            ),
            Check::Found { cli, registration: Registration::Registered } => {
                (p.ok, format!("✓ Claude Code em {}. O my-gui já está conectado.", cli.display()))
            }
            Check::Found { cli, registration: Registration::Absent } => {
                (p.ok, format!("✓ Claude Code em {}. O my-gui ainda não está conectado.", cli.display()))
            }
            Check::Found { registration: Registration::Unknown(msg), .. } => (
                p.warn,
                format!("⚠ Não consegui saber se o my-gui está conectado: {}", mcp_log::clip(&redact(msg), MESSAGE_CHARS)),
            ),
        };
        text_line(text, color).into_any_element()
    }

    fn mcp_buttons(&self, p: &Palette, command: String, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.mcp.running.is_some();
        let mut row = div().flex().flex_wrap().items_center().gap_2();
        if !busy && self.mcp.connectable().is_some() {
            row = row.child(
                primary("settings-mcp-connect", p)
                    .py(px(2.))
                    .px(px(8.))
                    .text_size(px(12.))
                    .on_click(cx.listener(|d, _, _, cx| d.ask_mcp(Action::Connect, cx)))
                    .child("Conectar ao Claude Code"),
            );
        }
        if !busy && self.mcp.disconnectable().is_some() {
            row = row.child(
                button("settings-mcp-disconnect", p)
                    .py(px(2.))
                    .px(px(8.))
                    .text_size(px(12.))
                    .on_click(cx.listener(|d, _, _, cx| d.ask_mcp(Action::Disconnect, cx)))
                    .child("Desconectar"),
            );
        }
        // sem saber se o `claude` existe ou se a entrada está certa, a checagem pode ser refeita
        if !busy && self.mcp.can_recheck() {
            row = row.child(
                button("settings-mcp-recheck", p)
                    .py(px(2.))
                    .px(px(8.))
                    .text_size(px(12.))
                    .on_click(cx.listener(|d, _, _, cx| d.check_mcp(cx)))
                    .child("Verificar de novo"),
            );
        }
        row = row.child(
            button("settings-mcp-copy", p)
                .py(px(2.))
                .px(px(8.))
                .text_size(px(12.))
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(command.clone())))
                .child("Copiar comando"),
        );
        let log_label =
            if matches!(self.mcp.log, LogView::Closed) { "Ver atividade do MCP" } else { "Ocultar atividade" };
        row = row.child(
            button("settings-mcp-log", p)
                .py(px(2.))
                .px(px(8.))
                .text_size(px(12.))
                .on_click(cx.listener(|d, _, _, cx| d.toggle_mcp_log(cx)))
                .child(log_label),
        );
        row.into_any_element()
    }

    /// O que o comando libera, antes de rodar, e os botões de confirmar ou cancelar.
    fn mcp_confirmation(&self, action: Action, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (title, command, what) = match action {
            Action::Connect => (
                "Conectar ao Claude Code?",
                self.mcp.launch.as_ref().map(|l| claude_mcp::command_text(&l.program)).unwrap_or_default(),
                "Isso libera ao Claude Code: consultas só de leitura às conexões salvas, sem as de Produção, e abrir SQL numa aba nova do my-gui, sem executar. A entrada é do usuário: vale em todos os projetos.",
            ),
            Action::Disconnect => (
                "Desconectar do Claude Code?",
                "claude mcp remove my-gui --scope user".to_string(),
                "Tira o my-gui do Claude Code (escopo de usuário). As conexões salvas e o my-gui continuam como estão.",
            ),
        };
        div()
            .px(px(10.))
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .bg(p.bg2)
            .border_l_4()
            .border_color(p.acc)
            .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(12.)).text_color(p.fg).child(title))
            .child(div().font_family(Palette::mono(cx)).text_size(px(12.)).text_color(p.fg).child(command))
            .child(text_line(what.to_string(), p.mut_))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        button("settings-mcp-cancel-ask", p)
                            .py(px(2.))
                            .px(px(8.))
                            .text_size(px(12.))
                            .on_click(cx.listener(|d, _, _, cx| d.cancel_ask_mcp(cx)))
                            .child("Cancelar"),
                    )
                    .child(
                        primary("settings-mcp-confirm", p)
                            .py(px(2.))
                            .px(px(8.))
                            .text_size(px(12.))
                            .on_click(cx.listener(|d, _, _, cx| d.confirm_mcp(cx)))
                            .child("Confirmar"),
                    ),
            )
            .into_any_element()
    }

    fn mcp_activity(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        match &self.mcp.log {
            LogView::Closed => div().into_any_element(),
            LogView::Loading => text_line("Lendo o log…".into(), p.mut_).into_any_element(),
            LogView::Failed(error) => text_line(error.clone(), p.err).into_any_element(),
            LogView::Shown(items) => {
                let reread = button("settings-mcp-reread", p)
                    .py(px(2.))
                    .px(px(8.))
                    .text_size(px(12.))
                    .on_click(cx.listener(|d, _, _, cx| d.reread_mcp_log(cx)))
                    .child("Reler");
                let summary = if items.is_empty() {
                    "Nenhuma chamada do MCP no log ainda.".to_string()
                } else {
                    let shown = items.len().min(SHOWN);
                    format!(
                        "{shown} chamada(s) mais novas primeiro, na hora local. “Aceita” quer dizer que passou nas travas do MCP, não que a consulta deu certo."
                    )
                };
                let head = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(p.mut_).child(summary))
                    .child(reread);
                let mut list =
                    div().id("settings-mcp-log").max_h(px(240.)).overflow_y_scroll().flex().flex_col().gap(px(2.));
                for (i, item) in items.iter().take(SHOWN).enumerate() {
                    list = list.child(self.mcp_item(i, item, p, cx));
                }
                div().flex().flex_col().gap(px(6.)).child(head).child(list).into_any_element()
            }
        }
    }

    /// Uma chamada do log. O texto vindo do log é só mostrado; o SQL pode ser copiado, nunca executado.
    fn mcp_item(&self, i: usize, item: &Activity, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let (verdict, verdict_color) = if item.accepted { ("✓ aceita", p.ok) } else { ("✗ recusada", p.err) };
        let connection = item.connection.as_deref().unwrap_or("—");
        let mut row = div()
            .id(("settings-mcp-item", i))
            .flex()
            .flex_col()
            .gap(px(2.))
            .py(px(4.))
            .border_t_1()
            .border_color(p.line)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x(px(6.))
                    .text_size(px(12.5))
                    .child(div().text_color(p.fg).child(format!(
                        "{} · {} · {connection}",
                        hora_local(&item.stamp),
                        item.tool
                    )))
                    .child(div().text_color(verdict_color).child(verdict)),
            );
        if let Some(detail) = &item.detail {
            row = row.child(div().text_size(px(12.)).text_color(p.mut_).child(mcp_log::clip(detail, SQL_CHARS)));
        }
        // copia o SQL quando há; senão, a linha inteira do item. Nunca executa nada.
        let (copied, label) = match &item.sql {
            Some(sql) => {
                row = row.child(
                    div()
                        .font_family(Palette::mono(cx))
                        .text_size(px(12.))
                        .text_color(p.fg)
                        .child(mcp_log::clip(sql, SQL_CHARS)),
                );
                (sql.clone(), "Copiar SQL")
            }
            None => {
                let detail = item.detail.as_deref().map(|d| format!(" · {d}")).unwrap_or_default();
                let line = format!("{} · {} · {connection} · {verdict}{detail}", hora_local(&item.stamp), item.tool);
                (line, "Copiar")
            }
        };
        // o botão fica na linha dele: sem isso, a coluna da lista o estica até a largura toda
        row = row.child(
            div().flex().child(
                button(("settings-mcp-copy-item", i), p)
                    .py(px(2.))
                    .px(px(8.))
                    .text_size(px(12.))
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone())))
                    .child(label),
            ),
        );
        row.into_any_element()
    }
}

fn text_line(text: String, color: Hsla) -> gpui_kit::Div {
    div().text_size(px(12.5)).text_color(color).child(SharedString::from(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(check: Check, sandbox: Option<&'static str>) -> McpPart {
        let mut part = McpPart::new();
        part.check = check;
        part.launch = Ok(Launch { program: vec![std::env::current_exe().unwrap().display().to_string()], sandbox });
        part
    }

    #[test]
    fn conecta_so_se_a_entrada_nao_existe_e_o_pacote_nao_tem_sandbox() {
        let cli = PathBuf::from("/usr/bin/claude");
        let absent = Check::Found { cli: cli.clone(), registration: Registration::Absent };
        assert!(part(absent.clone(), None).connectable().is_some());
        assert!(part(absent.clone(), Some("Snap Store")).connectable().is_none(), "snap só copia");
        let registered = Check::Found { cli: cli.clone(), registration: Registration::Registered };
        assert!(part(registered.clone(), None).connectable().is_none(), "já existe: não substitui");
        let unknown = Check::Found { cli: cli.clone(), registration: Registration::Unknown("x".into()) };
        assert!(part(unknown, None).connectable().is_none(), "sem saber se existe, não altera");
        assert!(part(Check::NoCli, None).connectable().is_none());
    }

    #[test]
    fn desconecta_so_se_a_entrada_existe() {
        let cli = PathBuf::from("/usr/bin/claude");
        let registered = Check::Found { cli: cli.clone(), registration: Registration::Registered };
        assert_eq!(part(registered, None).disconnectable(), Some(cli.clone()));
        let absent = Check::Found { cli: cli.clone(), registration: Registration::Absent };
        assert_eq!(part(absent, None).disconnectable(), None);
        // em Snap/Flatpak a seção só copia o comando: nada é tirado daqui
        let registered = Check::Found { cli, registration: Registration::Registered };
        assert_eq!(part(registered, Some("Flatpak")).disconnectable(), None);
    }

    #[test]
    fn snap_e_flatpak_nao_checam_nem_oferecem_verificar_de_novo() {
        let cli = PathBuf::from("/usr/bin/claude");
        // fora de sandbox, a primeira abertura checa; em Snap/Flatpak não checa
        assert!(part(Check::Idle, None).needs_check());
        assert!(!part(Check::Idle, Some("Snap Store")).needs_check());
        assert!(!part(Check::Idle, Some("Flatpak")).needs_check());
        // já checado: não checa de novo sozinho
        let absent = Check::Found { cli: cli.clone(), registration: Registration::Absent };
        assert!(!part(absent, None).needs_check());
        // o botão "Verificar de novo" só aparece fora de sandbox, quando a checagem não deu certeza
        let unknown = Check::Found { cli, registration: Registration::Unknown("x".into()) };
        assert!(part(unknown.clone(), None).can_recheck());
        assert!(!part(unknown, Some("Flatpak")).can_recheck());
        assert!(part(Check::NoCli, None).can_recheck());
        assert!(!part(Check::NoCli, Some("Snap Store")).can_recheck());
    }

    #[test]
    fn hora_local_mantem_o_texto_quando_nao_le() {
        assert_eq!(hora_local("texto qualquer"), "texto qualquer");
        assert_eq!(hora_local("2026-12-22T10:00:00Z").len(), "dd/mm HH:MM:SS".len());
    }
}
