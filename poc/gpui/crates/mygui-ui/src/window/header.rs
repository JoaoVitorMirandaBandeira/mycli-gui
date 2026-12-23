//! Cabeçalho no visual da v1: ☰, logo, conexão, banco, estado, versão, limite e Executar. É
//! também a barra de título da janela: arrasta a janela, duplo clique maximiza e os botões
//! do sistema (minimizar, maximizar, fechar) ficam na ponta, como o sistema mandar.
use gpui_kit::component::Sizable as _;
use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, Context, Entity, Focusable as _, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, TestSupportExt as _, Window, div, px,
};

use super::MainWindow;
use crate::connection::Status;
use crate::theme::Palette;
use crate::update::Phase;
use crate::widgets::{MenuTrigger, button, kbd, primary, select_box};

/// Altura do cabeçalho da v1 (botões de 30 px + 8 de cada lado).
const HEIGHT: f32 = 46.;

/// Largura aproximada dos botões do sistema (minimizar, maximizar, fechar). A barra já termina
/// onde eles começam; esta largura só entra nas regras de `one_row`.
pub const CONTROLS_WIDTH: f32 = 100.;

/// Largura útil (sem os botões do sistema) a partir da qual tudo cabe numa linha. Abaixo disso,
/// o estado, o limite e o "Executar" vão para uma segunda linha, como na v1.
const ONE_ROW_MIN: f32 = 1000.;

/// Posição dos botões do sistema no macOS (o semáforo, à esquerda): centralizados na altura do
/// cabeçalho (cada botão tem ~14 px). O padrão do `TitleBar` (y = 9) serve a uma barra de 34 px.
pub const MACOS_TRAFFIC_LIGHTS: (f32, f32) = (12., (HEIGHT - 14.) / 2.);

/// Margem esquerda do cabeçalho. No macOS o semáforo fica à esquerda, então o conteúdo começa
/// depois dele, exceto em tela cheia, quando o sistema o esconde.
pub fn start_inset(macos: bool, fullscreen: bool) -> f32 {
    if macos && !fullscreen { 80. } else { 12. }
}

pub fn one_row(width: f32) -> bool {
    width - CONTROLS_WIDTH >= ONE_ROW_MIN
}

