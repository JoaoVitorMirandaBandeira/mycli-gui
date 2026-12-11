//! O editor SQL: destaque (tree-sitter), autocomplete e recolhimento pelas regras da v1.
mod completion;

pub use completion::SqlCompletion;

use std::collections::HashMap;

use gpui_kit::component::input::{EditorState, Enter, FoldRange, IndentInline};
use gpui_kit::{App, Div, Entity, Focusable as _, Global, InteractiveElement as _};
use mygui_core::sql::Document;
use mygui_db::state_file;
use serde_json::Value;

pub(crate) const ACCEPT_WITH_TAB: &str = "sqlAutocompleteTab";
pub(crate) const HIGH_CONTRAST: &str = "sqlHighContrast";

pub(crate) const AUTO_ALIAS: &str = "sqlAutoAlias";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum AliasStyle {
    #[default]
    Off,
    WithAs,
    WithoutAs,
}

impl AliasStyle {
    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WithAs => "with_as",
            Self::WithoutAs => "without_as",
        }
    }

    fn from_doc(doc: &Value) -> Self {
        match state_file::pref(doc, AUTO_ALIAS).and_then(Value::as_str) {
            Some("with_as") => Self::WithAs,
            Some("without_as") => Self::WithoutAs,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Preferences {
    pub accept_with_tab: bool,
    pub high_contrast: bool,
    pub auto_alias: AliasStyle,
}

impl Global for Preferences {}

impl Preferences {
    pub fn of(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    pub fn from_doc(doc: &Value) -> Self {
        Self {
            accept_with_tab: state_file::pref_flag(doc, ACCEPT_WITH_TAB),
            high_contrast: state_file::pref_flag(doc, HIGH_CONTRAST),
            auto_alias: AliasStyle::from_doc(doc),
        }
    }
}

/// Intercepta as ações antes do editor. O menu continua a usar sua seleção e sua lógica de
/// inserção, e a indentação e a quebra de linha seguem pelo caminho nativo.
pub(crate) fn completion_keys(container: Div, editor: &Entity<EditorState>) -> Div {
    let tab_editor = editor.clone();
    let enter_editor = editor.clone();
    container
        .capture_action(move |_: &IndentInline, window, cx| {
            let state = tab_editor.read(cx);
            if Preferences::of(cx).accept_with_tab
                && state.focus_handle(cx).is_focused(window)
                && state.completion_menu_state().open
            {
                let accepted = tab_editor.update(cx, |state, cx| {
                    state.route_overlay_action(Box::new(Enter { secondary: false, shift: false }), window, cx)
                });
                if accepted {
                    cx.stop_propagation();
                }
            }
        })
        .capture_action(move |action: &Enter, window, cx| {
            let state = enter_editor.read(cx);
            if action.secondary || !state.focus_handle(cx).is_focused(window) || !state.completion_menu_state().open {
                return;
            }
            if Preferences::of(cx).accept_with_tab {
                enter_editor.update(cx, |state, cx| state.dismiss_completion_overlay(cx));
            } else if enter_editor
                .update(cx, |state, cx| state.route_overlay_action(Box::new(action.clone()), window, cx))
            {
                cx.stop_propagation();
            }
        })
}

/// O que o editor tira do texto a cada mudança: as setas de recolher e, se o script não dá para
/// dividir em instruções (rotina sem `DELIMITER`, por exemplo), a mensagem do erro.
pub struct Analysis {
    pub folds: Vec<FoldRange>,
    pub error: Option<String>,
}

/// Lê o texto uma vez só para as duas coisas.
pub fn analyze(text: &str) -> Analysis {
    let doc = Document::new(text);
    let error = doc.error().map(|e| e.0.clone());
    let Some(folds) = doc.folds() else { return Analysis { folds: vec![], error } };
    let line = |pos: usize| doc.line_starts.partition_point(|&s| s <= pos) - 1;
    let mut folds: Vec<FoldRange> = folds
        .iter()
        .map(|(&from, &(_, to))| (line(from), line(to.saturating_sub(1).max(from))))
        .filter(|(a, b)| b > a)
        .map(|(a, b)| FoldRange::new(a, b))
        .collect();
    folds.sort_by_key(|r| r.start_line);
    Analysis { folds, error }
}

/// Setas de recolher pelas regras da v1 (`tests/spec/fold.json`): uma por instrução de várias
/// linhas. O GPUI recolhe por linha inteira; o CodeMirror da v1, até o `;`.
pub fn fold_ranges(text: &str) -> Vec<FoldRange> {
    analyze(text).folds
}

fn from_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:from|join|update|into)\s+`?(\w+)`?(?:\s+(?:as\s+)?`?(\w+)`?)?")
            .expect("regex do FROM")
    })
}

