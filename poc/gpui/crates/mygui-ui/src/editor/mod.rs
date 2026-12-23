//! O editor SQL: destaque (tree-sitter), autocomplete e recolhimento pelas regras da v1.
mod completion;

pub use completion::SqlCompletion;

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::base::ElementExt as _;
use gpui_kit::component::input::{EditorState, Enter, FoldRange, IndentInline, OutdentInline, Rope};
use gpui_kit::{
    AnyElement, App, Div, Entity, EntityId, Focusable as _, Global, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, RenderOnce, Styled as _, Subscription, WeakEntity, Window, div,
};
use mygui_core::sql::{Document, MAX_AUTO_SQL, accepted_at};
use mygui_db::state_file;
use serde_json::Value;

use crate::theme::Palette;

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

/// O texto e o cursor vistos na última sincronização de cada editor, além do snippet ativo.
#[derive(Clone, PartialEq, Eq)]
struct Observed {
    len: usize,
    cursor: usize,
    selected: Range<usize>,
    menu_open: bool,
    menu_revision: u64,
}

impl Default for Observed {
    fn default() -> Self {
        Self { len: 0, cursor: 0, selected: 0..0, menu_open: false, menu_revision: 0 }
    }
}

#[derive(Clone)]
struct ActiveSnippet {
    stops: Vec<Range<usize>>,
    current: usize,
    snapshot: String,
}

struct EditorSnippets {
    active: Option<ActiveSnippet>,
    observed: Observed,
    text: String,
    _release: Subscription,
}

#[derive(Default)]
struct SnippetTracker {
    editors: HashMap<EntityId, EditorSnippets>,
}

impl Global for SnippetTracker {}

fn ensure_snippet_entry(cx: &mut App, editor: &Entity<EditorState>) {
    let id = editor.entity_id();
    if cx.default_global::<SnippetTracker>().editors.contains_key(&id) {
        return;
    }
    let release = cx.observe_release(editor, move |_, cx| {
        if cx.has_global::<SnippetTracker>() {
            cx.global_mut::<SnippetTracker>().editors.remove(&id);
        }
    });
    cx.default_global::<SnippetTracker>().editors.insert(
        id,
        EditorSnippets { active: None, observed: Observed::default(), text: String::new(), _release: release },
    );
}

fn observed(state: &EditorState) -> Observed {
    Observed {
        len: state.text().len(),
        cursor: state.cursor(),
        selected: state.selected_range(),
        menu_open: state.completion_menu_state().open,
        menu_revision: state.completion_menu_state().revision(),
    }
}

/// Compara o texto do editor com a cópia guardada sem alocar outro `String`.
fn same_text(rope: &Rope, text: &str) -> bool {
    if rope.len() != text.len() {
        return false;
    }
    let mut rest = text;
    for chunk in rope.chunks() {
        let Some(after) = rest.strip_prefix(chunk) else { return false };
        rest = after;
    }
    rest.is_empty()
}

fn diff_range(old: &str, new: &str, cursor: usize) -> Option<(usize, usize, usize)> {
    if old == new {
        return None;
    }
    // O cursor desambigua caracteres iguais ao sufixo logo depois do marcador.
    let end = cursor.min(new.len());
    let old_end = old.len().checked_sub(new.len() - end);
    let anchored = old_end.filter(|&i| old.is_char_boundary(i) && old[i..] == new[end..]);
    let (old_limit, new_limit) = anchored.map_or((old.len(), new.len()), |i| (i, end));
    let mut start = 0;
    for (a, b) in old[..old_limit].chars().zip(new[..new_limit].chars()) {
        if a != b {
            break;
        }
        start += a.len_utf8();
    }
    let mut old_end = old_limit;
    let mut new_end = new_limit;
    for (a, b) in old[start..old_limit].chars().rev().zip(new[start..new_limit].chars().rev()) {
        if a != b {
            break;
        }
        old_end -= a.len_utf8();
        new_end -= b.len_utf8();
    }
    Some((start, old_end, new_end))
}

fn apply_edit(active: &mut ActiveSnippet, start: usize, old_end: usize, new_end: usize) -> bool {
    let Some(limit) = active.stops.get(active.current) else { return false };
    if start < limit.start || old_end > limit.end {
        return false;
    }
    for (index, range) in active.stops.iter_mut().enumerate() {
        if index == active.current {
            range.end = range.end - old_end + new_end;
        } else if range.start >= old_end {
            range.start = range.start - old_end + new_end;
            range.end = range.end - old_end + new_end;
        } else if range.end > start {
            return false;
        }
    }
    true
}

fn stop_holds(active: &ActiveSnippet, selected: &Range<usize>, cursor: usize) -> bool {
    let Some(stop) = active.stops.get(active.current) else { return false };
    selected.start >= stop.start && selected.end <= stop.end && cursor >= stop.start && cursor <= stop.end
}

fn select_stop(editor: &Entity<EditorState>, stop: &Range<usize>, cx: &mut App) {
    editor.update(cx, |state, cx| {
        state.set_selected_range_with_direction(stop.clone(), true, cx);
        cx.notify();
    });
    let after = observed(editor.read(cx));
    let id = editor.entity_id();
    if let Some(entry) = cx.default_global::<SnippetTracker>().editors.get_mut(&id) {
        entry.observed = after;
    }
}

