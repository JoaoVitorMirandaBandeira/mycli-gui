use super::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Modifiers, TestAppContext, WindowOptions};
use mygui_db::ConnInfo;

fn preparar(cx: &mut TestAppContext) -> (gpui_kit::AnyWindowHandle, Entity<ErView>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            let info = ConnInfo::from_url("mysql://test@127.0.0.1:1/sintetico").unwrap();
            let connection = cx.new(|cx| Connection::new(info, None, cx));
            cx.new(|cx| {
                let mut v = ErView::new(connection, "sintetico".into(), window, cx);
                let map = Arc::new(Map::new(
                    ["foo-bar", "outra"].map(|name| ErTable { name: name.into(), columns: vec![] }).into(),
                    vec![],
                ));
                v.whole = Some(map.clone());
                v.map = Some(map);
                v
            })
        })
        .unwrap()
    })
}

#[gpui_kit::test]
fn busca_recebe_letras_e_sinais_sem_ajustar_mapa(cx: &mut TestAppContext) {
    let (handle, view) = preparar(cx);
    let before = cx
        .update_window(handle, |_, window, cx| {
            window.activate_window();
            window.render_frame(cx);
            view.update(cx, |v, cx| {
                v.transform = Transform { zoom: 0.7, offset: point(px(12.), px(34.)) };
                v.fitted = true;
                v.search.update(cx, |s, cx| s.focus(window, cx));
                (v.transform.zoom, v.transform.offset)
            })
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
    for key in ["f", "-", "=", "+"] {
        cx.simulate_keystrokes(handle, key);
    }
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.search.read(cx).value(), "f-=+");
        assert_eq!((v.transform.zoom, v.transform.offset), before);
    });
    cx.simulate_keystrokes(handle, "escape");
    cx.read(|cx| assert!(view.read(cx).search.read(cx).value().is_empty()));
    cx.simulate_keystrokes(handle, "f");
    cx.simulate_keystrokes(handle, "enter");
    cx.update_window(handle, |_, window, cx| {
        assert_eq!(view.read(cx).selected, BTreeSet::from([0]));
        assert!(view.read(cx).focus.is_focused(window));
        view.read(cx).search.clone().update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
    })
    .unwrap();
    cx.simulate_keystrokes(handle, "escape");
    cx.update_window(handle, |_, window, cx| assert!(view.read(cx).focus.is_focused(window))).unwrap();
}

#[gpui_kit::test]
fn selecao_combina_com_modificador_da_plataforma(cx: &mut TestAppContext) {
    let (handle, view) = preparar(cx);
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.transform = Transform { zoom: 1., offset: point(px(0.), px(0.)) };
            for i in 0..2 {
                let c = v.map.as_ref().unwrap().layout.cards[i];
                let position = v.bounds.get().origin + point(px(c.x as f32 + 2.), px(c.y as f32 + 2.));
                v.drag = Some(position);
                let mut modifiers = Modifiers::default();
                if cx.platform_info().is_mac() {
                    modifiers.platform = true;
                } else {
                    modifiers.control = true;
                }
                v.up(&MouseUpEvent { position, modifiers, ..Default::default() }, window, cx);
            }
            assert_eq!(v.selected, BTreeSet::from([0, 1]));
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn foco_so_muda_apos_sucesso_e_limpa_recado(cx: &mut TestAppContext) {
    let (handle, view) = preparar(cx);
    let whole = cx.read(|cx| view.read(cx).whole.clone().unwrap());
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| {
            v.selected.insert(0);
            v.message = "recado antigo".into();
            v.focus_on(0, cx);
            assert!(v.message.is_empty());
            assert!(!v.focused);
        })
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let v = view.read(cx);
        assert!(!v.focused);
        assert!(Arc::ptr_eq(v.map.as_ref().unwrap(), &whole));
        assert!(!v.message.is_empty());
    });
    cx.update_window(handle, |_, _, cx| view.update(cx, |v, cx| v.focus_on(1, cx))).unwrap();
    cx.run_until_parked();
    cx.read(|cx| assert!(view.read(cx).focused));
}
