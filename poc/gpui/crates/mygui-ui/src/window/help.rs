//! Modais de ajuda: lista de atalhos (F1 e botão ⌨) e "Sobre" (botão ⓘ), como na v1.
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, FontWeight, InteractiveElement as _, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, Task, Window, div, px,
};

use super::MainWindow;
use crate::theme::Palette;
use crate::widgets::{button, kbd};

/// Repositório do projeto (links do "Sobre").
const REPO_URL: &str = "https://github.com/JoaoVitorMirandaBandeira/mycli-gui";

/// Quem contribuiu: (nome, usuário no GitHub). É o que o "Sobre" mostra sem rede; com rede, a
/// lista vem do GitHub (`Contributors`) e estes nomes poupam consultas à API.
const CONTRIBUTORS: [(&str, &str); 3] = [
    ("João Vitor Miranda Bandeira", "JoaoVitorMirandaBandeira"),
    ("Pedro Lucas Lopes de Oliveira", "PedroLLOliveira"),
    ("Renan Filgueiras", "renan-f"),
];

/// Atalhos por grupo. Cada tecla alternativa fica separada por " / ".
const SHORTCUTS: [(&str, &[(&str, &str)]); 5] = [
    (
        "Executar",
        &[
            ("Executar seleção ou consulta sob o cursor", "Ctrl+Enter / F5"),
            ("Executar o script inteiro", "Ctrl+Shift+Enter"),
            ("Cancelar execução", "Esc"),
            ("Plano de execução visual (não executa)", "Ctrl+E"),
            ("Sugestões de tabela/coluna", "Ctrl+Espaço"),
        ],
    ),
    (
        "Abas",
        &[
            ("Nova aba", "Ctrl+T / Alt+N"),
            ("Fechar aba", "Ctrl+W / Alt+W"),
            ("Reabrir aba fechada", "Ctrl+Shift+T"),
            ("Próxima / anterior", "Ctrl+Tab / Ctrl+Shift+Tab"),
            ("Ir para a aba 1…8 (9 = última)", "Ctrl+1…9"),
            ("Voltar na navegação de FK", "Alt+←"),
        ],
    ),
    (
        "Editor",
        &[
            ("Formatar SQL", "Ctrl+Shift+F"),
            ("Comentar/descomentar linha", "Ctrl+/"),
            ("Gerar SQL com IA (campo junto do editor; só com o assistente ligado)", "Ctrl+I"),
            ("Perguntar ao resultado com IA (linhas da grade; pede permissão por conexão)", "Paleta ou ✨ Perguntar…"),
            ("Desfazer / refazer", "Ctrl+Z / Ctrl+Shift+Z"),
        ],
    ),
    (
        "Resultados",
        &[
            ("Buscar na grade", "Ctrl+F"),
            ("Estender seleção na grade", "Shift+clique / Shift+setas"),
            ("Adicionar linha", "Alt+Insert"),
            ("Salvar linha nova na grade", "Ctrl+S"),
        ],
    ),
    (
        "Geral",
        &[
            ("Ir para objetos e conexões", "Ctrl+P"),
            ("Paleta de comandos", "Ctrl+Shift+P"),
            ("Busca difusa no histórico", "Ctrl+R"),
            ("Salvar consulta em arquivo", "Ctrl+Shift+S"),
            ("Histórico de consultas", "Alt+H"),
            ("Esta ajuda", "F1"),
            ("Copiar valor de uma célula", "Ctrl+clique"),
            ("Abrir FK em nova aba", "Ctrl+clique no ↗"),
        ],
    ),
];