/// Reconhece um snippet recém-inserido pelo menu, acompanha os marcadores e desativa o que saiu
/// do cursor.
fn sync_snippets(editor: &Entity<EditorState>, cx: &mut App) -> bool {
    ensure_snippet_entry(cx, editor);
    let id = editor.entity_id();
    let (current, len, text_unchanged) = {
        let state = editor.read(cx);
        let len = state.text().len_utf16();
        let current = observed(state);
        let same = len <= MAX_AUTO_SQL
            && cx
                .try_global::<SnippetTracker>()
                .and_then(|tracker| tracker.editors.get(&id))
                .is_some_and(|entry| same_text(state.text(), &entry.text));
        (current, len, same)
    };
    if len > MAX_AUTO_SQL {
        if let Some(entry) = cx.default_global::<SnippetTracker>().editors.get_mut(&id) {
            entry.active = None;
            entry.text = String::new();
            entry.observed = current;
        }
        return false;
    }
    let (changed, had_active) = {
        let tracker = cx.default_global::<SnippetTracker>();
        let Some(entry) = tracker.editors.get(&id) else { return false };
        (entry.observed != current || !text_unchanged, entry.active.is_some())
    };
    if !changed {
        return false;
    }
    if !text_unchanged {
        let text = editor.read(cx).text().to_string();
        let previous_text =
            cx.default_global::<SnippetTracker>().editors.get(&id).map(|entry| entry.text.clone()).unwrap_or_default();
        if current.selected.is_empty()
            && let Some((insert_start, expanded)) = accepted_at(&previous_text, &text, current.cursor)
        {
            let stops: Vec<Range<usize>> =
                expanded.stops.iter().map(|r| insert_start + r.start..insert_start + r.end).collect();
            if !stops.is_empty() {
                let snapshot = text.clone();
                let tracker = cx.default_global::<SnippetTracker>();
                if let Some(entry) = tracker.editors.get_mut(&id) {
                    entry.observed = current.clone();
                    entry.text = text;
                    entry.active = Some(ActiveSnippet { stops: stops.clone(), current: 0, snapshot });
                }
                select_stop(editor, &stops[0], cx);
                return true;
            }
        }
    }
    if had_active {
        if text_unchanged {
            let tracker = cx.default_global::<SnippetTracker>();
            if let Some(entry) = tracker.editors.get_mut(&id) {
                let valid =
                    entry.active.as_ref().is_some_and(|active| stop_holds(active, &current.selected, current.cursor));
                if !valid {
                    entry.active = None;
                }
                entry.observed = current;
            }
            return false;
        }
        let Some(mut active) =
            cx.default_global::<SnippetTracker>().editors.get_mut(&id).and_then(|entry| entry.active.take())
        else {
            return false;
        };
        let text = editor.read(cx).text().to_string();
        let mut valid = true;
        if active.snapshot != text {
            if let Some((start, old_end, new_end)) = diff_range(&active.snapshot, &text, current.cursor) {
                valid = apply_edit(&mut active, start, old_end, new_end);
            }
            active.snapshot = text.clone();
        }
        valid = valid && stop_holds(&active, &current.selected, current.cursor);
        let tracker = cx.default_global::<SnippetTracker>();
        if let Some(entry) = tracker.editors.get_mut(&id) {
            entry.observed = current;
            entry.text = text;
            entry.active = valid.then_some(active);
        }
        return false;
    }
    if !text_unchanged {
        let text = editor.read(cx).text().to_string();
        let tracker = cx.default_global::<SnippetTracker>();
        if let Some(entry) = tracker.editors.get_mut(&id) {
            entry.observed = current;
            entry.text = text;
        }
        return false;
    }
    let tracker = cx.default_global::<SnippetTracker>();
    if let Some(entry) = tracker.editors.get_mut(&id) {
        entry.observed = current;
    }
    false
}

/// Tab/Shift+Tab dentro de um snippet ativo. `true` consome a ação; `false` deixa o Tab normal.
fn snippet_tab(editor: &Entity<EditorState>, forward: bool, window: &mut Window, cx: &mut App) -> bool {
    let focused = editor.read(cx).focus_handle(cx).is_focused(window);
    if !focused {
        return false;
    }
    sync_snippets(editor, cx);
    let id = editor.entity_id();
    let Some(mut active) = cx.default_global::<SnippetTracker>().editors.get(&id).and_then(|e| e.active.clone()) else {
        return false;
    };
    let target = if forward {
        (active.current + 1 < active.stops.len()).then_some(active.current + 1)
    } else {
        active.current.checked_sub(1)
    };
    match target {
        Some(next) => {
            active.current = next;
            let stop = active.stops[next].clone();
            {
                let tracker = cx.default_global::<SnippetTracker>();
                if let Some(entry) = tracker.editors.get_mut(&id) {
                    entry.active = Some(active);
                }
            }
            select_stop(editor, &stop, cx);
            true
        }
        None => {
            let tracker = cx.default_global::<SnippetTracker>();
            if let Some(entry) = tracker.editors.get_mut(&id) {
                entry.active = None;
            }
            false
        }
    }
}

