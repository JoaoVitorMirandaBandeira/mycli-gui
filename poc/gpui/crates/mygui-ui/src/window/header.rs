//! Cabeçalho no visual da v1: ☰, logo, conexão, banco, estado, versão, limite e Executar. É
//! também a barra de título da janela: arrasta a janela, duplo clique maximiza e os botões
//! do sistema (minimizar, maximizar, fechar) ficam na ponta, como o sistema mandar.
use gpui_kit::component::TitleBar;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use super::MainWindow;
use crate::connection::{LIMITS, Status};
use crate::tab::RunStatement;
use crate::theme::Palette;
use crate::update::Phase;
use crate::widgets::{MenuTrigger, button, kbd, primary, select_box};

/// Altura do cabeçalho da v1 (botões de 30 px + 8 de cada lado).
const HEIGHT: f32 = 46.;

/// O que cabe na barra com a janela nesta largura. Abaixo de cada limite, o item some (os
/// botões do sistema e "Executar" ficam sempre).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    /// "linhas máx." como rótulo antes do seletor.
    pub limit_label: bool,
    /// Texto do estado ("conectado", a mensagem de erro); o ponto colorido sempre fica.
    pub status_text: bool,
    /// Número da versão ao lado do botão de atualizar.
    pub version: bool,
    /// Dica "Ctrl+↵" dentro do botão Executar.
    pub run_hint: bool,
}

/// Espaço reservado à direita para os botões do sistema (minimizar, maximizar, fechar).
pub const CONTROLS_WIDTH: f32 = 120.;

/// Regras de largura da barra, pelo espaço que sobra depois dos botões do sistema. Com a janela
/// mínima de 640, só o essencial fica.
pub fn fit(width: f32) -> Fit {
    let avail = width - CONTROLS_WIDTH;
    Fit { limit_label: avail >= 1100., status_text: avail >= 960., version: avail >= 820., run_hint: avail >= 760. }
}

pub(super) fn render(this: &MainWindow, p: &Palette, width: f32, cx: &mut Context<MainWindow>) -> AnyElement {
    let fit = fit(width);
    let conn_entity = this.active_connection(cx);
    let connection = conn_entity.read(cx);
    let (dot, status, color): (_, SharedString, _) = match &connection.status {
        Status::Connecting => (p.mut_, "conectando…".into(), p.mut_),
        Status::Connected { .. } => (p.ok, "conectado".into(), p.mut_),
        Status::Failed(e) => (p.err, e.clone(), p.err),
    };
    let server = match &connection.status {
        Status::Connected { version } => format!(" · MySQL {version}"),
        _ => String::new(),
    };
    let label = connection.label();
    let db = connection.info.db.clone().unwrap_or_else(|| "(sem banco)".into());
    let limit = this.active_tab().read(cx).limit;
    let mono = Palette::mono(cx);
    let win = cx.entity();
    TitleBar::new()
        .h(px(HEIGHT))
        .pl(px(12.))
        .bg(p.bg2)
        .border_color(p.line)
        .child(
            // fora do fluxo e parado antes dos botões do sistema: o conteúdo não tem como
            // empurrar os botões para fora da janela, e o excesso é cortado
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right(px(CONTROLS_WIDTH))
                .flex()
                .overflow_hidden()
                .items_center()
                .gap_2()
                .pr_2()
                .child(
                    button("toggle-side", p).on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))).child("☰"),
                )
                .child(div().text_size(px(15.)).font_weight(FontWeight::BOLD).mr_1().child("my"))
                .child(connection_menu(&win, label, p))
                .child(database_menu(&win, db, p))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(color)
                        .child(div().size(px(8.)).rounded_full().bg(dot).flex_none())
                        .children(fit.status_text.then(|| div().truncate().child(status))),
                )
                .child(div().flex_1())
                .child(version_and_update(this, mono.clone(), &server, fit.version, p, cx))
                .children(fit.limit_label.then(|| {
                    div()
                        .flex_none()
                        .font_family(mono.clone())
                        .text_size(px(12.5))
                        .text_color(p.mut_)
                        .child("linhas máx.")
                }))
                .child(limit_menu(&win, limit, mono, p))
                .child(
                    primary("run", p)
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(RunStatement), cx))
                        .child("▶ Executar")
                        .children(fit.run_hint.then(|| kbd("Ctrl+↵", true, p, cx))),
                ),
        )
        .into_any_element()
}

