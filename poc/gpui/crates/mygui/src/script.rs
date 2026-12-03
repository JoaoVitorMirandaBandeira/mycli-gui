//! Roteiro de interface para testes visuais: `MYGUI_SCRIPT` traz os passos de uma cena em JSON
//! (os mesmos de `tools/ui-compare/scenes.json`). O app executa os passos pelo mesmo caminho da
//! entrada real (keymap, foco, cliques), imprime `pronto` e fica aberto para a captura.
//!
//! Passos: `{"wait": ms}`, `{"focus": "editor"}`, `{"text": "…"}`, `{"key": "ctrl-enter"}`,
//! `{"click": [x, y]}`, `{"move": [x, y]}` (passa o mouse por cima).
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
                if let Some(ms) = step.get("wait").and_then(Value::as_u64) {
                    cx.background_executor().timer(Duration::from_millis(ms)).await;
                    continue;
                }
                _ = cx.update(|window, cx| apply(&step, &main, window, cx));
                // um quadro entre passos, como uma pessoa digitando
                cx.background_executor().timer(Duration::from_millis(50)).await;
            }
            cx.background_executor().timer(Duration::from_millis(300)).await;
            println!("pronto");
        })
        .detach();
}

fn apply(step: &Value, main: &Entity<MainWindow>, window: &mut Window, cx: &mut gpui_kit::App) {
    let editor = main.read(cx).active_tab().read(cx).editor.clone();
    if step.get("focus").is_some() {
        window.focus(&editor.focus_handle(cx), cx);
    } else if let Some(text) = step.get("text").and_then(Value::as_str) {
        editor.update(cx, |e, cx| e.insert(text.to_string(), window, cx));
    } else if let Some(key) = step.get("key").and_then(Value::as_str) {
        match Keystroke::parse_with_os(key, cx.platform_info().os) {
            Ok(k) => _ = window.dispatch_keystroke(k, cx),
            Err(e) => eprintln!("tecla inválida {key}: {e}"),
        }
    } else if let Some([x, y]) = step.get("click").and_then(Value::as_array).map(|a| [&a[0], &a[1]]) {
        let position = point(px(x.as_f64().unwrap_or(0.0) as f32), px(y.as_f64().unwrap_or(0.0) as f32));
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count: 1 }), cx);
    } else if let Some([x, y]) = step.get("move").and_then(Value::as_array).map(|a| [&a[0], &a[1]]) {
        let position = point(px(x.as_f64().unwrap_or(0.0) as f32), px(y.as_f64().unwrap_or(0.0) as f32));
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
