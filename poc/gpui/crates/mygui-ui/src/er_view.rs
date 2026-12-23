//! Mapa sob demanda: dados e layout fora da UI, recorte antes de montar os elementos.
mod export;
mod scene;

use crate::{
    connection::Connection,
    plan_view::{minimap, transform::Transform},
    tab::{ExplainStatement, RunScript, RunStatement},
    theme::Palette,
    widgets::button,
};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Pixels, Point, Render, ScrollEvent, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, TestSupportExt as _, Window, actions, canvas, div, point, px,
};
use mygui_core::er::{self, ErTable, Layout, Origin, Relation};
use mygui_db::{ConferenciaQuery, state_file::Environment};
use std::{cell::Cell, collections::BTreeSet, rc::Rc, sync::Arc};

pub(crate) enum ErEvent {
    Close,
    Sql(String),
}
actions!(er_view, [FitMap, ZoomIn, ZoomOut, Back, VoltarBusca]);
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f", FitMap, Some("ErView")),
        KeyBinding::new("+", ZoomIn, Some("ErView")),
        KeyBinding::new("=", ZoomIn, Some("ErView")),
        KeyBinding::new("-", ZoomOut, Some("ErView")),
        KeyBinding::new("escape", Back, Some("ErView")),
        KeyBinding::new("escape", VoltarBusca, Some("ErSearch > Input")),
        // execução: o mapa só revela o editor (ver `render`); quem executa é o próximo acionamento
        KeyBinding::new("f5", RunStatement, Some("ErView")),
        KeyBinding::new(secondary!("enter"), RunStatement, Some("ErView")),
        KeyBinding::new(secondary!("e"), ExplainStatement, Some("ErView")),
        KeyBinding::new(secondary!("shift-enter"), RunScript, Some("ErView")),
        // o Input da busca não tem Ctrl+Enter próprio: sem isto ele viraria `PressEnter` e saltaria
        KeyBinding::new(secondary!("enter"), RunStatement, Some("ErSearch > Input")),
    ]);
}

struct Map {
    tables: Vec<ErTable>,
    relations: Vec<Relation>,
    layout: Layout,
    edges: Vec<scene::Edge>,
}
impl Map {
    fn new(tables: Vec<ErTable>, relations: Vec<Relation>) -> Self {
        let layout = er::layout(&tables, &relations);
        let edges = scene::edges(&tables, &relations, &layout);
        Self { tables, relations, layout, edges }
    }
}

/// Conferência de uma ligação deduzida nos dados (#38). Soltá-la (ao fechar o mapa, trocar de conexão
/// ou de banco, ou conferir outra ligação) interrompe a consulta no servidor, pelo `Drop` de
/// `ConferenciaQuery`.
struct Check {
    relation: Relation,
    sql: String,
    show_sql: bool,
    /// As linhas do resultado; `None` enquanto o servidor não responde.
    lines: Option<Vec<String>>,
    _query: ConferenciaQuery,
    _task: Task<()>,
}

pub(crate) struct ErView {
    db: String,
    /// A conexão viva, não uma cópia: "Tentar de novo" usa os dados atuais (com a senha digitada).
    connection: Entity<Connection>,
    /// Os dados da última leitura, só para os testes: provam que "Tentar de novo" lê a conexão atual.
    #[cfg(test)]
    ultimo_info: Option<Arc<mygui_db::ConnInfo>>,
    whole: Option<Arc<Map>>,
    map: Option<Arc<Map>>,
    focused: bool,
    selected: BTreeSet<usize>,
    relation: Option<usize>,
    check: Option<Check>,
    message: String,
    loading: bool,
    transform: Transform,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    mini_bounds: Rc<Cell<Bounds<Pixels>>>,
    fitted: bool,
    drag: Option<Point<Pixels>>,
    press: Point<Pixels>,
    dragged: bool,
    focus: FocusHandle,
    search: Entity<InputState>,
    _search: Subscription,
    _work: Task<()>,
}
impl EventEmitter<ErEvent> for ErView {}
impl Focusable for ErView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ErView {
    pub(crate) fn new(connection: Entity<Connection>, db: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Buscar tabela…"));
        let sub = cx.subscribe_in(&search, window, |v: &mut Self, _, e, window, cx| match e {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => {
                let query = v.search.read(cx).value().to_lowercase();
                if !query.is_empty()
                    && let Some(i) = v
                        .map
                        .as_ref()
                        .and_then(|m| m.tables.iter().position(|t| t.name.to_lowercase().contains(&query)))
                {
                    v.jump(i, cx);
                    v.focus.focus(window, cx);
                }
            }
            _ => {}
        });
        Self {
            db,
            connection,
            #[cfg(test)]
            ultimo_info: None,
            whole: None,
            map: None,
            focused: false,
            selected: BTreeSet::new(),
            relation: None,
            check: None,
            message: String::new(),
            loading: false,
            transform: Transform { zoom: 1., offset: point(px(0.), px(0.)) },
            bounds: Rc::default(),
            mini_bounds: Rc::default(),
            fitted: false,
            drag: None,
            press: point(px(0.), px(0.)),
            dragged: false,
            focus: cx.focus_handle(),
            search,
            _search: sub,
            _work: Task::ready(()),
        }
    }