pub(super) fn render(
    this: &MainWindow,
    p: &Palette,
    width: f32,
    fullscreen: bool,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    let one_row = one_row(width);
    let conn_entity = this.active_connection(cx);
    let connection = conn_entity.read(cx);
    let (dot, status, color): (_, SharedString, _) = match &connection.status {
        Status::Connecting => (p.mut_, "conectando…".into(), p.mut_),
        Status::Connected { .. } => (p.ok, "conectado".into(), p.mut_),
        Status::Failed(e) => (p.err, e.clone(), p.err),
        Status::NeedsPassword => (p.err, "senha necessária: clique para informar".into(), p.err),
        Status::Denied(_) => (p.err, "acesso negado: clique para informar a senha".into(), p.err),
        Status::SenhaExpirada(_) => (p.err, "senha expirada: clique para trocar".into(), p.err),
        Status::NeedsPassphrase { recusada: false, .. } => {
            (p.err, "frase da chave SSH necessária: clique para informar".into(), p.err)
        }
        Status::NeedsPassphrase { recusada: true, .. } => {
            (p.err, "frase da chave SSH recusada: clique para informar de novo".into(), p.err)
        }
        Status::Disconnected => (p.mut_, "desconectado: clique para conectar".into(), p.mut_),
    };
    let server = match &connection.status {
        // cadeado com o TLS real da sessão (#23); sem validar o certificado ou sem TLS, avisa (#174)
        Status::Connected { version, tls } => match tls.badge(connection.info.ssl_mode) {
            Some(badge) => format!(" · {version} · {badge}"),
            None => format!(" · {version}"),
        },
        _ => String::new(),
    };
    let label = connection.label();
    let environment = crate::tab::protection::environment_color(connection.environment, p)
        .map(|color| (connection.environment.label(), color));
    let db = connection.info.db.clone().unwrap_or_else(|| "(sem banco)".into());
    // falhou ou foi desconectada: o clique no estado (re)conecta
    let failed = matches!(connection.status, Status::Failed(_) | Status::Disconnected);
    let disconnected = connection.is_disconnected();
    let ask_password = connection.status.needs_password();
    let ask_passphrase = connection.status.needs_passphrase();
    let ask_troca = connection.status.needs_troca_senha();
    let via = connection.info.ssh_host.clone();
    let denied_detail = match &connection.status {
        Status::Denied(e) => Some(e.clone()),
        _ => None,
    };
    let troca_motivo = match &connection.status {
        Status::SenhaExpirada(m) => Some(m.clone()),
        _ => None,
    };
    let warning = connection.warning.clone();
    let database_hint = database_hint(connection);
    let running = this.active_tab().read(cx).is_running();
    let mono = Palette::mono(cx);
    let win = cx.entity();

    // Falha de conexão: o texto inteiro vai no tooltip e o clique tenta de novo. Aviso de
    // schema/bancos que falharam aparece no tooltip do ponto.
    let hint: Option<SharedString> = if disconnected {
        Some("Desconectado. Clique para conectar de novo (rodar uma consulta também conecta).".into())
    } else if failed {
        Some(format!("{status}\n\nClique para tentar de novo.").into())
    } else if let Some(motivo) = troca_motivo {
        Some(format!("{motivo}\n\nClique para trocar a senha.").into())
    } else if let Some(detail) = denied_detail {
        Some(format!("{detail}\n\nClique para informar a senha de novo (ela fica só na memória).").into())
    } else if ask_password {
        Some("Esta conexão não guarda a senha. Clique para informar (ela fica só na memória).".into())
    } else if ask_passphrase {
        Some("A chave SSH deste túnel pede frase. Clique para informar (ela pode ir para o cofre do sistema).".into())
    } else {
        warning.map(|w| format!("Conectado, mas faltou ler {w}").into())
    };
    let status_chip = |id: &'static str| {
        let conn = conn_entity.clone();
        let ask_conn = conn_entity.clone();
        let ask_win = win.clone();
        let hint = hint.clone();
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .text_size(px(12.5))
            .text_color(color)
            .when(failed, |d| {
                d.cursor_pointer()
                    .on_click(move |_, _: &mut Window, cx: &mut App| conn.update(cx, |c, cx| c.reload(cx)))
            })
            .when(ask_password, |d| {
                d.cursor_pointer().on_click(move |_, _: &mut Window, cx: &mut App| {
                    let conn = ask_conn.clone();
                    ask_win.update(cx, |w, cx| w.ask_password(conn, true, cx));
                })
            })
            .when(ask_passphrase, |d| {
                let conn = conn_entity.clone();
                let win = win.clone();
                d.cursor_pointer().on_click(move |_, _: &mut Window, cx: &mut App| {
                    let conn = conn.clone();
                    win.update(cx, |w, cx| w.ask_passphrase(conn, true, cx));
                })
            })
            .when(ask_troca, |d| {
                let conn = conn_entity.clone();
                let win = win.clone();
                d.cursor_pointer().on_click(move |_, _: &mut Window, cx: &mut App| {
                    let conn = conn.clone();
                    win.update(cx, |w, cx| w.ask_troca_senha(conn, true, cx));
                })
            })
            .when_some(hint, |d, hint| d.tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx)))
            .child(div().size(px(8.)).rounded_full().bg(dot).flex_none())
    };

    // primeira linha: a barra de título (arrasta, e os botões do sistema à direita)
    let bar = TitleBar::new()
        .h(px(HEIGHT))
        .pl(px(start_inset(cfg!(target_os = "macos"), fullscreen)))
        .bg(p.bg2)
        .border_color(p.line)
        .child(
            // fora do fluxo, até a borda da barra (onde começam os botões do sistema): o conteúdo não empurra os
            // botões para fora da janela
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right(px(0.))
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
                .children(via.map(|dest| via_chip(dest, p)))
                .child(database_menu(&win, &this.db_filter, db, database_hint, p))
                .children(one_row.then(|| status_chip("status").child(div().truncate().child(status.clone()))))
                .children((!one_row).then(|| status_chip("status")))
                .children(
                    environment.map(|(name, color)| div().flex_none().text_size(px(12.)).text_color(color).child(name)),
                )
                .child(div().flex_1())
                .child(version_and_update(this, mono.clone(), &server, true, p, cx))
                .child(
                    button("history", p)
                        .on_click(cx.listener(|this, _, window, cx| this.open_history(window, cx)))
                        .child("Histórico"),
                )
                .child(
                    button("shortcuts", p)
                        .on_click(cx.listener(|this, _, window, cx| this.open_shortcuts(window, cx)))
                        .child("⌨"),
                )
                .child(
                    button("about", p)
                        .on_click(cx.listener(|this, _, window, cx| this.open_about(window, cx)))
                        .child("ⓘ"),
                )
                .child(
                    button("settings", p)
                        .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)))
                        .child("⚙"),
                )
                .children(one_row.then(|| run_button(p, true, running, cx))),
        );

    if one_row {
        return bar.into_any_element();
    }
    // segunda linha, quando não cabe: estado, limite e Executar, quebrando se preciso
    div()
        .flex()
        .flex_col()
        .w_full()
        .child(bar)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px(px(12.))
                .py(px(6.))
                .bg(p.bg2)
                .border_b_1()
                .border_color(p.line)
                .child(status_chip("status-2").child(div().child(status)))
                .child(run_button(p, false, running, cx)),
        )
        .into_any_element()
}

