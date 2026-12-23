//! Parâmetros da consulta (`:nome`, `${nome}`, `?`): antes de executar, um formulário pede o valor
//! de cada um (texto, número ou NULL). Os últimos valores ficam só na memória do app, por nome.
//! O histórico e o editor recebem o SQL com os marcadores; o servidor recebe o SQL substituído.
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, Global, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement, Render, Role, SharedString, StatefulInteractiveElement as _, Styled, WeakEntity,
    Window, div, px,
};
use mygui_core::sql::{ParamError, ParamValue, bind_params, param_fields};

use super::Tab;
use crate::theme::Palette;
use crate::widgets::{button, primary};

/// O SQL pronto para executar. `sql` tem os valores e é o que vai ao servidor; `source` é o texto
/// como o usuário escreveu (com os marcadores) e vai ao editor, ao histórico e ao gráfico salvo.
/// Com parâmetros os dois diferem; sem eles são iguais.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Prepared {
    pub sql: String,
    pub source: String,
}

impl Prepared {
    /// SQL sem parâmetros: o que vai ao servidor é o que o usuário escreveu.
    pub fn plain(sql: String) -> Self {
        Prepared { source: sql.clone(), sql }
    }
}

/// Continuação de uma execução depois do formulário.
pub(super) type Then = Rc<dyn Fn(&mut Tab, Prepared, &mut Window, &mut Context<Tab>)>;

/// Os últimos valores de cada parâmetro, por nome. Vive só na memória (nunca vai ao `state.json`).
#[derive(Clone, Default)]
pub(super) struct Remembered(pub(super) BTreeMap<String, ParamValue>);

impl Global for Remembered {}

/// O tipo escolhido para um campo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Number,
    Null,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Text => "Texto",
            Kind::Number => "Número",
            Kind::Null => "NULL",
        }
    }

    fn next(self) -> Kind {
        match self {
            Kind::Text => Kind::Number,
            Kind::Number => Kind::Null,
            Kind::Null => Kind::Text,
        }
    }
}

/// Como o campo aparece: `:nome`, ou `?1` para o `?` posicional.
fn label(key: &str) -> String {
    if key.starts_with('?') { key.to_string() } else { format!(":{key}") }
}

struct Field {
    key: String,
    kind: Kind,
    input: Entity<InputState>,
    /// Foco do botão do tipo: Tab chega nele e Espaço/Enter o acionam.
    kind_focus: FocusHandle,
}

/// Um campo por parâmetro. Enter confirma, Esc cancela (o diálogo fecha sem executar nada).
struct ParamForm {
    fields: Vec<Field>,
    error: Option<SharedString>,
    /// Foco do próprio formulário: com todos os campos em NULL não há `Input` na tela, e é aqui que
    /// o teclado fica para Enter e Esc chegarem ao diálogo.
    focus: FocusHandle,
}

impl ParamForm {
    /// Para onde o foco vai ao abrir: o primeiro campo que recebe texto, ou o próprio formulário.
    fn first_focus(&self, cx: &App) -> FocusHandle {
        match self.fields.iter().find(|f| f.kind != Kind::Null) {
            Some(field) => field.input.read(cx).focus_handle(cx),
            None => self.focus.clone(),
        }
    }

    /// O SQL com os valores e os valores digitados. Um número inválido recusa o envio.
    fn prepare(&self, sql: &str, cx: &App) -> Result<(Prepared, BTreeMap<String, ParamValue>), ParamError> {
        let entries: Vec<(String, Kind, String)> =
            self.fields.iter().map(|f| (f.key.clone(), f.kind, f.input.read(cx).value().to_string())).collect();
        prepared_from(sql, &entries)
    }
}

/// Monta o SQL a executar a partir dos campos (chave, tipo e texto digitado). O texto digitado só
/// entra no SQL substituído; o `source` continua com os marcadores.
fn prepared_from(
    sql: &str,
    entries: &[(String, Kind, String)],
) -> Result<(Prepared, BTreeMap<String, ParamValue>), ParamError> {
    let values: BTreeMap<String, ParamValue> = entries
        .iter()
        .map(|(key, kind, text)| {
            let value = match kind {
                Kind::Text => ParamValue::Text(text.clone()),
                Kind::Number => ParamValue::Number(text.clone()),
                Kind::Null => ParamValue::Null,
            };
            (key.clone(), value)
        })
        .collect();
    let sql_bound = bind_params(sql, &values)?;
    Ok((Prepared { sql: sql_bound, source: sql.to_string() }, values))
}

