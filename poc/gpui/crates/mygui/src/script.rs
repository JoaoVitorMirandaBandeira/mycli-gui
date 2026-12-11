//! Roteiro de interface para testes visuais: `MYGUI_SCRIPT` traz os passos de uma cena em JSON
//! (os mesmos de `tools/ui-compare/scenes.json`). O app executa os passos pelo mesmo caminho da
//! entrada real (keymap, foco, cliques), imprime `pronto` e fica aberto para a captura.
//!
//! Passos: `{"wait": ms}`, `{"focus": "editor"}`, `{"text": "…"}` (no editor SQL), `{"type": "…"}`
//! (no que tiver o foco), `{"set_sql": "…"}` (substitui o editor inteiro), `{"key": "ctrl-enter"}`,
//! `{"resize": [w, h]}` (tamanho da janela em px, para testar o cabeçalho estreito),
//! `{"click": [x, y]}` (com `"count": 2` para duplo clique, `"mods": "ctrl"` e
//! `"button": "right"`), `{"move": [x, y]}` (passa o mouse por cima),
//! `{"connection_form": ""}` (abre "Nova conexão"; com o nome de uma conexão salva, "Editar"),
//! `{"expect_sql": "…"}`, `{"expect_selection": "…"}` e `{"expect_db": "…"}` validam a aba ativa.
//! `{"test_credentials": "identificador único"}` exercita uma entrada descartável do cofre nativo.
//! `{"close": true}` encerra a janela depois dos passos anteriores.
use std::time::Duration;

use gpui_kit::{
    Entity, Focusable as _, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PlatformInput, Window, point, px,
};
use mygui_ui::window::MainWindow;
use serde_json::Value;

pub fn from_env() -> Option<Vec<Value>> {
    let text = std::env::var("MYGUI_SCRIPT").ok()?;
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Array(steps)) => Some(steps),
        _ => {
            eprintln!("MYGUI_SCRIPT precisa ser uma lista JSON de passos");
            None
        }
    }
}

pub fn run(steps: Vec<Value>, main: Entity<MainWindow>, window: &mut Window, cx: &mut gpui_kit::App) {
    window
        .spawn(cx, async move |cx| {
            // espera a conexão e o primeiro quadro
            cx.background_executor().timer(Duration::from_millis(800)).await;
            for step in steps {
                if let Some(fixture) = step.get("test_credentials").and_then(Value::as_str) {
                    let target = format!("my-gui://test-vault/{fixture}");
                    let record = ("fixture", b"senha descartavel");
                    cx.update(|_, cx| cx.write_credentials(&target, record.0, record.1))
                        .expect("janela do teste de cofre")
                        .await
                        .expect("gravação no cofre nativo");
                    let read = cx.update(|_, cx| cx.read_credentials(&target)).expect("janela do teste de cofre").await;
                    cx.update(|_, cx| cx.delete_credentials(&target))
                        .expect("janela do teste de cofre")
                        .await
                        .expect("remoção no cofre nativo");
                    assert!(
                        read.is_ok_and(|entry| entry
                            .is_some_and(|(owner, bytes)| owner == record.0 && bytes == record.1.as_slice())),
                        "o cofre nativo não devolveu a entrada de teste"
                    );
                    let cleared =
                        cx.update(|_, cx| cx.read_credentials(&target)).expect("janela do teste de cofre").await;
                    assert!(matches!(cleared, Ok(None)), "a entrada de teste permaneceu no cofre nativo");
                    println!("cofre-ok");
                    continue;
                }
                if step.get("close").and_then(Value::as_bool) == Some(true) {
                    println!("pronto");
                    _ = cx.update(|window, _| window.remove_window());
                    return;
                }
                if let Some(ms) = step.get("wait").and_then(Value::as_u64) {
                    cx.background_executor().timer(Duration::from_millis(ms)).await;
                    continue;
                }
                if let Some(count) =
                    step.get("count").and_then(Value::as_u64).filter(|&c| c > 1 && step.get("click").is_some())
                {
                    for click_count in 1..=count {
                        _ = cx.update(|window, cx| apply_click(&step, click_count as usize, window, cx));
                        if click_count < count {
                            cx.background_executor().timer(Duration::from_millis(30)).await;
                        }
                    }
                } else {
                    _ = cx.update(|window, cx| apply(&step, &main, window, cx));
                }
                // um quadro entre passos, como uma pessoa digitando
                cx.background_executor().timer(Duration::from_millis(50)).await;
            }
            cx.background_executor().timer(Duration::from_millis(300)).await;
            println!("pronto");
        })
        .detach();
}