    pub(crate) fn carregar(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.message.clear();
        let info = self.connection.read(cx).info.clone();
        #[cfg(test)]
        {
            self.ultimo_info = Some(info.clone());
        }
        let target = self.db.clone();
        let work = cx.background_spawn(async move {
            let (tables, relations) = mygui_db::Session::connect(&info)?.er_map(&target)?;
            Ok::<_, mygui_db::DbError>(Arc::new(Map::new(tables, relations)))
        });
        self._work = cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |v, cx| {
                v.loading = false;
                match result {
                    Ok(map) => {
                        v.whole = Some(map.clone());
                        v.map = Some(map);
                        v.fitted = false;
                    }
                    Err(e) => v.message = format!("Não leu o mapa: {e}"),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    /// O texto da busca (para os testes da janela do mapa).
    #[cfg(test)]
    pub(crate) fn texto_da_busca(&self, cx: &App) -> String {
        self.search.read(cx).value().to_string()
    }

    /// Os dados com que a última leitura foi feita (para os testes da janela do mapa).
    #[cfg(test)]
    pub(crate) fn ultimo_info(&self) -> Option<Arc<mygui_db::ConnInfo>> {
        self.ultimo_info.clone()
    }

    /// A leitura ainda está em andamento (para os testes da janela do mapa).
    #[cfg(test)]
    pub(crate) fn lendo(&self) -> bool {
        self.loading
    }

    fn voltar_busca(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.read(cx).value().is_empty() {
            self.focus.focus(window, cx);
        } else {
            self.search.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        let Some(map) = &self.map else { return };
        let area = self.bounds.get().size;
        let (w, h) = (f32::from(area.width), f32::from(area.height));
        if w <= 0. || h <= 0. {
            return;
        }
        let z = ((w - 64.) / (map.layout.width.max(1) as f32 + 48.))
            .min((h - 64.) / map.layout.height.max(1) as f32)
            .clamp(0.2, 1.1);
        self.transform = Transform {
            zoom: z,
            offset: minimap::center_on((map.layout.width as f32 / 2., map.layout.height as f32 / 2.), z, (w, h)),
        };
        self.fitted = true;
        cx.notify();
    }
    fn zoom(&mut self, factor: f32, cx: &mut Context<Self>) {
        let area = self.bounds.get().size;
        self.transform = self.transform.zoomed_at(factor, point(area.width / 2., area.height / 2.));
        cx.notify();
    }
    fn back(&mut self, cx: &mut Context<Self>) {
        if self.focused {
            self._work = Task::ready(());
            self.loading = false;
            self.focused = false;
            self.map = self.whole.clone();
            self.selected.clear();
            self.relation = None;
            self.message.clear();
            self.fitted = false;
            cx.notify();
        } else {
            cx.emit(ErEvent::Close);
        }
    }
    fn focus_on(&mut self, hops: u8, cx: &mut Context<Self>) {
        let Some(map) = &self.map else { return };
        let Some(&i) = self.selected.first() else { return };
        let center = map.tables[i].name.clone();
        let Some(whole) = self.whole.clone() else { return };
        self.loading = true;
        self.message.clear();
        let work = cx.background_spawn(async move {
            er::focus(&whole.tables, &whole.relations, &center, hops).map(|f| Arc::new(Map::new(f.tables, f.relations)))
        });
        self._work = cx.spawn(async move |this, cx| {
            let result = work.await;
            _ = this.update(cx, |v, cx| {
                v.loading = false;
                match result {
                    Ok(map) => {
                        v.focused = true;
                        v.map = Some(map);
                        v.selected.clear();
                        v.relation = None;
                        v.fitted = false;
                    }
                    Err(e) => v.message = e.to_string(),
                }
                cx.notify();
            });
        });
        cx.notify();
    }
    fn sql(&mut self, fk: bool, cx: &mut Context<Self>) {
        let Some(map) = &self.map else { return };
        let result = if let Some(i) = self.relation {
            if fk {
                er::add_foreign_key_sql(&map.tables, &map.relations[i])
            } else {
                er::join_sql(&map.tables, &map.relations[i])
            }
        } else {
            let names: Vec<&str> = self.selected.iter().map(|&i| map.tables[i].name.as_str()).collect();
            er::path_sql(&map.tables, &map.relations, &names)
        };
        match result {
            Ok(sql) => cx.emit(ErEvent::Sql(if fk {
                format!("-- O servidor pode recusar a FK: tipos diferentes, MyISAM ou valores órfãos.\n{sql}")
            } else {
                sql
            })),
            Err(e) => {
                self.message = e.to_string();
                cx.notify();
            }
        }
    }
    /// "Conferir nos dados": só roda no clique. Em Produção, pede confirmação antes (um SELECT não
    /// passa pelo diálogo de execução, que só trata comandos).
    fn check_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(map) = &self.map else { return };
        let Some(r) = self.relation.and_then(|i| map.relations.get(i)).cloned() else { return };
        let sql = match er::conferencia_sql(&map.tables, &r) {
            Ok(sql) => sql,
            Err(e) => {
                // a recusa também solta a conferência anterior, que continuaria no servidor
                self.check = None;
                self.message = e.to_string();
                cx.notify();
                return;
            }
        };
        if self.connection.read(cx).environment == Environment::Production {
            let view = cx.entity().downgrade();
            let aviso = format!(
                "Esta conexão é de Produção. A conferência só lê até {} valores de `{}.{}` e os confere em `{}.{}`, com limite de {} s no servidor.",
                er::AMOSTRA,
                r.from,
                r.from_columns.join(", "),
                r.to,
                r.to_columns.join(", "),
                er::TEMPO_SEGUNDOS,
            );
            window.open_dialog(cx, move |dialog, _, cx| {
                let p = Palette::of(cx);
                let (view, r, sql) = (view.clone(), r.clone(), sql.clone());
                dialog
                    .title("Conferir nos dados em produção?")
                    .w(px(520.))
                    // Enter não confirma: só o clique, como no comando perigoso
                    .on_ok(|_, _, _| false)
                    .child(div().text_color(p.warn).child(aviso.clone()))
                    .footer(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                button("er-check-cancel", &p)
                                    .child("Cancelar")
                                    .on_click(|_, window, cx| window.close_dialog(cx))
                                    .test_support(),
                            )
                            .child(
                                button("er-check-run", &p)
                                    .child("Conferir")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        _ = view.update(cx, |v, cx| v.start_check(r.clone(), sql.clone(), cx));
                                    })
                                    .test_support(),
                            ),
                    )
            });
        } else {
            self.start_check(r, sql, cx);
        }
    }

