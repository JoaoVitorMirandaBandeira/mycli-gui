//! Sem a feature `harness`, `MYGUI_SCRIPT` e `MYGUI_MEASURE` não existem no binário. Estes
//! substitutos só avisam, para quem os definir, que a variável foi ignorada (#76).
pub mod script {
    use gpui_kit::{App, Entity, Window};
    use mygui_ui::window::MainWindow;

    pub fn from_env() -> Option<()> {
        ignored("MYGUI_SCRIPT");
        None
    }

    pub fn run(_: (), _: Entity<MainWindow>, _: &mut Window, _: &mut App) {}

    pub(super) fn ignored(var: &str) {
        if std::env::var_os(var).is_some() {
            eprintln!("{var} ignorada: este build não inclui os harnesses (compile com --features harness)");
        }
    }
}

pub mod measure {
    use std::time::Instant;

    use gpui_kit::{App, Entity, Window};
    use mygui_ui::window::MainWindow;

    #[derive(Clone, Copy)]
    pub struct Probe;

    impl Probe {
        pub fn from_env(_: Instant) -> Self {
            super::script::ignored("MYGUI_MEASURE");
            Probe
        }

        pub fn attach(self, _: &Entity<MainWindow>, _: &mut Window, _: &mut App) {}
    }
}