/// Intercepta as ações antes do editor. O menu continua a usar sua seleção e sua lógica de
/// inserção, e a indentação e a quebra de linha seguem pelo caminho nativo.
pub(crate) fn completion_keys(container: Div, editor: &Entity<EditorState>) -> Div {
    let tab_editor = editor.clone();
    let outdent_editor = editor.clone();
    let enter_editor = editor.clone();
    let prepaint_editor = editor.clone();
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
                    return;
                }
            }
            if snippet_tab(&tab_editor, true, window, cx) {
                cx.stop_propagation();
            }
        })
        .capture_action(move |_: &OutdentInline, window, cx| {
            if snippet_tab(&outdent_editor, false, window, cx) {
                cx.stop_propagation();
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
        .on_prepaint(move |_, _, cx| {
            let now = observed(prepaint_editor.read(cx));
            let id = prepaint_editor.entity_id();
            let needs = cx
                .try_global::<SnippetTracker>()
                .and_then(|tracker| tracker.editors.get(&id))
                .is_none_or(|entry| entry.observed != now);
            if needs {
                let editor = prepaint_editor.clone();
                cx.defer(move |cx| {
                    sync_snippets(&editor, cx);
                });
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
        .filter_map(|(&from, &(_, to))| {
            let (a, b) = (line(from), line(to.saturating_sub(1).max(from)));
            // o editor esconde as linhas entre as duas pontas do trecho. A linha do `;` só some se o
            // resto dela, depois da instrução, for vazio: senão ela fica e esconde só o meio
            let fim_da_linha = doc.line_starts.get(b + 1).map_or(text.len(), |&s| s - 1);
            let resto_vazio = text.get(to..fim_da_linha).is_some_and(|r| r.trim().is_empty());
            let fim = if resto_vazio { b + 1 } else { b };
            // sem nenhuma linha entre as pontas a seta não esconderia nada
            (fim > a + 1).then(|| FoldRange::new(a, fim))
        })
        .collect();
    folds.sort_by_key(|r| r.start_line);
    Analysis { folds, error }
}

/// `analyze` a cada mudança do texto. Acima de `MAX_AUTO_SQL` (em UTF-16, como o `length` da v1) o
/// texto nem é lido: a análise roda a cada tecla e, ali, custa caro demais. Sem setas e sem erro
/// inline; o Executar continua analisando sob demanda (`Document::statement_at`). `len` é o tamanho
/// do texto e `texto` só é chamado quando vai analisar.
pub fn analyze_on_change(len: usize, texto: impl FnOnce() -> String) -> Analysis {
    if len > MAX_AUTO_SQL {
        return Analysis { folds: vec![], error: None };
    }
    analyze(&texto())
}

/// Setas de recolher pelas regras da v1 (`tests/spec/fold.json`): uma por instrução de várias
/// linhas. O GPUI esconde só as linhas entre as duas pontas do trecho, então a ponta de baixo é a
/// linha seguinte à do `;` (a do `;` some); o CodeMirror da v1 recolhe até o `;`.
pub fn fold_ranges(text: &str) -> Vec<FoldRange> {
    analyze(text).folds
}

/// O "…" que o editor põe no fim da linha recolhida: a cor muted da paleta, lida ao desenhar (o tema
/// pode mudar). Guarda só o `WeakEntity` do editor, sem ciclo com ele.
#[derive(IntoElement)]
struct Reticencias {
    linha: usize,
    editor: WeakEntity<EditorState>,
}

impl RenderOnce for Reticencias {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Reticencias { linha, editor } = self;
        div()
            .debug_selector(move || format!("fold-linha-{linha}"))
            .text_color(Palette::of(cx).mut_)
            .cursor_pointer()
            .child("…")
            // o clique expande o trecho e não chega ao editor (o cursor fica onde estava)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                editor
                    .update(cx, |state, cx| {
                        state.set_folded(linha, false, cx);
                    })
                    .ok();
            })
    }
}

/// O renderer que a aba registra no editor (`set_fold_placeholder_renderer`): um `Reticencias` por
/// linha recolhida.
pub fn reticencias_do_recolhimento(editor: WeakEntity<EditorState>) -> Rc<dyn Fn(usize) -> AnyElement> {
    Rc::new(move |linha| Reticencias { linha, editor: editor.clone() }.into_any_element())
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
        AppContext as _, ClipboardItem, Context, IntoElement, ParentElement, Render, Styled, TestAppContext, Window,
        WindowOptions, div,
    };
    use lsp_types::CompletionItem;

    struct TestEditor(Entity<EditorState>);

    impl Render for TestEditor {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            completion_keys(div(), &self.0).size_full().child(Editor::new(&self.0))
        }
    }

    fn open_editor(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<EditorState>) {
        let (window, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Preferences::default());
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
        (window, editor)
    }

    fn present_snippet(
        window: gpui_kit::AnyWindowHandle,
        editor: &Entity<EditorState>,
        cx: &mut TestAppContext,
        trigger: &str,
    ) {
        let expanded = mygui_core::sql::expanded_for(trigger).expect("snippet");
        let item = CompletionItem {
            label: trigger.into(),
            kind: Some(lsp_types::CompletionItemKind::SNIPPET),
            detail: Some(mygui_core::sql::snippet_for(trigger).expect("snippet").description.into()),
            text_edit: Some(lsp_types::CompletionTextEdit::Edit(lsp_types::TextEdit {
                range: lsp_types::Range::new(
                    lsp_types::Position::new(0, 0),
                    lsp_types::Position::new(0, trigger.len() as u32),
                ),
                new_text: expanded.text,
            })),
            ..Default::default()
        };
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_value(trigger, window, cx);
                state.set_selected_range(trigger.len()..trigger.len(), cx);
                state.present_completion_items(0, trigger, vec![item], cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    fn text_and_selection(cx: &mut TestAppContext, editor: &Entity<EditorState>) -> (String, Range<usize>, usize) {
        cx.read(|cx| {
            let state = editor.read(cx);
            (state.text().to_string(), state.selected_range(), state.cursor())
        })
    }

    struct Sugestoes;

    impl gpui_kit::component::input::CompletionProvider for Sugestoes {
        fn is_completion_trigger(&self, _: usize, _: &str, _: &mut App) -> bool {
            false
        }

        fn completions(
            &self,
            text: &Rope,
            offset: usize,
            context: lsp_types::CompletionContext,
            _: &mut Window,
            _: &mut App,
        ) -> gpui_kit::Task<anyhow::Result<lsp_types::CompletionResponse>> {
            let catalog = mygui_core::sql::Catalog {
                db: "app".into(),
                tables: [(
                    "app".into(),
                    vec![mygui_core::sql::TableEntry { name: "clientes".into(), kind: "BASE TABLE".into() }],
                )]
                .into(),
                ..Default::default()
            };
            gpui_kit::Task::ready(Ok(lsp_types::CompletionResponse::Array(completion::completions_for(
                &catalog,
                text,
                offset,
                context,
                AliasStyle::Off,
            ))))
        }
    }

    fn preparar_sugestoes(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, editor: &Entity<EditorState>) {
        cx.update_window(window, |_, _, cx| {
            crate::tab::bind_keys(cx);
            editor.update(cx, |state, _| state.lsp_mut().completion_provider = Some(Rc::new(Sugestoes)));
        })
        .unwrap();
    }

    fn limpar(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, editor: &Entity<EditorState>) {
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| state.set_value("", window, cx));
        })
        .unwrap();
        quadro(cx, window);
    }

    fn quadro(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
    }

    fn digitar(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, texto: &str) {
        for ch in texto.chars() {
            cx.simulate_input(window, &ch.to_string());
            quadro(cx, window);
        }
    }

    fn aceitar(
        cx: &mut TestAppContext,
        window: gpui_kit::AnyWindowHandle,
        editor: &Entity<EditorState>,
        rotulo: &str,
        tecla: &str,
    ) {
        cx.simulate_keystrokes(window, "ctrl-space");
        quadro(cx, window);
        quadro(cx, window);
        let indice = cx
            .read(|cx| editor.read(cx).completion_menu_state().items.iter().position(|i| i.label == rotulo))
            .unwrap_or_else(|| panic!("sugestão ausente: {rotulo}"));
        for _ in 0..indice {
            cx.simulate_keystrokes(window, "down");
            quadro(cx, window);
        }
        cx.simulate_keystrokes(window, tecla);
        quadro(cx, window);
    }

    fn selecionado(cx: &mut TestAppContext, editor: &Entity<EditorState>) -> String {
        let (texto, selecao, _) = text_and_selection(cx, editor);
        texto[selecao].to_string()
    }

    /// Número da linha (a partir de 0) em que está o cursor.
    fn linha_do_cursor(cx: &mut TestAppContext, editor: &Entity<EditorState>) -> usize {
        let (texto, _, cursor) = text_and_selection(cx, editor);
        texto[..cursor].matches('\n').count()
    }

    /// Põe `texto` no editor e aplica as setas da análise, recolhendo todas (o clique em cada seta).
    /// O realce do tree-sitter termina antes, para não sobrescrever as setas aplicadas.
    fn recolhido(
        cx: &mut TestAppContext,
        window: gpui_kit::AnyWindowHandle,
        editor: &Entity<EditorState>,
        texto: &str,
    ) {
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_value(texto.to_string(), window, cx);
                state.set_selected_range(0..0, cx);
            });
        })
        .unwrap();
        quadro(cx, window);
        let folds = analyze(texto).folds;
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.apply_highlighter_fold_candidates(folds.clone(), cx);
                for fold in &folds {
                    state.set_folded(fold.start_line, true, cx);
                }
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// As pontas (primeira, última) de cada seta, na ordem do texto.
    fn pontas(texto: &str) -> Vec<(usize, usize)> {
        analyze(texto).folds.iter().map(|f| (f.start_line, f.end_line)).collect()
    }

    #[gpui_kit::test]
    fn recolhido_pula_as_linhas_escondidas_ate_a_do_ponto_e_virgula(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let texto = "select\n  a,\n  b\nfrom t;\nselect 2;\n";
        recolhido(cx, window, &editor, texto);
        cx.simulate_keystrokes(window, "down");
        quadro(cx, window);
        // a linha 0 é a primeira e a 4 é a seguinte à do `;`: as linhas 1 a 3 (inclusive o `from t;`) somem
        assert_eq!(linha_do_cursor(cx, &editor), 4);
        assert_eq!(text_and_selection(cx, &editor).0, texto, "o texto escondido continua no editor");
    }

    #[gpui_kit::test]
    fn recolhido_no_fim_do_arquivo_esconde_ate_o_fim_e_digitar_no_fim_da_linha_visivel(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        recolhido(cx, window, &editor, "select\n  a\nfrom t;");
        cx.simulate_keystrokes(window, "down");
        quadro(cx, window);
        assert_eq!(linha_do_cursor(cx, &editor), 0, "não há linha visível abaixo da primeira");
        cx.simulate_keystrokes(window, "end");
        quadro(cx, window);
        cx.simulate_input(window, "X");
        quadro(cx, window);
        assert_eq!(text_and_selection(cx, &editor).0, "selectX\n  a\nfrom t;");
    }

    #[gpui_kit::test]
    fn reticencias_aparecem_na_linha_recolhida_e_o_clique_expande(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let texto = "select\n  a,\n  b\nfrom t;\nselect 2;\n";
        // a aba registra o renderer em `Tab::new`; aqui o editor de teste faz o mesmo
        cx.update_window(window, |_, _, cx| {
            editor.update(cx, |state, cx| {
                state.set_fold_placeholder_renderer(Some(reticencias_do_recolhimento(editor.downgrade())), cx)
            });
        })
        .unwrap();
        recolhido(cx, window, &editor, texto);
        let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| window.render_frame(cx));
        let reticencias = vcx.debug_bounds("fold-linha-0").expect("o … da linha recolhida");
        vcx.simulate_click(reticencias.center(), gpui_kit::Modifiers::default());
        vcx.run_until_parked();
        // o clique não move o cursor (continua no offset 0) e o trecho abre: a linha 1 vem em seguida
        assert_eq!(text_and_selection(&mut vcx.cx, &editor).2, 0, "o clique não mexe no cursor");
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(linha_do_cursor(&mut vcx.cx, &editor), 1);
        assert_eq!(text_and_selection(&mut vcx.cx, &editor).0, texto);
    }

    #[gpui_kit::test]
    fn instrucao_de_duas_linhas_recolhida_esconde_a_segunda_linha(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        // sem `\n` final a segunda linha é a última (o trecho vai até o fim: cursor fica na 0);
        // com `\n` final a linha vazia depois é a visível (cursor vai para a 2, a 1 some)
        for (texto, linha_depois_do_down) in [("SELECT a\nFROM t;", 0), ("SELECT a\nFROM t;\n", 2)] {
            recolhido(cx, window, &editor, texto);
            cx.simulate_keystrokes(window, "down");
            quadro(cx, window);
            assert_eq!(linha_do_cursor(cx, &editor), linha_depois_do_down, "{texto:?}");
        }
    }

    #[gpui_kit::test]
    fn duas_instrucoes_vizinhas_recolhidas_juntas_dividem_a_linha_de_fronteira(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let texto = "select\n  a\nfrom t;\nselect\n  b\nfrom u;\n";
        recolhido(cx, window, &editor, texto);
        cx.simulate_keystrokes(window, "down");
        quadro(cx, window);
        assert_eq!(linha_do_cursor(cx, &editor), 3, "a linha 3 é a de fronteira e fica visível");
        cx.simulate_keystrokes(window, "down");
        quadro(cx, window);
        assert_eq!(linha_do_cursor(cx, &editor), 6);
    }

    #[gpui_kit::test]
    fn caracteres_iguais_ao_sufixo_preservam_marcadores(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        preparar_sugestoes(cx, window, &editor);
        for (inicio, gatilho, tabs, texto, proximo) in [
            ("", "ord", 0, "id, nome", "tabela"),
            ("SELECT * FROM clientes ", "join", 0, "pedidos p", "condicao"),
            ("", "upd", 2, "'João Silva'", "condicao"),
            ("", "grp", 0, "id,", "tabela"),
            ("", "cte", 1, "count(*)", "tabela"),
        ] {
            limpar(cx, window, &editor);
            digitar(cx, window, &format!("{inicio}{gatilho}"));
            aceitar(cx, window, &editor, gatilho, "enter");
            for _ in 0..tabs {
                cx.simulate_keystrokes(window, "tab");
            }
            digitar(cx, window, texto);
            cx.simulate_keystrokes(window, "tab");
            assert_eq!(selecionado(cx, &editor), proximo, "{gatilho}");
            cx.simulate_keystrokes(window, "shift-tab");
            assert_eq!(selecionado(cx, &editor), texto, "{gatilho}");
        }
    }

    #[gpui_kit::test]
    fn novo_snippet_substitui_o_ativo(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        preparar_sugestoes(cx, window, &editor);
        digitar(cx, window, "SELECT * FROM clientes join");
        aceitar(cx, window, &editor, "join", "enter");
        digitar(cx, window, "pedidos p");
        cx.simulate_keystrokes(window, "tab");
        digitar(cx, window, "true join");
        aceitar(cx, window, &editor, "join", "enter");
        assert_eq!(selecionado(cx, &editor), "tabela");
        cx.simulate_keystrokes(window, "tab");
        assert_eq!(selecionado(cx, &editor), "condicao");

        limpar(cx, window, &editor);
        digitar(cx, window, "cte");
        aceitar(cx, window, &editor, "cte", "enter");
        cx.simulate_keystrokes(window, "tab");
        digitar(cx, window, "sel*");
        aceitar(cx, window, &editor, "sel*", "enter");
        assert_eq!(selecionado(cx, &editor), "tabela");
        assert_eq!(
            text_and_selection(cx, &editor).0,
            "WITH nome AS (SELECT * FROM tabela LIMIT 100) SELECT * FROM tabela;"
        );
    }

    #[gpui_kit::test]
    fn selects_em_parenteses_nao_inserem_ponto_e_virgula(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        preparar_sugestoes(cx, window, &editor);
        for gatilho in ["sel*", "selc", "grp", "ord"] {
            limpar(cx, window, &editor);
            digitar(cx, window, &format!("SELECT ({gatilho}"));
            aceitar(cx, window, &editor, gatilho, "enter");
            let modelo = mygui_core::sql::expanded_for(gatilho).expect("modelo");
            assert_eq!(text_and_selection(cx, &editor).0, format!("SELECT ({})", modelo.text.trim_end_matches(';')));
            assert_eq!(selecionado(cx, &editor), &modelo.text[modelo.stops[0].clone()]);
        }
    }

    #[gpui_kit::test]
    fn tab_aceita_menu_e_preserva_marcador(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        preparar_sugestoes(cx, window, &editor);
        digitar(cx, window, "ord");
        aceitar(cx, window, &editor, "ord", "enter");
        cx.update(|cx| cx.set_global(Preferences { accept_with_tab: true, ..Default::default() }));
        cx.simulate_keystrokes(window, "tab");
        digitar(cx, window, "cl");
        aceitar(cx, window, &editor, "clientes", "tab");
        assert_eq!(text_and_selection(cx, &editor).0, "SELECT colunas FROM clientes ORDER BY coluna;");
        cx.simulate_keystrokes(window, "tab");
        assert_eq!(selecionado(cx, &editor), "coluna");
        cx.simulate_keystrokes(window, "shift-tab");
        assert_eq!(selecionado(cx, &editor), "clientes");
    }

    #[gpui_kit::test]
    fn ctrl_espaco_em_sel_estrela_preserva_edicoes_comuns(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        preparar_sugestoes(cx, window, &editor);
        for (rotulo, esperado) in [("clientes", "sel*clientes"), ("add", "sel*add")] {
            limpar(cx, window, &editor);
            digitar(cx, window, "sel*");
            aceitar(cx, window, &editor, rotulo, "enter");
            assert_eq!(text_and_selection(cx, &editor).0, esperado);
            assert!(text_and_selection(cx, &editor).1.is_empty());
        }
    }

    #[gpui_kit::test]
    fn selecao_parcial_do_marcador_pode_ser_reescrita(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        preparar_sugestoes(cx, window, &editor);
        digitar(cx, window, "ord");
        aceitar(cx, window, &editor, "ord", "enter");
        digitar(cx, window, "id, nome");
        cx.simulate_keystrokes(window, "ctrl-shift-left");
        quadro(cx, window);
        assert_eq!(selecionado(cx, &editor), "nome");
        digitar(cx, window, "titulo");
        cx.simulate_keystrokes(window, "tab");
        assert_eq!(selecionado(cx, &editor), "tabela");
        cx.simulate_keystrokes(window, "shift-tab");
        assert_eq!(selecionado(cx, &editor), "id, titulo");
    }

    #[gpui_kit::test]
    fn limite_utf16_preserva_snippet_com_prefixo_multibyte(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        preparar_sugestoes(cx, window, &editor);
        let prefixo = format!("SELECT '{}'; ", "😀".repeat((MAX_AUTO_SQL - 100) / 2));
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_value(prefixo.clone(), window, cx);
                state.set_selected_range(prefixo.len()..prefixo.len(), cx);
            });
        })
        .unwrap();
        quadro(cx, window);
        digitar(cx, window, "ord");
        aceitar(cx, window, &editor, "ord", "enter");
        assert_eq!(selecionado(cx, &editor), "colunas");
        digitar(cx, window, "id, nome");
        cx.simulate_keystrokes(window, "tab");
        assert_eq!(selecionado(cx, &editor), "tabela");
    }

    #[gpui_kit::test]
    fn snippet_aceita_no_primeiro_marcador_e_tab_navega(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let expanded = mygui_core::sql::expanded_for("del").expect("snippet");
        present_snippet(window, &editor, cx, "del");
        cx.simulate_keystrokes(window, "enter");
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();

        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, expanded.text);
        assert_eq!(selected, expanded.stops[0]);
        assert_eq!(cursor, expanded.stops[0].start);

        cx.simulate_input(window, "users");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, "DELETE FROM users WHERE condicao;");
        assert!(selected.is_empty());
        assert_eq!(cursor, 17);

        cx.simulate_keystrokes(window, "tab");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(&text[selected.clone()], "condicao");
        assert_eq!(selected, 24..32);
        assert_eq!(cursor, 24);

        cx.simulate_keystrokes(window, "shift-tab");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(&text[selected.clone()], "users");
        assert_eq!(selected, 12..17);
        assert_eq!(cursor, 12);

        cx.simulate_keystrokes(window, "tab tab");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, "  DELETE FROM users WHERE condicao;");
        assert_eq!(selected, 26..34);
        assert_eq!(cursor, 26);
    }

    #[gpui_kit::test]
    fn snippet_desativa_ao_mover_cursor_e_ctrl_z_desfaz_uma_vez(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        present_snippet(window, &editor, cx, "sel*");
        cx.simulate_keystrokes(window, "enter");
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        let expanded = mygui_core::sql::expanded_for("sel*").expect("snippet");
        let (text, selected, _) = text_and_selection(cx, &editor);
        assert_eq!(text, expanded.text);
        assert_eq!(selected, expanded.stops[0]);

        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_selected_range(0..0, cx);
                cx.notify();
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(window, "tab");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert!(text.starts_with("  "), "{text}");
        assert!(selected.is_empty());
        assert_eq!(cursor, 2);

        present_snippet(window, &editor, cx, "del");
        cx.simulate_keystrokes(window, "enter");
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(text_and_selection(cx, &editor).0, "DELETE FROM tabela WHERE condicao;");
        cx.simulate_keystrokes(window, "ctrl-z");
        let (text, _, _) = text_and_selection(cx, &editor);
        assert_eq!(text, "del");
    }

    #[gpui_kit::test]
    fn abrir_ou_clicar_no_fim_de_texto_igual_ao_modelo_nao_ativa(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let expanded = mygui_core::sql::expanded_for("del").expect("snippet");
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_value(expanded.text.clone(), window, cx);
                state.set_selected_range(expanded.text.len()..expanded.text.len(), cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        // Clicar de novo no fim do texto, já igual ao modelo, também não seleciona marcador.
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_selected_range(expanded.text.len()..expanded.text.len(), cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();

        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, expanded.text);
        assert_eq!(selected, expanded.text.len()..expanded.text.len());
        assert_eq!(cursor, expanded.text.len());
    }

    #[gpui_kit::test]
    fn colar_modelo_nao_ativa_snippet(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let expanded = mygui_core::sql::expanded_for("del").expect("snippet");
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();

        cx.write_to_clipboard(ClipboardItem::new_string(expanded.text.clone()));
        cx.simulate_keystrokes(window, "ctrl-v");
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();

        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, expanded.text);
        assert!(selected.is_empty());
        assert_eq!(cursor, text.len());
    }

    #[gpui_kit::test]
    fn ins_digitar_tab_digitar_tab_digitar_e_ctrl_z(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let expanded = mygui_core::sql::expanded_for("ins").expect("snippet");
        present_snippet(window, &editor, cx, "ins");
        cx.simulate_keystrokes(window, "enter");
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();

        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, expanded.text);
        assert_eq!(selected, expanded.stops[0]);
        assert_eq!(cursor, expanded.stops[0].start);

        cx.simulate_input(window, "users");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, "INSERT INTO users (colunas) VALUES (valores);");
        assert!(selected.is_empty());
        assert_eq!(cursor, 17);

        cx.simulate_keystrokes(window, "tab");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(&text[selected.clone()], "colunas");
        assert_eq!(cursor, selected.start);

        cx.simulate_input(window, "id, nome");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, "INSERT INTO users (id, nome) VALUES (valores);");
        assert!(selected.is_empty());
        assert_eq!(cursor, 27);

        cx.simulate_keystrokes(window, "tab");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(&text[selected.clone()], "valores");
        assert_eq!(cursor, selected.start);

        cx.simulate_input(window, "1");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, "INSERT INTO users (id, nome) VALUES (1);");
        assert!(selected.is_empty());
        assert_eq!(cursor, text.len() - 2);

        // Ctrl+Z depois: desfaz o valor digitado e o snippet continua coerente.
        cx.simulate_keystrokes(window, "ctrl-z");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, "INSERT INTO users (id, nome) VALUES (valores);");
        assert_eq!(&text[selected.clone()], "valores", "{selected:?}");
        assert_eq!(cursor, selected.start);
        cx.simulate_input(window, "2");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert_eq!(text, "INSERT INTO users (id, nome) VALUES (2);");
        assert!(selected.is_empty());
        assert_eq!(cursor, text.len() - 2);
    }

    #[gpui_kit::test]
    fn marcador_apagado_ate_vazio_acompanha_digitacao_e_tab(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let expanded = mygui_core::sql::expanded_for("ins").expect("snippet");
        present_snippet(window, &editor, cx, "ins");
        cx.simulate_keystrokes(window, "enter");
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();

        cx.simulate_keystrokes(window, "backspace");
        let (text, selected, _) = text_and_selection(cx, &editor);
        assert_eq!(text, expanded.text.replacen("tabela", "", 1));
        assert!(selected.is_empty());
        cx.simulate_input(window, "users");
        assert_eq!(text_and_selection(cx, &editor).0, "INSERT INTO users (colunas) VALUES (valores);");

        cx.simulate_keystrokes(window, "tab");
        let (text, selected, _) = text_and_selection(cx, &editor);
        assert_eq!(&text[selected.clone()], "colunas");
        cx.simulate_keystrokes(window, "backspace");
        let (text, selected, _) = text_and_selection(cx, &editor);
        assert_eq!(text, "INSERT INTO users () VALUES (valores);");
        assert!(selected.is_empty());
        cx.simulate_input(window, "id");
        assert_eq!(text_and_selection(cx, &editor).0, "INSERT INTO users (id) VALUES (valores);");

        cx.simulate_keystrokes(window, "tab");
        let (text, selected, _) = text_and_selection(cx, &editor);
        assert_eq!(&text[selected.clone()], "valores");
        cx.simulate_keystrokes(window, "backspace");
        assert_eq!(text_and_selection(cx, &editor).0, "INSERT INTO users (id) VALUES ();");
        cx.simulate_input(window, "1");
        assert_eq!(text_and_selection(cx, &editor).0, "INSERT INTO users (id) VALUES (1);");
    }

    #[gpui_kit::test]
    fn tracker_esquece_editor_fechado(cx: &mut TestAppContext) {
        let (window, _editor) = open_editor(cx);
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        let count = |cx: &TestAppContext| {
            cx.read(|cx| cx.try_global::<SnippetTracker>().map_or(0, |tracker| tracker.editors.len()))
        };
        assert_eq!(count(cx), 1);

        let extra = cx
            .update_window(window, |_, window, cx| cx.new(|cx| EditorState::new(window, cx).language("sql")))
            .unwrap();
        cx.update(|cx| ensure_snippet_entry(cx, &extra));
        assert_eq!(count(cx), 2);
        drop(extra);
        cx.run_until_parked();
        cx.update(|_| {});
        assert_eq!(count(cx), 1);
    }

    #[gpui_kit::test]
    fn texto_acima_do_limite_nao_guarda_copia_e_desliga_snippet(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let expanded = mygui_core::sql::expanded_for("del").expect("snippet");
        let prefixo = "x".repeat(MAX_AUTO_SQL);
        let antes = format!("{prefixo}del");
        let antes_len = antes.len();
        let depois = format!("{prefixo}{}", expanded.text);
        let depois_len = depois.len();
        let snippet_state = |cx: &TestAppContext| {
            cx.read(|cx| {
                let entry =
                    cx.try_global::<SnippetTracker>().and_then(|tracker| tracker.editors.get(&editor.entity_id()));
                entry.map(|entry| (entry.text.len(), entry.active.is_some()))
            })
        };
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_value(antes, window, cx);
                state.set_selected_range(antes_len..antes_len, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(snippet_state(cx), Some((0, false)));

        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_value(depois, window, cx);
                state.set_selected_range(depois_len..depois_len, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(snippet_state(cx), Some((0, false)));
        assert_eq!(text_and_selection(cx, &editor).1, depois_len..depois_len);

        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_selected_range(0..0, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(window, "tab");
        let (text, selected, cursor) = text_and_selection(cx, &editor);
        assert!(text.starts_with("  "));
        assert!(selected.is_empty());
        assert_eq!(cursor, 2);
        assert_eq!(snippet_state(cx), Some((0, false)));

        present_snippet(window, &editor, cx, "del");
        cx.simulate_keystrokes(window, "enter");
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
        let (text, selected, _) = text_and_selection(cx, &editor);
        assert_eq!(text, expanded.text);
        assert_eq!(selected, expanded.stops[0]);
        assert_eq!(snippet_state(cx), Some((expanded.text.len(), true)));
    }

    #[gpui_kit::test]
    fn mover_cursor_nao_recopia_texto_e_troca_do_mesmo_tamanho_e_notada(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_value("del", window, cx);
                state.set_selected_range(3..3, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            sync_snippets(&editor, cx);
        });
        let (pointer, capacity) = cx.read(|cx| {
            let entry = cx
                .try_global::<SnippetTracker>()
                .and_then(|tracker| tracker.editors.get(&editor.entity_id()))
                .expect("entrada do snippet");
            assert_eq!(entry.text, "del");
            (entry.text.as_ptr(), entry.text.capacity())
        });

        cx.update_window(window, |_, _, cx| {
            editor.update(cx, |state, cx| {
                state.set_selected_range(0..0, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            sync_snippets(&editor, cx);
        });
        cx.read(|cx| {
            let entry = cx
                .try_global::<SnippetTracker>()
                .and_then(|tracker| tracker.editors.get(&editor.entity_id()))
                .expect("entrada do snippet");
            assert_eq!(entry.text, "del");
            assert_eq!(entry.text.as_ptr(), pointer);
            assert_eq!(entry.text.capacity(), capacity);
        });

        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_value("ins", window, cx);
            });
        })
        .unwrap();
        cx.update(|cx| {
            sync_snippets(&editor, cx);
        });
        cx.read(|cx| {
            let entry = cx
                .try_global::<SnippetTracker>()
                .and_then(|tracker| tracker.editors.get(&editor.entity_id()))
                .expect("entrada do snippet");
            assert_eq!(entry.text, "ins");
        });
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

    #[gpui_kit::test]
    fn trocar_a_instrucao_desfaz_de_uma_vez(cx: &mut TestAppContext) {
        let (window, editor) = open_editor(cx);
        let original = "select a,b from t;\nselect 1";
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| state.set_value(original, window, cx));
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        // a mesma sequência de `Tab::format_sql` para a instrução sob o cursor
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_selected_range(0..17, cx);
                state.replace("SELECT a, b\nFROM t".to_string(), window, cx);
                state.set_selected_range(0..0, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        let (text, _, _) = text_and_selection(cx, &editor);
        assert_eq!(text, "SELECT a, b\nFROM t;\nselect 1");

        cx.simulate_keystrokes(window, "ctrl-z");
        let (text, _, _) = text_and_selection(cx, &editor);
        assert_eq!(text, original);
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
        // a ponta de baixo é a linha do `from t;` + 1: a linha do `;` também some
        let r = fold_ranges("select 1;\nselect\n  2\nfrom t;\nselect 3;");
        assert_eq!(r.iter().map(|f| (f.start_line, f.end_line)).collect::<Vec<_>>(), vec![(1, 4)]);
    }

    #[test]
    fn instrucao_de_duas_linhas_tem_seta_que_esconde_a_segunda() {
        assert_eq!(pontas("SELECT a\nFROM t;\n"), vec![(0, 2)]);
        // no fim do arquivo a ponta de baixo fica depois da última linha: o trecho vai até o fim
        assert_eq!(pontas("SELECT a\nFROM t;"), vec![(0, 2)]);
    }

    #[test]
    fn ponto_e_virgula_com_outra_instrucao_na_linha_nao_recolhe_essa_instrucao() {
        // a primeira não tem seta: o `; SELECT b` da linha 1 sumiria junto
        assert_eq!(pontas("SELECT a\n; SELECT b\nFROM t;"), vec![(1, 3)]);
    }

    #[test]
    fn comentario_depois_do_ponto_e_virgula_nao_ganha_seta_numa_instrucao_de_duas_linhas() {
        // sem linha entre as pontas, a seta não esconderia nada
        assert_eq!(pontas("SELECT a\nFROM t; -- fim\n"), vec![]);
    }

    #[test]
    fn resto_da_linha_do_ponto_e_virgula_so_corta_a_ultima_linha() {
        // a linha do `;` fica visível (tem comentário ou outra instrução); o meio some
        assert_eq!(pontas("SELECT a,\n  b\nFROM t; -- fim\n"), vec![(0, 2)]);
        assert_eq!(pontas("SELECT a,\n  b\nFROM t; SELECT 2;"), vec![(0, 2)]);
    }

    #[test]
    fn instrucoes_vizinhas_dividem_a_linha_de_fronteira() {
        assert_eq!(pontas("select\n  a\nfrom t;\nselect\n  b\nfrom u;\n"), vec![(0, 3), (3, 6)]);
    }

    /// `analyze_on_change` com o texto dado; diz também se o texto foi lido.
    fn muda(texto: &str) -> (Analysis, bool) {
        let mut lido = false;
        let a = analyze_on_change(texto.encode_utf16().count(), || {
            lido = true;
            texto.to_string()
        });
        (a, lido)
    }

    #[test]
    fn acima_do_limite_a_analise_a_cada_tecla_nao_roda() {
        let rotina = "CREATE PROCEDURE p() BEGIN\n  SELECT 1;\nEND;";
        let multi = "select\n  2\nfrom t;";
        // abaixo do limite: analisa, acha o erro e as setas
        let (a, lido) = muda(rotina);
        assert!(lido && a.error.is_some());
        let (a, lido) = muda(multi);
        assert!(lido && a.error.is_none() && a.folds.len() == 1);
        // no limite exato ainda analisa
        let no_limite = format!("{rotina}{}", " ".repeat(MAX_AUTO_SQL - rotina.len()));
        let (a, lido) = muda(&no_limite);
        assert!(lido && a.error.is_some());
        // um caractere acima: o texto nem é lido, e não há erro nem seta
        let acima = format!("{no_limite} ");
        let (a, lido) = muda(&acima);
        assert!(!lido && a.error.is_none() && a.folds.is_empty());
        let acima = format!("{multi}{}", " ".repeat(MAX_AUTO_SQL));
        let (a, lido) = muda(&acima);
        assert!(!lido && a.error.is_none() && a.folds.is_empty());
        // voltando para abaixo do limite, a análise volta
        let (a, lido) = muda(rotina);
        assert!(lido && a.error.is_some());
    }
}