/// Versão (clique = checar atualização), recado da checagem e o botão de atualizar quando há
/// pacote mais novo para este canal.
fn version_and_update(
    this: &MainWindow,
    mono: SharedString,
    server: &str,
    show_version: bool,
    p: &Palette,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let updater = this.updater().read(cx);
    let note = updater.note.as_ref().map(|n| (n.text.clone(), n.error));
    let version = format!("v{}{server}", env!("CARGO_PKG_VERSION"));
    let version = show_version.then_some(version);
    let action = match &updater.phase {
        Phase::Available(pkg) => Some(
            primary("update", p)
                .text_size(px(12.5))
                .on_click(cx.listener(|this, _, window, cx| this.request_update(window, cx)))
                .child(format!("⬆ Atualizar para v{}", pkg.version))
                .into_any_element(),
        ),
        Phase::Installing(label) => Some(div().text_size(px(12.5)).text_color(p.mut_).child(*label).into_any_element()),
        Phase::Idle => None,
    };
    let note = note.map(|(text, error)| {
        div()
            .max_w(px(220.))
            .min_w_0()
            .text_size(px(12.5))
            .text_color(if error { p.err } else { p.mut_ })
            .truncate()
            .child(text)
            .into_any_element()
    });
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .id("version")
                .cursor_pointer()
                .font_family(mono)
                .text_size(px(12.5))
                .text_color(p.mut_)
                .on_click(cx.listener(|this, _, _, cx| this.check_updates(cx)))
                .children(version),
        )
        .children(note)
        .children(action)
        .into_any_element()
}

/// Conexões salvas no `~/.myclirc`: a aba ativa passa para a escolhida (no último banco dela).
fn connection_menu(win: &Entity<MainWindow>, label: String, p: &Palette) -> impl IntoElement {
    let win = win.clone();
    MenuTrigger::new(select_box("conn", label, p).max_w(px(260.))).dropdown_menu(move |menu, _, cx| {
        let w = win.read(cx);
        if w.saved().is_empty() {
            return menu.item(PopupMenuItem::label("nenhuma conexão em ~/.myclirc ([alias_dsn])"));
        }
        let current = w.active_connection(cx).read(cx).alias.clone();
        let items: Vec<_> = w
            .saved()
            .iter()
            .map(|s| (s.alias.clone(), format!("{} — {}:{}", s.alias, s.info.host, s.info.port)))
            .collect();
        items.into_iter().fold(menu.max_h(px(420.)).scrollable(true), |menu, (alias, text)| {
            let win = win.clone();
            menu.item(
                PopupMenuItem::new(text).checked(current.as_deref() == Some(&alias)).on_click(
                    move |_, _: &mut Window, cx: &mut App| win.update(cx, |w, cx| w.choose_alias(&alias, cx)),
                ),
            )
        })
    })
}

/// Bancos do servidor (`SHOW DATABASES`) da conexão da aba ativa.
fn database_menu(win: &Entity<MainWindow>, db: String, p: &Palette) -> impl IntoElement {
    let win = win.clone();
    MenuTrigger::new(select_box("db", db, p).w(px(200.))).dropdown_menu(move |menu, _, cx| {
        let c = win.read(cx).active_connection(cx);
        let c = c.read(cx);
        let current = c.info.db.clone();
        let databases = c.databases.clone();
        if databases.is_empty() {
            return menu.item(PopupMenuItem::label("carregando bancos…"));
        }
        databases.iter().fold(menu.max_h(px(420.)).scrollable(true), |menu, db| {
            let (win, name) = (win.clone(), db.clone());
            menu.item(
                PopupMenuItem::new(db.clone())
                    .checked(current.as_deref() == Some(db))
                    .on_click(move |_, _: &mut Window, cx: &mut App| win.update(cx, |w, cx| w.choose_db(&name, cx))),
            )
        })
    })
}

/// "linhas máx.": 200, 1000, 5000 ou 20000 por resultado.
fn limit_menu(win: &Entity<MainWindow>, limit: usize, mono: SharedString, p: &Palette) -> impl IntoElement {
    let win = win.clone();
    let trigger = select_box("limit", limit.to_string(), p).font_family(mono).text_size(px(12.5));
    MenuTrigger::new(trigger).dropdown_menu(move |menu, _, _| {
        LIMITS.iter().fold(menu, |menu, &n| {
            let win = win.clone();
            menu.item(
                PopupMenuItem::new(n.to_string())
                    .checked(n == limit)
                    .on_click(move |_, _: &mut Window, cx: &mut App| win.update(cx, |w, cx| w.choose_limit(n, cx))),
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{CONTROLS_WIDTH, fit};

    #[test]
    fn largura_minima_do_app_mantem_o_essencial() {
        let f = fit(640.);
        assert!(!f.limit_label && !f.status_text && !f.version && !f.run_hint);
    }

    #[test]
    fn cada_item_some_em_ordem_ao_estreitar() {
        let full = 1100. + CONTROLS_WIDTH;
        assert!(fit(full).limit_label && fit(full).status_text && fit(full).version && fit(full).run_hint);
        assert!(!fit(full - 1.).limit_label && fit(full - 1.).status_text);
        assert!(!fit(960. + CONTROLS_WIDTH - 1.).status_text && fit(960. + CONTROLS_WIDTH).status_text);
        assert!(!fit(820. + CONTROLS_WIDTH - 1.).version && fit(820. + CONTROLS_WIDTH).version);
        assert!(!fit(760. + CONTROLS_WIDTH - 1.).run_hint && fit(760. + CONTROLS_WIDTH).run_hint);
    }
}