fn apply(step: &Value, main: &Entity<MainWindow>, window: &mut Window, cx: &mut gpui_kit::App) {
    if let Some([w, h]) = step.get("resize").and_then(Value::as_array).and_then(|a| match a.as_slice() {
        [w, h] => Some([w.as_f64()? as f32, h.as_f64()? as f32]),
        _ => None,
    }) {
        window.resize(gpui_kit::size(px(w), px(h)));
        window.refresh();
        return;
    }
    // abre o gerenciador de conexões: `"connection_form": ""` = nova; com o nome, edita essa
    if let Some(alias) = step.get("connection_form").and_then(Value::as_str) {
        let alias = (!alias.is_empty()).then(|| alias.to_string());
        main.update(cx, |w, cx| w.open_connection_form(alias, window, cx));
        return;
    }
    let active = main.read(cx).active_tab().clone();
    if let Some(sql) = step.get("set_sql").and_then(Value::as_str) {
        active.update(cx, |tab, cx| tab.set_sql(sql, window, cx));
        return;
    }
    let editor = active.read(cx).editor.clone();
    if step.get("focus").is_some() {
        window.focus(&editor.focus_handle(cx), cx);
    } else if let Some(text) = step.get("text").and_then(Value::as_str) {
        editor.update(cx, |e, cx| e.insert(text.to_string(), window, cx));
    } else if let Some(text) = step.get("type").and_then(Value::as_str) {
        // digita no que tiver o foco (ex.: o editor de uma célula), tecla por tecla
        for c in text.chars() {
            let keystroke = Keystroke {
                modifiers: Modifiers::default(),
                key: c.to_lowercase().to_string(),
                key_char: Some(c.to_string()),
            };
            _ = window.dispatch_keystroke(keystroke, cx);
        }
        window.refresh();
    } else if let Some(expected) = step.get("expect_selection").and_then(Value::as_str) {
        let state = editor.read(cx);
        assert_eq!(&state.value()[state.selected_range()], expected, "seleção do editor");
    } else if let Some(expected) = step.get("expect_sql").and_then(Value::as_str) {
        assert_eq!(editor.read(cx).value(), expected, "SQL no editor");
    } else if let Some(expected) = step.get("expect_db").and_then(Value::as_str) {
        let conn = main.read(cx).active_connection(cx);
        assert_eq!(conn.read(cx).info.db.as_deref(), Some(expected), "banco da aba ativa");
    } else if let Some(key) = step.get("key").and_then(Value::as_str) {
        match Keystroke::parse_with_os(key, cx.platform_info().os) {
            Ok(k) => {
                _ = window.dispatch_keystroke(k, cx);
                window.refresh();
            }
            Err(e) => eprintln!("tecla inválida {key}: {e}"),
        }
    } else if step.get("click").is_some() {
        apply_click(step, 1, window, cx);
    } else if let Some((x, y)) = coords(step, "move") {
        let position = point(px(x), px(y));
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
    } else {
        eprintln!("passo desconhecido: {step}");
    }
}

fn coords(step: &Value, key: &str) -> Option<(f32, f32)> {
    let [x, y, ..] = step.get(key).and_then(Value::as_array)?.as_slice() else {
        return None;
    };
    Some((x.as_f64().unwrap_or(0.0) as f32, y.as_f64().unwrap_or(0.0) as f32))
}

fn apply_click(step: &Value, click_count: usize, window: &mut Window, cx: &mut gpui_kit::App) {
    let Some((x, y)) = coords(step, "click") else {
        return;
    };
    let position = point(px(x), px(y));
    let button = match step.get("button").and_then(Value::as_str) {
        Some("right") => MouseButton::Right,
        _ => MouseButton::Left,
    };
    let modifiers =
        Modifiers { control: step.get("mods").and_then(Value::as_str) == Some("ctrl"), ..Modifiers::default() };
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false }),
        cx,
    );
    window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count }), cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coords_ignores_short_or_invalid_arrays() {
        assert_eq!(coords(&json!({"click": []}), "click"), None);
        assert_eq!(coords(&json!({"click": [10]}), "click"), None);
        assert_eq!(coords(&json!({"move": []}), "move"), None);
        assert_eq!(coords(&json!({"move": "invalid"}), "move"), None);
        assert_eq!(coords(&json!({"click": [10, 20]}), "click"), Some((10.0, 20.0)));
    }
}