impl ParamForm {
    /// Se o foco está num botão de tipo, muda o tipo desse campo e devolve `true`.
    fn cycle_focused_kind(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(i) = self.fields.iter().position(|f| f.kind_focus.is_focused(window)) else { return false };
        self.cycle_kind(i, true, window, cx);
        true
    }

    /// Passa o campo `i` para o próximo tipo (Texto → Número → NULL → Texto). No teclado o foco
    /// fica no botão; no ponteiro, o campo em NULL sai da tela e o foco vai ao formulário ou ao campo.
    fn cycle_kind(&mut self, i: usize, keyboard: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.fields[i].kind = self.fields[i].kind.next();
        let focus = if keyboard {
            self.fields[i].kind_focus.clone()
        } else {
            match self.fields[i].kind {
                Kind::Null => self.focus.clone(),
                _ => self.fields[i].input.read(cx).focus_handle(cx),
            }
        };
        window.focus(&focus, cx);
        cx.notify();
    }
}

impl Render for ParamForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        div()
            .id("param-form")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_2()
            .children(self.error.clone().map(|e| div().text_color(p.err).child(e)))
            .children(self.fields.iter().enumerate().map(|(i, field)| {
                let kind = field.kind;
                let focused = field.kind_focus.is_focused(window);
                // campos primeiro (na ordem), botões de tipo depois; o X do diálogo vem por último
                field.input.read(cx).focus_handle(cx).tab_index(1);
                let kind_button = div()
                    .id(("param-kind", i))
                    .test_support()
                    .track_focus(&field.kind_focus)
                    .tab_index(2)
                    .role(Role::Button)
                    .aria_label(kind.label())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(96.))
                    .px(px(9.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(p.acc))
                    .child(kind.label())
                    .on_key_down(cx.listener(move |form, e: &KeyDownEvent, window, cx| {
                        let m = e.keystroke.modifiers;
                        if !m.control && !m.platform && !m.alt && matches!(e.keystroke.key.as_str(), "space" | "enter")
                        {
                            cx.stop_propagation();
                            window.prevent_default();
                            form.cycle_kind(i, true, window, cx);
                        }
                    }))
                    .on_click(cx.listener(move |form, _, window, cx| form.cycle_kind(i, false, window, cx)));
                let kind_button = if focused {
                    kind_button.border_2().border_color(p.acc).bg(p.bg).text_color(p.acc)
                } else {
                    kind_button.border_1().border_color(p.line).bg(p.bg3).text_color(p.fg)
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(140.)).font_family(Palette::mono(cx)).child(label(&field.key)))
                    .child(kind_button)
                    .children((kind != Kind::Null).then(|| div().flex_1().child(Input::new(&field.input))))
                    .children((kind == Kind::Null).then(|| div().text_color(p.mut_).child("NULL")))
            }))
    }
}

/// Lembra os valores deste envio para a próxima vez que o mesmo parâmetro aparecer.
fn remember(cx: &mut App, values: BTreeMap<String, ParamValue>) {
    let mut memory = cx.try_global::<Remembered>().cloned().unwrap_or_default();
    memory.0.extend(values);
    cx.set_global(memory);
}