/// "via <destino>" quando a conexão passa por túnel SSH (#29). Curto e com largura máxima, para não
/// empurrar os controles do topo; o nome inteiro aparece no tooltip.
fn via_chip(destino: String, p: &Palette) -> impl IntoElement {
    let texto = via_texto(&destino);
    let inteiro = texto.clone();
    div()
        .id("via-tunel")
        .min_w_0()
        .flex_shrink(1.)
        .max_w(px(VIA_MAX_WIDTH))
        .truncate()
        .text_size(px(12.5))
        .text_color(p.mut_)
        .child(texto)
        .tooltip(move |window, cx| Tooltip::new(inteiro.clone()).build(window, cx))
}

/// Largura máxima do "via" no cabeçalho, em px.
const VIA_MAX_WIDTH: f32 = 150.;

/// O texto do "via" (o destino SSH inteiro; o corte é feito pela largura máxima).
pub fn via_texto(destino: &str) -> String {
    format!("via {destino}")
}

/// "▶ Executar" (vira "■ Cancelar" durante a execução) na aba ativa, de qualquer foco; a dica
/// "Ctrl+↵" só quando a linha tem espaço.
fn run_button(p: &Palette, hint: bool, running: bool, cx: &mut Context<MainWindow>) -> impl IntoElement {
    primary("run", p)
        .debug_selector(|| "executar".into())
        .on_click(cx.listener(move |this, _, window, cx| {
            if running {
                this.cancel_active(window, cx);
            } else {
                this.run_active(window, cx);
            }
        }))
        .child(if running { "■ Cancelar" } else { "▶ Executar" })
        .children((hint && !running).then(|| kbd("Ctrl+↵", true, p, cx)))
        .test_support()
}