/// alias → tabela, tirado do SQL (`FROM clientes c`, `JOIN pedidos AS p`). O diagrama mostra o
/// nome real da tabela e o alias ao lado, como a v1.
pub fn table_aliases(sql: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for c in from_re().captures_iter(sql) {
        if let Some(alias) = c.get(2) {
            let alias = alias.as_str();
            if !matches!(
                alias.to_lowercase().as_str(),
                "where" | "on" | "using" | "set" | "join" | "left" | "right" | "inner" | "group" | "order" | "limit"
            ) {
                out.insert(alias.to_lowercase(), c[1].to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use gpui_kit::component::input::Editor;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Context, IntoElement, ParentElement, Render, Styled, TestAppContext, Window, WindowOptions,
        div,
    };
    use lsp_types::CompletionItem;

    struct TestEditor(Entity<EditorState>);

    impl Render for TestEditor {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            completion_keys(div(), &self.0).size_full().child(Editor::new(&self.0))
        }
    }

    #[gpui_kit::test]
    fn completion_key_preserves_newline_and_indentation(cx: &mut TestAppContext) {
        let (window, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| TestEditor(cx.new(|cx| EditorState::new(window, cx).language("sql"))))
            })
            .unwrap()
        });
        let editor = cx.read(|cx| view.read(cx).0.clone());
        cx.update_window(window, |_, window, cx| {
            window.activate_window();
            editor.update(cx, |state, cx| state.focus(window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        for (tab_preferred, menu_open, key, expected) in [
            (false, true, "enter", "SELECT"),
            (false, true, "tab", "  "),
            (true, true, "tab", "SELECT"),
            (true, true, "enter", "\n"),
            (true, false, "tab", "  "),
            (true, false, "enter", "\n"),
        ] {
            cx.update_window(window, |_, window, cx| {
                cx.set_global(Preferences { accept_with_tab: tab_preferred, ..Default::default() });
                editor.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                    if menu_open {
                        state.present_completion_items(
                            0,
                            "",
                            vec![CompletionItem { label: "SELECT".into(), ..Default::default() }],
                            cx,
                        );
                    }
                });
                window.render_frame(cx);
            })
            .unwrap();
            cx.simulate_keystrokes(window, key);
            assert_eq!(
                cx.read(|cx| editor.read(cx).value()).as_ref(),
                expected,
                "Tab preferido: {tab_preferred}, menu aberto: {menu_open}, tecla: {key}",
            );
        }
    }

    #[test]
    fn aliases_from_sql() {
        let a = table_aliases("SELECT * FROM clientes c JOIN pedidos AS p ON p.cliente_id = c.id WHERE 1");
        assert_eq!(a.get("c").map(String::as_str), Some("clientes"));
        assert_eq!(a.get("p").map(String::as_str), Some("pedidos"));
        assert!(table_aliases("SELECT * FROM entregas WHERE id = 1").is_empty());
    }

    #[test]
    fn rotina_sem_delimiter_marca_erro_e_sem_recolher() {
        let a = analyze("CREATE PROCEDURE p() BEGIN\n  SELECT 1;\nEND;");
        assert!(a.error.as_deref().is_some_and(|e| e.contains("DELIMITER")), "{:?}", a.error);
        assert!(a.folds.is_empty());
    }

    #[test]
    fn script_valido_nao_tem_erro() {
        assert_eq!(analyze("select 1;\nselect\n  2\nfrom t;").error, None);
        let a = analyze("DELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; END$$\nDELIMITER ;");
        assert_eq!(a.error, None);
        assert_eq!(analyze("").error, None);
    }

    #[test]
    fn one_fold_per_multiline_statement() {
        let r = fold_ranges("select 1;\nselect\n  2\nfrom t;\nselect 3;");
        assert_eq!(r.iter().map(|f| (f.start_line, f.end_line)).collect::<Vec<_>>(), vec![(1, 3)]);
    }
}