    /// Começa a conferência em segundo plano. Uma conferência nova solta a anterior, que para a
    /// consulta dela no servidor.
    fn start_check(&mut self, relation: Relation, sql: String, cx: &mut Context<Self>) {
        let info = self.connection.read(cx).info.clone();
        let (query, answer) = match ConferenciaQuery::start(info, self.db.clone(), relation.clone(), sql.clone()) {
            Ok(started) => started,
            Err(e) => {
                self.message = format!("Não conferiu: {e}");
                cx.notify();
                return;
            }
        };
        let shown = relation.clone();
        let task = cx.spawn(async move |this, cx| {
            let lines = match answer.recv().await {
                Ok(Ok(result)) => er::resumo(&shown, &result),
                Ok(Err(e)) => vec![format!("Não conferiu: {e}")],
                Err(_) => vec!["Não conferiu: a consulta terminou sem resposta.".into()],
            };
            _ = this.update(cx, |v, cx| {
                if let Some(check) = v.check.as_mut() {
                    check.lines = Some(lines);
                }
                cx.notify();
            });
        });
        self.message.clear();
        self.check = Some(Check { relation, sql, show_sql: false, lines: None, _query: query, _task: task });
        cx.notify();
    }

    fn toggle_sql(&mut self, cx: &mut Context<Self>) {
        if let Some(check) = self.check.as_mut() {
            check.show_sql = !check.show_sql;
        }
        cx.notify();
    }

