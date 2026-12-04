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
use crate::connection::{Connection, LIMITS, Status};
use crate::tab::RunStatement;
use crate::theme::Palette;
use crate::update::Phase;
use crate::widgets::{MenuTrigger, button, kbd, primary, select_box};

/// Altura do cabeçalho da v1 (botões de 30 px + 8 de cada lado).
const HEIGHT: f32 = 46.;

pub(super) fn render(this: &MainWindow, p: &Palette, cx: &mut Context<MainWindow>) -> AnyElement {
    let connection = this.connection.read(cx);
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
    let limit = connection.limit;
    let mono = Palette::mono(cx);
    let conn = this.connection.clone();
    TitleBar::new()
        .h(px(HEIGHT))
        .pl(px(12.))
        .bg(p.bg2)
        .border_color(p.line)
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_2()
                .pr_2()
                .child(
                    button("toggle-side", p).on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))).child("☰"),
                )
                .child(div().text_size(px(15.)).font_weight(FontWeight::BOLD).mr_1().child("my"))
                .child(connection_menu(&conn, label, p))
                .child(database_menu(&conn, db, p))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(color)
                        .child(div().size(px(8.)).rounded_full().bg(dot).flex_none())
                        .child(div().truncate().child(status)),
                )
                .child(div().flex_1())
                .child(version_and_update(this, mono.clone(), &server, p, cx))
                .child(
                    div()
                        .flex_none()
                        .font_family(mono.clone())
                        .text_size(px(12.5))
                        .text_color(p.mut_)
                        .child("linhas máx."),
                )
                .child(limit_menu(&conn, limit, mono, p))
                .child(
                    primary("run", p)
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(RunStatement), cx))
                        .child("▶ Executar")
                        .child(kbd("Ctrl+↵", true, p, cx)),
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
    p: &Palette,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let updater = this.updater().read(cx);
    let note = updater.note.as_ref().map(|n| (n.text.clone(), n.error));
    let version = format!("v{}{server}", env!("CARGO_PKG_VERSION"));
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
                .child(version),
        )
        .children(note)
        .children(action)
        .into_any_element()
}

/// Conexões salvas no `~/.myclirc`; escolher uma reconecta a janela (as abas reconectam na
/// próxima execução).
fn connection_menu(conn: &Entity<Connection>, label: String, p: &Palette) -> impl IntoElement {
    let conn = conn.clone();
    MenuTrigger::new(select_box("conn", label, p).max_w(px(260.))).dropdown_menu(move |menu, _, cx| {
        let c = conn.read(cx);
        if c.saved.is_empty() {
            return menu.item(PopupMenuItem::label("nenhuma conexão em ~/.myclirc ([alias_dsn])"));
        }
        let current = c.alias.clone();
        let items: Vec<_> = c
            .saved
            .iter()
            .map(|s| (s.alias.clone(), format!("{} — {}:{}", s.alias, s.info.host, s.info.port)))
            .collect();
        items.into_iter().fold(menu.max_h(px(420.)).scrollable(true), |menu, (alias, text)| {
            let conn = conn.clone();
            menu.item(
                PopupMenuItem::new(text)
                    .checked(current.as_deref() == Some(&alias))
                    .on_click(move |_, _: &mut Window, cx: &mut App| conn.update(cx, |c, cx| c.switch_to(&alias, cx))),
            )
        })
    })
}

/// Bancos do servidor (`SHOW DATABASES`).
fn database_menu(conn: &Entity<Connection>, db: String, p: &Palette) -> impl IntoElement {
    let conn = conn.clone();
    MenuTrigger::new(select_box("db", db, p).w(px(200.))).dropdown_menu(move |menu, _, cx| {
        let c = conn.read(cx);
        let current = c.info.db.clone();
        let databases = c.databases.clone();
        if databases.is_empty() {
            return menu.item(PopupMenuItem::label("carregando bancos…"));
        }
        databases.iter().fold(menu.max_h(px(420.)).scrollable(true), |menu, db| {
            let (conn, name) = (conn.clone(), db.clone());
            menu.item(
                PopupMenuItem::new(db.clone())
                    .checked(current.as_deref() == Some(db))
                    .on_click(move |_, _: &mut Window, cx: &mut App| conn.update(cx, |c, cx| c.use_db(&name, cx))),
            )
        })
    })
}

/// "linhas máx.": 200, 1000, 5000 ou 20000 por resultado.
fn limit_menu(conn: &Entity<Connection>, limit: usize, mono: SharedString, p: &Palette) -> impl IntoElement {
    let conn = conn.clone();
    let trigger = select_box("limit", limit.to_string(), p).font_family(mono).text_size(px(12.5));
    MenuTrigger::new(trigger).dropdown_menu(move |menu, _, _| {
        LIMITS.iter().fold(menu, |menu, &n| {
            let conn = conn.clone();
            menu.item(
                PopupMenuItem::new(n.to_string())
                    .checked(n == limit)
                    .on_click(move |_, _: &mut Window, cx: &mut App| conn.update(cx, |c, cx| c.set_limit(n, cx))),
            )
        })
    })
}
