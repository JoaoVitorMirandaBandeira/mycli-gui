//! Tema com a paleta da v1 (`my-gui/index.html`), claro e escuro, seguindo o sistema.
use std::rc::Rc;

use gpui_kit::component::highlighter::SyntaxColors;
use gpui_kit::component::{ActiveTheme, Theme, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Context, Hsla, SharedString, Window, rgb};

pub fn init(cx: &mut App) {
    ThemeRegistry::global_mut(cx).load_themes_from_str(include_str!("theme.json")).expect("tema my-gui inválido");
    let themes = ThemeRegistry::global(cx).themes();
    let light = themes.get("my-gui Claro").cloned().expect("tema claro");
    let dark = themes.get("my-gui Escuro").cloned().expect("tema escuro");
    let ui_font = system_ui_font(cx);
    Theme::update(cx, |theme| {
        theme.light_theme = light;
        theme.dark_theme = dark;
        if let Some(font) = ui_font {
            theme.font_family = font;
        }
    });
}

/// Troca só a paleta de sintaxe e mantém as variantes claro/escuro do app.
pub(crate) fn set_editor_contrast(high_contrast: bool, cx: &mut App) {
    let themes = ThemeRegistry::global(cx).themes();
    let mut light = themes.get("my-gui Claro").cloned().expect("tema claro");
    let mut dark = themes.get("my-gui Escuro").cloned().expect("tema escuro");
    if high_contrast {
        let [light_syntax, dark_syntax] = high_contrast_syntax();
        for (config, syntax) in [(&mut light, light_syntax), (&mut dark, dark_syntax)] {
            Rc::make_mut(config).highlight.as_mut().expect("destaque de sintaxe").syntax = syntax;
        }
    }
    Theme::update(cx, |theme| {
        theme.light_theme = light;
        theme.dark_theme = dark;
        let current = if theme.is_dark() { theme.dark_theme.clone() } else { theme.light_theme.clone() };
        theme.apply_config(&current);
    });
}

fn high_contrast_syntax() -> [SyntaxColors; 2] {
    serde_json::from_str(include_str!("high-contrast.json")).expect("paleta de alto contraste inválida")
}

/// No Linux o GPUI troca `.SystemUIFont` por "IBM Plex Sans", que quase nunca está instalada: o
/// texto cai numa fonte qualquer e o negrito some. Usa a primeira fonte comum de desktop que
/// existir, como o `system-ui` do navegador faz pelo fontconfig. Nos outros sistemas o GPUI já
/// acha a fonte do sistema.
#[cfg(target_os = "linux")]
fn system_ui_font(cx: &App) -> Option<SharedString> {
    const COMMON: [&str; 6] = ["Noto Sans", "Ubuntu", "Cantarell", "Inter", "DejaVu Sans", "Liberation Sans"];
    let installed = cx.text_system().all_font_names();
    COMMON.into_iter().find(|f| installed.iter().any(|n| n == f)).map(SharedString::from)
}

#[cfg(not(target_os = "linux"))]
fn system_ui_font(_: &App) -> Option<SharedString> {
    None
}

/// Claro ou escuro forçado por `MYGUI_THEME=light|dark` (usado nas capturas de tela).
fn forced() -> Option<ThemeMode> {
    match std::env::var("MYGUI_THEME").as_deref() {
        Ok("light") => Some(ThemeMode::Light),
        Ok("dark") => Some(ThemeMode::Dark),
        _ => None,
    }
}

/// Segue o claro/escuro do sistema, inclusive quando ele muda com o app aberto. A aparência
/// vem da janela: no Linux o portal do sistema responde depois que ela abre.
pub fn follow_system<V: 'static>(window: &mut Window, cx: &mut Context<V>) {
    if let Some(mode) = forced() {
        Theme::change(mode, Some(window), cx);
        return;
    }
    Theme::sync_system_appearance(Some(window), cx);
    cx.observe_window_appearance(window, |_, window, cx| Theme::sync_system_appearance(Some(window), cx)).detach();
}

/// Cores da v1 que o tema do gpui-component não tem.
pub struct Palette {
    pub bg2: Hsla,
    pub bg3: Hsla,
    pub mut_: Hsla,
    pub line: Hsla,
    pub acc: Hsla,
    /// texto sobre `acc`
    pub accfg: Hsla,
    pub sel: Hsla,
    pub ok: Hsla,
    pub err: Hsla,
    pub warn: Hsla,
    pub nul: Hsla,
    pub zebra: Hsla,
    pub fg: Hsla,
    pub bg: Hsla,
    /// Diagrama do plano: fundo dos nós, arestas e arestas quentes (`--pv-*`).
    pub pv_node: Hsla,
    pub pv_edge: Hsla,
    pub pv_hot: Hsla,
}