    fn down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.drag = Some(e.position);
        self.press = e.position;
        self.dragged = false;
    }
    fn moving(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let d = e.position - self.press;
        self.dragged |= f32::from(d.x).abs() + f32::from(d.y).abs() > 3.;
        if self.dragged {
            self.transform.offset += e.position - from;
            cx.notify();
        }
        self.drag = Some(e.position);
    }
    fn up(&mut self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_none() || self.dragged {
            return;
        }
        let Some(map) = &self.map else { return };
        let q = scene::to_map(self.transform, e.position - self.bounds.get().origin);
        if let Some(i) = map.layout.cards.iter().position(|c| scene::contains(scene::rect(*c), q)) {
            scene::select(&mut self.selected, i, e.modifiers.secondary(cx));
            self.relation = None;
        } else {
            self.relation = map.edges.iter().position(|edge| scene::hit(edge, q, 6. / self.transform.zoom));
            self.selected.clear();
        }
        self.message.clear();
        cx.notify();
    }
    fn jump(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(map) = &self.map else { return };
        let Some(&c) = map.layout.cards.get(i) else { return };
        let area = self.bounds.get().size;
        self.transform.offset = minimap::center_on(
            (c.x as f32 + c.width as f32 / 2., c.y as f32 + c.height as f32 / 2.),
            self.transform.zoom,
            (f32::from(area.width), f32::from(area.height)),
        );
        self.selected = BTreeSet::from([i]);
        self.relation = None;
        cx.notify();
    }
    fn toolbar(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .p_2()
            .bg(p.bg2)
            .child(format!("Mapa · {}", self.db))
            .child(button("er-close", p).child("Fechar").on_click(cx.listener(|_, _, _, cx| cx.emit(ErEvent::Close))))
            .child(button("er-fit", p).child("Ajustar (F)").on_click(cx.listener(|v, _, _, cx| v.fit(cx))))
            .child(button("er-minus", p).child("Diminuir −").on_click(cx.listener(|v, _, _, cx| v.zoom(1. / 1.2, cx))))
            .child(button("er-plus", p).child("Ampliar +").on_click(cx.listener(|v, _, _, cx| v.zoom(1.2, cx))))
            .when(self.map.is_some() && !self.loading, |d| {
                d.child(
                    button("er-svg", p).child("Exportar SVG").on_click(cx.listener(|v, _, _, cx| v.export(false, cx))),
                )
                .child(
                    button("er-png", p).child("Exportar PNG").on_click(cx.listener(|v, _, _, cx| v.export(true, cx))),
                )
                .child(button("er-mermaid", p).child("Copiar Mermaid").on_click(cx.listener(
                    |v, _, _, cx| {
                        if let Some(map) = &v.map {
                            cx.write_to_clipboard(ClipboardItem::new_string(er::mermaid(&map.tables, &map.relations)));
                            v.message = "Mermaid copiado".into();
                            cx.notify();
                        }
                    },
                )))
            })
            .into_any_element()
    }
    fn details(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut d = div().flex().flex_wrap().items_center().gap_2().px_2().py_1();
        if self.focused {
            d = d.child(
                button("er-whole", p).child("Mapa inteiro (Esc)").on_click(cx.listener(|v, _, _, cx| v.back(cx))),
            );
        }
        if let Some(map) = &self.map {
            if !self.selected.is_empty() {
                d = d
                    .child(format!(
                        "{} tabela(s) selecionada(s) · {} para combinar",
                        self.selected.len(),
                        if cx.platform_info().is_mac() { "⌘+clique" } else { "Ctrl+clique" }
                    ))
                    .child(
                        button("er-one", p)
                            .child("Foco: 1 salto")
                            .on_click(cx.listener(|v, _, _, cx| v.focus_on(1, cx))),
                    )
                    .child(
                        button("er-two", p)
                            .child("Foco: 2 saltos")
                            .on_click(cx.listener(|v, _, _, cx| v.focus_on(2, cx))),
                    )
                    .child(
                        button("er-select", p)
                            .child("Gerar SELECT")
                            .on_click(cx.listener(|v, _, _, cx| v.sql(false, cx))),
                    );
                // a tabela selecionada mostra os tipos completos, que o cartão corta
                if let (1, Some(t)) = (self.selected.len(), self.selected.first().and_then(|&i| map.tables.get(i))) {
                    d = d.child(
                        div()
                            .id("er-tipos")
                            .w_full()
                            .max_h(px(140.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .child(format!("{} — tipos completos", t.name))
                            .children(t.columns.iter().map(|c| format!("{}: {}", c.name, c.ty))),
                    );
                }
            }
            if let Some(i) = self.relation {
                let r = &map.relations[i];
                let origin = match r.origin {
                    Origin::Declared => "FK declarada".into(),
                    Origin::Inferred(c) => format!("Deduzida · confiança {}", c.label()),
                };
                d = d
                    .child(format!(
                        "{} ({}) → {} ({}) · {origin}",
                        r.from,
                        r.from_columns.join(", "),
                        r.to,
                        r.to_columns.join(", ")
                    ))
                    .child(
                        button("er-join", p).child("Gerar JOIN").on_click(cx.listener(|v, _, _, cx| v.sql(false, cx))),
                    );
                if matches!(r.origin, Origin::Inferred(_)) {
                    d = d
                        .child(
                            button("er-fk", p).child("Gerar FK").on_click(cx.listener(|v, _, _, cx| v.sql(true, cx))),
                        )
                        .child(
                            div()
                                .text_color(p.warn)
                                .child("O servidor pode recusar a FK: tipos diferentes, MyISAM ou valores órfãos."),
                        );
                    // a conferência lê dados: só para ligação deduzida (a declarada já é FK no banco)
                    d = d.child(
                        button("er-check", p)
                            .child("Conferir nos dados")
                            .on_click(cx.listener(|v, _, window, cx| v.check_link(window, cx)))
                            .test_support(),
                    );
                    if let Some(check) = self.check.as_ref().filter(|c| c.relation == *r) {
                        let mut result = div().id("er-conferencia").w_full().flex().flex_col().gap_1();
                        match &check.lines {
                            None => {
                                result = result.child(format!(
                                    "Conferindo até {} valores, com limite de {} s no servidor…",
                                    er::AMOSTRA,
                                    er::TEMPO_SEGUNDOS
                                ))
                            }
                            Some(lines) => {
                                for line in lines {
                                    result = result.child(line.clone());
                                }
                            }
                        }
                        // a linha flex deixa o botão do tamanho do texto; a coluna o esticaria
                        result = result.child(
                            div().flex().child(
                                button("er-check-sql", p)
                                    .child("Ver SQL")
                                    .on_click(cx.listener(|v, _, _, cx| v.toggle_sql(cx)))
                                    .test_support(),
                            ),
                        );
                        if check.show_sql {
                            result = result.child(
                                div().font_family(Palette::mono(cx)).text_size(px(12.)).child(check.sql.clone()),
                            );
                        }
                        d = d.child(result.test_support());
                    }
                }
            }
        }
        d.into_any_element()
    }
}

impl Render for ErView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::of(cx);
        if !self.fitted {
            self.fit(cx);
        }
        let mut body = div()
            .key_context("ErView")
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &FitMap, _, cx| v.fit(cx)))
            .on_action(cx.listener(|v, _: &ZoomIn, _, cx| v.zoom(1.2, cx)))
            .on_action(cx.listener(|v, _: &ZoomOut, _, cx| v.zoom(1. / 1.2, cx)))
            .on_action(cx.listener(|v, _: &Back, _, cx| v.back(cx)))
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden();
        let bounds = self.bounds.clone();
        let weak = cx.entity().downgrade();
        let needs_fit = !self.fitted;
        body = body.child(
            canvas(
                move |b, window, cx| {
                    bounds.set(b);
                    if needs_fit {
                        window.defer(cx, move |_, cx| {
                            _ = weak.update(cx, |v, cx| v.fit(cx));
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        );
        if self.loading {
            body = body.child(div().p_4().child("Lendo e organizando o mapa…"));
        } else if let Some(map) = self.map.clone() {
            if map.tables.is_empty() {
                body = body.child(div().p_4().child("Sem tabelas no mapa"));
            }
            let t = self.transform;
            let view = scene::viewport(t, self.bounds.get());
            let edges: Vec<_> = map
                .edges
                .iter()
                .enumerate()
                .filter(|(_, e)| scene::intersects(e.bounds, view))
                .map(|(i, e)| (e.clone(), self.relation == Some(i)))
                .collect();
            let (edge, hot) = (p.pv_edge, p.acc);
            body = body
                .on_mouse_down(MouseButton::Left, cx.listener(Self::down))
                .on_mouse_move(cx.listener(Self::moving))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::up))
                .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                    v.transform = v.transform.zoomed_at(
                        (f32::from(e.delta.pixel_delta(px(20.)).y) / 400.).exp(),
                        e.position - v.bounds.get().origin,
                    );
                    cx.notify();
                }))
                .child(
                    canvas(|_, _, _| (), move |b, _, window, _| scene::paint(&edges, b, t, edge, hot, window))
                        .absolute()
                        .size_full(),
                );
            for (i, c) in map.layout.cards.iter().enumerate().filter(|(_, c)| scene::intersects(scene::rect(**c), view))
            {
                let at = t.at(c.x as f32, c.y as f32);
                let table = &map.tables[i];
                let mut card = div()
                    .absolute()
                    .left(at.x)
                    .top(at.y)
                    .w(px(c.width as f32 * t.zoom))
                    .h(px(c.height as f32 * t.zoom))
                    .bg(p.pv_node)
                    .border_1()
                    .border_color(if self.selected.contains(&i) { p.acc } else { p.line })
                    .rounded(px(5.));
                if scene::intersects([c.x as f32, c.y as f32, c.width as f32, er::CARD_HEADER_HEIGHT as f32], view) {
                    let nome = table.name.clone();
                    card = card.child(
                        div()
                            .id(format!("er-titulo-{i}"))
                            .absolute()
                            // o texto cabe entre as bordas do cartão; o que passa é cortado com reticências
                            .left(px(8. * t.zoom))
                            .right(px(8. * t.zoom))
                            .top(px(6. * t.zoom))
                            .text_size(px(14. * t.zoom))
                            .text_color(p.acc)
                            .truncate()
                            .tooltip(move |window, cx| Tooltip::new(nome.clone()).build(window, cx))
                            .child(table.name.clone()),
                    );
                }
                for (j, col) in table.columns.iter().enumerate() {
                    let y = er::CARD_HEADER_HEIGHT as f32 + j as f32 * er::CARD_ROW_HEIGHT as f32;
                    if !scene::intersects(
                        [c.x as f32, c.y as f32 + y, c.width as f32, er::CARD_ROW_HEIGHT as f32],
                        view,
                    ) {
                        continue;
                    }
                    // a dica traz o tipo completo (`enum(...)`), que a linha do cartão não mostra
                    let tipo = format!("{}: {}", col.name, col.ty);
                    card = card.child(
                        div()
                            .id(format!("er-coluna-{i}-{j}"))
                            .absolute()
                            .left(px(8. * t.zoom))
                            .right(px(8. * t.zoom))
                            .top(px(y * t.zoom))
                            .text_size(px(12. * t.zoom))
                            .text_color(if col.primary || col.indexed { p.acc } else { p.fg })
                            .truncate()
                            .tooltip(move |window, cx| Tooltip::new(tipo.clone()).build(window, cx))
                            .child(er::card_row(col)),
                    );
                }
                body = body.child(card);
            }
            body = body.children(self.mini(&map, &p, cx));
        } else if !self.message.is_empty() {
            body = body.child(
                button("er-retry", &p)
                    .child("Tentar de novo")
                    .on_click(cx.listener(|v, _, _, cx| v.carregar(cx)))
                    .test_support(),
            );
        }
        let query = self.search.read(cx).value().to_lowercase();
        let mut results = div().id("er-search-results").max_h(px(100.)).overflow_y_scroll().flex().flex_wrap().gap_2();
        if !query.is_empty()
            && let Some(map) = &self.map
        {
            let matches: Vec<_> =
                map.tables.iter().enumerate().filter(|(_, t)| t.name.to_lowercase().contains(&query)).collect();
            if matches.is_empty() {
                results = results.child("Nenhuma tabela com esse nome");
            }
            for (i, table) in matches {
                results = results.child(button(("er-found", i), &p).child(table.name.clone()).on_click(cx.listener(
                    move |v, _, window, cx| {
                        v.jump(i, cx);
                        v.focus.focus(window, cx);
                    },
                )));
            }
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg)
            .text_color(p.fg)
            // Ctrl+Enter, F5, Ctrl+E e Ctrl+Shift+Enter, de dentro do mapa ou da busca: só revelam
            // o editor (ErEvent::Close); executar fica para o próximo acionamento, lá
            .on_action(cx.listener(|_, _: &RunStatement, _, cx| cx.emit(ErEvent::Close)))
            .on_action(cx.listener(|_, _: &ExplainStatement, _, cx| cx.emit(ErEvent::Close)))
            .on_action(cx.listener(|_, _: &RunScript, _, cx| cx.emit(ErEvent::Close)))
            .child(self.toolbar(&p, cx))
            .child(
                div()
                    .key_context("ErSearch")
                    .on_action(cx.listener(|v, _: &VoltarBusca, window, cx| v.voltar_busca(window, cx)))
                    .child(Input::new(&self.search)),
            )
            .child(results)
            .when(!self.loading, |d| d.child(self.details(&p, cx)))
            .when(!self.message.is_empty(), |d| d.child(div().px_2().text_color(p.warn).child(self.message.clone())))
            .child(body)
    }
}