/// O que o menu de bancos mostra quando não há bancos para listar.
fn database_hint(c: &crate::connection::Connection) -> SharedString {
    match (&c.status, &c.warning) {
        (Status::Connecting, _) => "carregando bancos…".into(),
        (Status::Failed(_), _) => "sem conexão: clique no estado para tentar de novo".into(),
        (Status::Disconnected, _) => "desconectado: clique no estado para conectar".into(),
        (Status::NeedsPassword | Status::Denied(_), _) => {
            "informe a senha (clique no estado) para listar os bancos".into()
        }
        (Status::NeedsPassphrase { .. }, _) => {
            "informe a frase da chave SSH (clique no estado) para listar os bancos".into()
        }
        (Status::SenhaExpirada(_), _) => "troque a senha expirada (clique no estado) para listar os bancos".into(),
        (_, Some(w)) => format!("não foi possível ler: {w}").into(),
        _ => "nenhum banco visível para este usuário".into(),
    }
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
                .child(if crate::update::uses_installer(pkg) && !crate::update::apt_managed() {
                    format!("↓ Baixar v{}", pkg.version)
                } else {
                    format!("⬆ Atualizar para v{}", pkg.version)
                })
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
    MenuTrigger::new(
        select_box("conn", label, p)
            .min_w(px(120.))
            .max_w(px(260.))
            .flex_shrink(1.)
            .debug_selector(|| "conn-gatilho".into()),
    )
    .dropdown_menu(move |menu, _, cx| {
        let w = win.read(cx);
        let current = w.active_connection(cx).read(cx).alias.clone();
        let items: Vec<_> = w
            .saved()
            .iter()
            .map(|s| (s.alias.clone(), format!("{} — {}:{}", s.alias, s.info.host, s.info.port)))
            .collect();
        let exists = current.as_ref().filter(|c| items.iter().any(|(a, _)| a == *c)).cloned();
        let menu = if items.is_empty() {
            menu.item(PopupMenuItem::label("nenhuma conexão em ~/.myclirc ([alias_dsn])"))
        } else {
            items.into_iter().fold(menu.max_h(px(420.)).scrollable(true), |menu, (alias, text)| {
                let win = win.clone();
                menu.item(PopupMenuItem::new(text).checked(current.as_deref() == Some(&alias)).on_click(
                    move |_, window: &mut Window, cx: &mut App| {
                        win.update(cx, |w, cx| w.choose_alias(&alias, window, cx))
                    },
                ))
            })
        };
        let connected =
            matches!(w.active_connection(cx).read(cx).status, Status::Connected { .. } | Status::Connecting);
        let menu = if connected {
            let off = win.clone();
            let servidor = win.clone();
            menu.separator()
                .item(PopupMenuItem::new("▦ Painel do servidor…").on_click(
                    move |_, window: &mut Window, cx: &mut App| {
                        servidor.update(cx, |w, cx| w.open_server_panel(window, cx))
                    },
                ))
                .separator()
                .item(PopupMenuItem::new("⏏ Desconectar").on_click(move |_, window: &mut Window, cx: &mut App| {
                    off.update(cx, |w, cx| w.disconnect(window, cx))
                }))
        } else {
            menu
        };
        let new = win.clone();
        let map_win = win.clone();
        let menu = menu.item(PopupMenuItem::new("Mapa do banco").on_click(move |_, window, cx| {
            map_win.update(cx, |w, cx| w.open_er_map(window, cx));
        }));
        let schemas_win = win.clone();
        let menu = menu.item(PopupMenuItem::new("Comparar schemas…").on_click(move |_, window, cx| {
            schemas_win.update(cx, |w, cx| w.open_compare(window, cx));
        }));
        let menu = menu.separator().item(PopupMenuItem::new("＋ Nova conexão…").on_click(
            move |_, window: &mut Window, cx: &mut App| {
                new.update(cx, |w, cx| w.open_connection_form(None, window, cx))
            },
        ));
        let import = win.clone();
        let menu = menu.item(
            PopupMenuItem::new("⇩ Importar do DBeaver")
                .on_click(move |_, _: &mut Window, cx: &mut App| import.update(cx, |w, cx| w.import_dbeaver(cx))),
        );
        let import = win.clone();
        let menu = menu.item(
            PopupMenuItem::new("⇩ Importar do Beekeeper Studio")
                .on_click(move |_, _: &mut Window, cx: &mut App| import.update(cx, |w, cx| w.import_beekeeper(cx))),
        );
        let import = win.clone();
        let menu = menu.item(PopupMenuItem::new("⇩ Importar do DataGrip…").on_click(
            move |_, window: &mut Window, cx: &mut App| import.update(cx, |w, cx| w.import_datagrip(window, cx)),
        ));
        // senhas em texto puro no ~/.myclirc (#22): um clique as leva para o cofre do sistema
        let plain = win.read(cx).plain_passwords();
        let menu = if plain > 0 {
            let to_vault = win.clone();
            menu.item(PopupMenuItem::new(format!("🔒 Mover {plain} senha(s) para o cofre do sistema")).on_click(
                move |_, _: &mut Window, cx: &mut App| to_vault.update(cx, |w, cx| w.move_passwords_to_vault(cx)),
            ))
        } else {
            menu
        };
        match exists {
            Some(alias) => {
                let (edit_win, del_win, edit_alias, del_alias) =
                    (win.clone(), win.clone(), alias.clone(), alias.clone());
                menu.item(PopupMenuItem::new(format!("✎ Editar “{alias}”…")).on_click(
                    move |_, window: &mut Window, cx: &mut App| {
                        edit_win.update(cx, |w, cx| w.open_connection_form(Some(edit_alias.clone()), window, cx))
                    },
                ))
                .item(PopupMenuItem::new(format!("🗑 Apagar “{alias}”…")).on_click(
                    move |_, window: &mut Window, cx: &mut App| {
                        del_win.update(cx, |w, cx| w.confirm_delete_connection(del_alias.clone(), window, cx))
                    },
                ))
            }
            None => menu,
        }
    })
}

/// Bancos que combinam com o texto do filtro (sem caixa, em qualquer parte do nome), na ordem do
/// servidor.
pub(super) fn matching_databases<'a>(databases: &'a [String], query: &str) -> Vec<&'a String> {
    let q = query.trim().to_lowercase();
    databases.iter().filter(|d| q.is_empty() || d.to_lowercase().contains(&q)).collect()
}