impl Tab {
    /// Se `sql` tem parâmetros, abre o formulário e devolve `true`: a execução segue por `then`, com
    /// o SQL substituído, só se a pessoa confirmar. Sem parâmetros devolve `false` e nada muda.
    pub(super) fn ask_params(&mut self, sql: &str, then: Then, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let names = match param_fields(sql) {
            Ok(names) if names.is_empty() => return false,
            Ok(names) => names,
            Err(error) => {
                self.protection_error(error.to_string(), cx);
                return true;
            }
        };
        let remembered = cx.try_global::<Remembered>().cloned().unwrap_or_default();
        let fields: Vec<Field> = names
            .into_iter()
            .map(|key| {
                let (kind, text) = match remembered.0.get(&key) {
                    Some(ParamValue::Text(t)) => (Kind::Text, t.clone()),
                    Some(ParamValue::Number(n)) => (Kind::Number, n.clone()),
                    Some(ParamValue::Null) => (Kind::Null, String::new()),
                    None => (Kind::Text, String::new()),
                };
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(label(&key)).default_value(text));
                Field { key, kind, input, kind_focus: cx.focus_handle().tab_stop(true).tab_index(2) }
            })
            .collect();
        let form = cx.new(|cx| ParamForm { fields, error: None, focus: cx.focus_handle() });
        let focus = form.read(cx).first_focus(cx);
        let tab = cx.entity().downgrade();
        let sql = sql.to_string();
        window.open_dialog(cx, move |dialog, _, cx| {
            let p = Palette::of(cx);
            let (form_ok, tab_ok, then_ok, sql_ok) = (form.clone(), tab.clone(), then.clone(), sql.clone());
            let (form_run, tab_run, then_run, sql_run) = (form.clone(), tab.clone(), then.clone(), sql.clone());
            dialog
                .title("Parâmetros da consulta")
                .w(px(560.))
                .on_ok(move |_, window, cx| {
                    // Enter no botão de tipo muda o tipo e não envia o formulário (o Enter vira
                    // ação de confirmar do diálogo antes dos ouvintes de tecla do botão)
                    if form_ok.update(cx, |form, cx| form.cycle_focused_kind(window, cx)) {
                        return false;
                    }
                    submit(&form_ok, &tab_ok, then_ok.clone(), &sql_ok, window, cx);
                    false
                })
                .child(form.clone())
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            button("param-cancel", &p)
                                .child("Cancelar")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(primary("param-run", &p).child("Executar").on_click(move |_, window, cx| {
                            submit(&form_run, &tab_run, then_run.clone(), &sql_run, window, cx);
                        })),
                )
        });
        window.focus(&focus, cx);
        true
    }
}

/// Confirma o formulário (Enter ou "Executar"): com valores válidos, lembra-os, fecha o diálogo e
/// segue com `then`. Com erro, mostra a mensagem e o diálogo continua aberto.
fn submit(form: &Entity<ParamForm>, tab: &WeakEntity<Tab>, then: Then, sql: &str, window: &mut Window, cx: &mut App) {
    match form.read(cx).prepare(sql, cx) {
        Ok((prepared, values)) => {
            remember(cx, values);
            window.close_dialog(cx);
            _ = tab.update(cx, |t, cx| then(t, prepared, window, cx));
        }
        Err(error) => form.update(cx, |f, cx| {
            f.error = Some(error.to_string().into());
            cx.notify();
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, kind: Kind, text: &str) -> (String, Kind, String) {
        (key.into(), kind, text.into())
    }

    #[test]
    fn sql_substituido_vai_ao_servidor_e_o_original_fica_com_os_marcadores() {
        let entries = [entry("id", Kind::Text, "' OR 1=1 --"), entry("?1", Kind::Number, "7")];
        let (prepared, values) = prepared_from("SELECT * FROM t WHERE a = :id AND b = ?", &entries).unwrap();
        assert_eq!(prepared.sql, "SELECT * FROM t WHERE a = ''' OR 1=1 --' AND b = 7");
        assert_eq!(prepared.source, "SELECT * FROM t WHERE a = :id AND b = ?");
        assert_eq!(values.len(), 2);
    }

    #[test]
    fn nulo_e_texto_vazio_viram_literal() {
        let entries = [entry("a", Kind::Null, "ignorado"), entry("b", Kind::Text, "")];
        let (prepared, _) = prepared_from("SELECT :a, :b", &entries).unwrap();
        assert_eq!(prepared.sql, "SELECT NULL, ''");
    }

    #[test]
    fn numero_invalido_recusa_o_envio() {
        let entries = [entry("n", Kind::Number, "1 OR 1=1")];
        let error = prepared_from("SELECT :n", &entries).unwrap_err();
        assert_eq!(error, ParamError::InvalidNumber("1 OR 1=1".into()));
    }

    #[test]
    fn numero_decimal_sem_digito_de_um_lado_e_aceito() {
        let entries = [entry("a", Kind::Number, ".5"), entry("b", Kind::Number, "1.")];
        let (prepared, _) = prepared_from("SELECT :a, :b", &entries).unwrap();
        assert_eq!(prepared.sql, "SELECT .5, 1.");
    }

    #[test]
    fn texto_com_barra_invertida_vai_em_hexadecimal() {
        let entries = [entry("v", Kind::Text, "a\\b")];
        let (prepared, _) = prepared_from("SELECT :v", &entries).unwrap();
        assert_eq!(prepared.sql, "SELECT _utf8mb4 X'615C62'");
    }

    #[test]
    fn rotulo_do_campo() {
        assert_eq!(label("cliente_id"), ":cliente_id");
        assert_eq!(label("?2"), "?2");
    }
}