impl ErView {
    fn mini(&self, map: &Map, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_kit::{fill, outline, size};
        let area = self.bounds.get().size;
        let area = (f32::from(area.width), f32::from(area.height));
        let (w, h) = (map.layout.width as f32 + 48., map.layout.height as f32);
        if !minimap::visible(self.transform, w, h, area) {
            return None;
        }
        let (s, ox, oy) = minimap::fit(w, h);
        let cards = map.layout.cards.clone();
        let bounds = self.mini_bounds.clone();
        let (color, accent) = (p.mut_, p.acc);
        let view = scene::viewport(self.transform, self.bounds.get());
        Some(
            div()
                .id("er-mini")
                .absolute()
                .right(px(10.))
                .bottom(px(10.))
                .w(px(minimap::W))
                .h(px(minimap::H))
                .bg(p.bg2)
                .border_1()
                .border_color(p.line)
                .overflow_hidden()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                        v.drag = None;
                        v.mini_jump(e.position, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                    if e.pressed_button == Some(MouseButton::Left) {
                        v.mini_jump(e.position, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    canvas(
                        move |b, _, _| bounds.set(b),
                        move |b, _, window, _| {
                            let mapped = |r: [f32; 4]| {
                                Bounds::new(
                                    b.origin + point(px(ox + (r[0] + 20.) * s), px(oy + (r[1] + 20.) * s)),
                                    size(px((r[2] * s).max(1.5)), px((r[3] * s).max(1.5))),
                                )
                            };
                            for c in &cards {
                                window.paint_quad(fill(mapped(scene::rect(*c)), color));
                            }
                            window.paint_quad(outline(mapped(view), accent, Default::default()));
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .into_any_element(),
        )
    }
    fn mini_jump(&mut self, p: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(map) = &self.map else { return };
        let b = self.mini_bounds.get();
        let target = minimap::to_plan(
            (f32::from(p.x - b.origin.x), f32::from(p.y - b.origin.y)),
            map.layout.width as f32 + 48.,
            map.layout.height as f32,
        );
        let area = self.bounds.get().size;
        self.transform.offset =
            minimap::center_on(target, self.transform.zoom, (f32::from(area.width), f32::from(area.height)));
        cx.notify();
    }
}

#[cfg(test)]
mod tests;