impl Palette {
    pub fn of(cx: &App) -> Self {
        let c = |light: u32, dark: u32| -> Hsla { rgb(if cx.theme().is_dark() { dark } else { light }).into() };
        Palette {
            bg: c(0xffffff, 0x14171c),
            bg2: c(0xf4f5f7, 0x1b1f26),
            bg3: c(0xe9ebef, 0x262c36),
            fg: c(0x1c2330, 0xe4e8ee),
            mut_: c(0x6b7585, 0x8b95a5),
            line: c(0xd9dde4, 0x2c323c),
            acc: c(0x2f6fed, 0x5b92ff),
            accfg: c(0xffffff, 0x0b1220),
            sel: c(0xdbe7ff, 0x26385e),
            ok: c(0x2e9e5b, 0x4cc38a),
            err: c(0xc62828, 0xff7b72),
            warn: c(0xc77d00, 0xe3a33b),
            nul: c(0x98a1b0, 0x5f6877),
            zebra: c(0xf9fafb, 0x171b21),
            pv_node: c(0xffffff, 0x1e232b),
            pv_edge: c(0xa3abb8, 0x56606f),
            pv_hot: c(0xe79a9a, 0x8f4747),
        }
    }

    /// Fonte mono do tema (DejaVu Sans Mono no Linux, Consolas no Windows, Menlo no macOS),
    /// a mesma que o `ui-monospace` da v1 resolve.
    pub fn mono(cx: &App) -> SharedString {
        cx.theme().mono_font_family.clone()
    }

    /// Fonte da interface (o `system-ui` da v1).
    pub fn ui(cx: &App) -> SharedString {
        cx.theme().font_family.clone()
    }

    /// Cor do tipo de acesso no diagrama do plano (`--a-*` da v1).
    pub fn access(name: &str, cx: &App) -> Hsla {
        let dark = cx.theme().is_dark();
        let v = match (name, dark) {
            ("blue", false) => 0x2f6fed,
            ("blue", true) => 0x4f8bff,
            ("green", false) => 0x23905a,
            ("green", true) => 0x33b073,
            ("yellow", false) => 0xa98a00,
            ("yellow", true) => 0xc9a91a,
            ("orange", false) => 0xdd6f00,
            ("orange", true) => 0xf08a2a,
            ("red", false) => 0xd23a3a,
            ("red", true) => 0xf05a5a,
            (_, false) => 0x6f7a8a,
            (_, true) => 0x7d8797,
        };
        rgb(v).into()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::FontWeight;
    use gpui_kit::component::ThemeSet;
    use gpui_kit::component::highlighter::{HighlightTheme, SyntaxHighlighter};
    use gpui_kit::component::input::Rope;

    use super::*;

    #[test]
    fn sql_keywords_and_table_names_have_distinct_styles() {
        let sql = "INSERT INTO pedidos (id) SELECT 1 FROM `select` JOIN contas ON TRUE; -- comentário";
        let mut highlighter = SyntaxHighlighter::new("sql");
        assert!(highlighter.update(None, &Rope::from_str(sql), None));
        let base: ThemeSet = serde_json::from_str(include_str!("theme.json")).unwrap();
        let standard = base.themes.into_iter().map(|theme| theme.highlight.unwrap().syntax);
        let mut theme = (*HighlightTheme::default_light()).clone();
        for (syntax, high_contrast) in standard.map(|s| (s, false)).chain(high_contrast_syntax().map(|s| (s, true))) {
            theme.style.syntax = syntax;
            let styles = highlighter.styles(&(0..sql.len()), &theme);
            let style =
                |word: &str| styles.iter().find(|(r, _)| &sql[r.clone()] == word).unwrap_or_else(|| panic!("{word}")).1;
            let keyword = style("INSERT");
            assert!(keyword.color.is_some());
            for table in ["pedidos", "`select`", "contas"] {
                let table_style = style(table);
                assert!(table_style.color.is_some(), "{table}");
                assert_ne!(table_style.color, keyword.color, "{table}");
            }
            if high_contrast {
                assert_eq!(keyword.font_weight, Some(FontWeight::BOLD));
            }
        }
    }
}