impl MainWindow {
    /// F1 e o botão ⌨.
    pub fn open_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.open_dialog(cx, |dialog, _, cx| {
            let p = Palette::of(cx);
            let groups = SHORTCUTS.iter().map(|(group, rows)| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(div().mt(px(6.)).font_weight(FontWeight::SEMIBOLD).text_color(p.mut_).child(*group))
                    .children(rows.iter().map(|(what, keys)| {
                        div().flex().justify_between().gap_3().child(div().child(*what)).child(
                            div()
                                .flex()
                                .flex_none()
                                .gap(px(4.))
                                .children(keys.split(" / ").map(|k| kbd(k.to_string(), false, &p, cx))),
                        )
                    }))
            });
            dialog
                .title("Atalhos de teclado")
                .w(px(560.))
                .child(div().id("shortcuts").max_h(px(480.)).overflow_y_scroll().children(groups))
        });
    }

    /// Botão ⓘ: versão, contribuintes e licença.
    pub fn open_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let people = self.contributors.get_or_insert_with(|| cx.new(|_| Contributors::new())).clone();
        people.update(cx, |c, cx| c.refresh(cx));
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            dialog
                .title(format!("my-gui v{}", env!("CARGO_PKG_VERSION")))
                .w(px(480.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child("Cliente MySQL leve em janela, em cima do mycli.")
                        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(p.mut_).child("Contribuintes"))
                        .child(people.clone())
                        .child(
                            div()
                                .mt(px(6.))
                                .text_size(px(12.5))
                                .text_color(p.mut_)
                                .flex()
                                .flex_wrap()
                                .gap(px(4.))
                                .child("Software livre sob a licença")
                                .child(link(
                                    "license".into(),
                                    "GPL-3.0".into(),
                                    format!("{REPO_URL}/blob/main/LICENSE"),
                                    &p,
                                ))
                                .child(", sem nenhuma garantia."),
                        )
                        .child(link("repo".into(), "Repositório no GitHub".into(), REPO_URL.into(), &p)),
                )
                .footer(
                    div().flex().justify_end().child(
                        button("about-close", &p).child("Fechar").on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
                )
        });
    }
}

fn link(id: ElementId, text: String, url: String, p: &Palette) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .text_color(p.acc)
        .hover(|s| s.underline())
        .on_click(move |_, _, cx: &mut App| cx.open_url(&url))
        .child(text)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fetch {
    Idle,
    Running,
    Done,
}

/// Contribuintes do "Sobre": começa com `CONTRIBUTORS` e troca pela lista do GitHub quando ela
/// chega. Busca uma vez por execução; se falhar (sem rede, limite da API), fica a lista fixa e
/// a próxima abertura tenta de novo.
pub(super) struct Contributors {
    /// (nome, login), na ordem em que aparecem.
    people: Vec<(String, String)>,
    fetch: Fetch,
    _task: Task<()>,
}

impl Contributors {
    fn new() -> Self {
        let people = CONTRIBUTORS.iter().map(|(name, gh)| ((*name).to_owned(), (*gh).to_owned())).collect();
        Contributors { people, fetch: Fetch::Idle, _task: Task::ready(()) }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.fetch != Fetch::Idle {
            return;
        }
        self.fetch = Fetch::Running;
        let work = cx.background_spawn(async move { mygui_update::contributors::fetch(&CONTRIBUTORS) });
        self._task = cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |c, cx| {
                c.fetch = match result {
                    Ok(people) if !people.is_empty() => {
                        c.people =
                            people.into_iter().map(|p| (p.name.unwrap_or_else(|| p.login.clone()), p.login)).collect();
                        Fetch::Done
                    }
                    Ok(_) => Fetch::Done,
                    Err(e) => {
                        eprintln!("não foi possível buscar os contribuintes no GitHub: {e}");
                        Fetch::Idle
                    }
                };
                cx.notify();
            });
        });
    }
}

impl Render for Contributors {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        div().flex().flex_col().gap(px(8.)).children(self.people.iter().enumerate().map(|(i, (name, gh))| {
            div().flex().justify_between().child(div().child(name.clone())).child(link(
                ("person", i).into(),
                format!("@{gh}"),
                format!("https://github.com/{gh}"),
                &p,
            ))
        }))
    }
}