/// Bancos do servidor (`SHOW DATABASES`) da conexão da aba ativa, com filtro para quem tem muitos.
fn database_menu(
    win: &Entity<MainWindow>,
    filter: &Entity<InputState>,
    db: String,
    empty: SharedString,
    p: &Palette,
) -> impl IntoElement {
    let (win, filter, focus_filter) = (win.clone(), filter.clone(), filter.clone());
    Popover::new("db-picker")
        .anchor(Anchor::TopLeft)
        .appearance(true)
        // ao abrir, o foco vai para o campo de filtro
        .on_open_change(move |open, window, cx| {
            if *open {
                let handle = focus_filter.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
        })
        .trigger(MenuTrigger::new(
            select_box("db", db, p).w(px(200.)).min_w(px(90.)).flex_shrink(1.).debug_selector(|| "db-gatilho".into()),
        ))
        .content(move |state, _, cx| {
            let p = Palette::of(cx);
            let connection = win.read(cx).active_connection(cx);
            let (current, databases) = {
                let c = connection.read(cx);
                (c.info.db.clone(), c.databases.clone())
            };
            let query = filter.read(cx).value().to_string();
            let shown = matching_databases(&databases, &query);
            let popover = cx.entity();
            // a lista tem sempre a mesma forma (a mensagem de vazio entra como filho): trocar a
            // estrutura da lista enquanto se digita tirava o foco do campo de filtro
            let message = if databases.is_empty() {
                Some(empty.clone())
            } else if shown.is_empty() {
                Some(SharedString::from("nenhum banco com esse nome"))
            } else {
                None
            };
            let list = div().id("db-list").max_h(px(320.)).overflow_y_scroll().flex().flex_col();
            let list = match message {
                Some(text) => list.child(div().px(px(8.)).py(px(6.)).text_size(px(13.)).text_color(p.mut_).child(text)),
                None => list.children(shown.into_iter().enumerate().map(|(i, name)| {
                    let (win, filter, popover, pick) = (win.clone(), filter.clone(), popover.clone(), name.clone());
                    let checked = current.as_deref() == Some(name.as_str());
                    div()
                        .id(("db-item", i))
                        .debug_selector(move || format!("db-item-{i}"))
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_size(px(13.))
                        .when(checked, |d| d.font_weight(FontWeight::BOLD))
                        .hover(|d| d.bg(p.bg3))
                        .child(format!("{}{name}", if checked { "✓ " } else { "" }))
                        .on_click(move |_, window: &mut Window, cx: &mut App| {
                            // o popover fecha antes da troca, que mostra o editor e fica com o último mexer no foco
                            popover.update(cx, |s, cx| s.dismiss(window, cx));
                            filter.update(cx, |f, cx| f.set_value("", window, cx));
                            win.update(cx, |w, cx| w.choose_db(&pick, window, cx));
                        })
                })),
            };
            let _ = state;
            div().w(px(260.)).flex().flex_col().gap(px(6.)).child(Input::new(&filter).xsmall()).child(list)
        })
}

#[cfg(test)]
mod tests {
    use super::{CONTROLS_WIDTH, ONE_ROW_MIN, matching_databases, one_row, start_inset};

    #[test]
    fn no_macos_o_conteudo_comeca_depois_do_semaforo() {
        assert!(start_inset(true, false) >= 80.);
        // em tela cheia o sistema esconde os botões; nos outros sistemas eles ficam à direita
        assert_eq!(start_inset(true, true), 12.);
        assert_eq!(start_inset(false, false), 12.);
    }

    #[test]
    fn janela_minima_quebra_em_duas_linhas() {
        assert!(!one_row(640.));
    }

    #[test]
    fn so_cabe_numa_linha_com_largura_suficiente() {
        assert!(one_row(ONE_ROW_MIN + CONTROLS_WIDTH));
        assert!(!one_row(ONE_ROW_MIN + CONTROLS_WIDTH - 1.));
    }

    fn names(list: &[&String]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn database_filter_is_case_insensitive_and_matches_anywhere() {
        let dbs: Vec<String> = ["information_schema", "Vendas_2024", "vendas_2023", "mysql", "sys"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(matching_databases(&dbs, "").len(), 5);
        assert_eq!(matching_databases(&dbs, "   ").len(), 5);
        assert_eq!(names(&matching_databases(&dbs, "VENDAS")), ["Vendas_2024", "vendas_2023"]);
        assert_eq!(names(&matching_databases(&dbs, " 2023 ")), ["vendas_2023"]);
        assert_eq!(names(&matching_databases(&dbs, "sch")), ["information_schema"]);
        assert!(matching_databases(&dbs, "zzz").is_empty());
    }
}
