//! Lateral da v1: filtro, ⟳ (relê o schema), tabelas em mono com ≡ para ver as colunas e a
//! contagem no rodapé. Clique no nome abre `SELECT` numa aba nova e executa. Abaixo das tabelas,
//! os objetos do banco (#35) em grupos recolhíveis: clique abre a definição numa aba nova, sem
//! executar; "DDL" de tabela e view faz o mesmo. No topo, o seletor "Tabelas | Consultas" troca
//! para a lista de consultas salvas (`consultas.rs`, #34).
use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px, uniform_list,
};
use mygui_db::DbResult;
use mygui_db::Schema;
use mygui_db::objects::{DbObjects, ObjectKind};

use super::consultas::Modo;
use super::{AiRuntime, MainWindow};
use crate::connection::{Connection, ObjectsRead};
use crate::theme::Palette;
use crate::widgets::{button, segmented};

/// Altura de toda linha da lista (a da v1): o `uniform_list` mede só a primeira.
const ROW_H: f32 = 29.;

/// Grupos de objetos da lateral, na ordem de exibição.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Group {
    Procedures,
    Functions,
    Triggers,
    Events,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Self::Procedures => "Procedures",
            Self::Functions => "Functions",
            Self::Triggers => "Triggers",
            Self::Events => "Events",
        }
    }

    fn kind(self) -> ObjectKind {
        match self {
            Self::Procedures => ObjectKind::Procedure,
            Self::Functions => ObjectKind::Function,
            Self::Triggers => ObjectKind::Trigger,
            Self::Events => ObjectKind::Event,
        }
    }
}

/// Uma linha da lista: tabela ou coluna de uma tabela aberta, ou grupo e objeto do banco.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    Table {
        name: SharedString,
        open: bool,
        view: bool,
    },
    Column {
        name: SharedString,
        ty: SharedString,
        primary: bool,
    },
    /// Colunas da tabela aberta ainda sendo lidas (sob demanda).
    Loading,
    /// Cabeçalho de um grupo: a contagem, ou o motivo de o tipo não ter sido lido.
    Group {
        group: Group,
        label: SharedString,
        error: bool,
        open: bool,
    },
    /// Procedure, function, trigger ou event. O detalhe é a tabela e o momento e evento do
    /// trigger, ou o estado do event.
    Object {
        kind: ObjectKind,
        name: SharedString,
        detail: SharedString,
    },
    /// A leitura dos objetos falhou por inteiro (ex.: a conexão caiu).
    Notice(SharedString),
}

/// O que a lateral mostra dos objetos do banco: a leitura (se já houve), os grupos recolhidos e a
/// conexão da aba ativa, dona das definições que um clique abre.
pub(super) struct ObjectsView {
    pub read: Option<Arc<ObjectsRead>>,
    pub collapsed: HashSet<Group>,
    pub conn: Entity<Connection>,
}

/// Um tipo de objeto. Filtra por referência: nome e detalhe só são montados para as linhas que
/// vão aparecer (grupo recolhido não monta nenhum). Erro vira cabeçalho com o motivo.
fn group_rows<T>(
    group: Group,
    lida: &DbResult<Vec<T>>,
    needle: &str,
    collapsed: &HashSet<Group>,
    nome: impl Fn(&T) -> &str,
    detalhe: impl Fn(&T) -> String,
) -> Vec<Row> {
    let itens = match lida {
        Ok(itens) => itens,
        Err(motivo) => {
            let label = format!("{} — {motivo}", group.title());
            return vec![Row::Group { group, label: label.into(), error: true, open: false }];
        }
    };
    let casam: Vec<&T> = itens.iter().filter(|t| nome(t).to_lowercase().contains(needle)).collect();
    if casam.is_empty() {
        return vec![];
    }
    let open = !collapsed.contains(&group);
    let mut out =
        vec![Row::Group { group, label: format!("{} ({})", group.title(), casam.len()).into(), error: false, open }];
    if open {
        out.extend(casam.into_iter().map(|t| Row::Object {
            kind: group.kind(),
            name: nome(t).into(),
            detail: detalhe(t).into(),
        }));
    }
    out
}

/// Linhas dos objetos do banco, grupo a grupo, na ordem da lateral. O filtro vale para o nome
/// (`needle` já vem em minúsculas, como o da tabela). Grupo sem item que case some, a menos que o
/// tipo não tenha sido lido. Recolhido, mostra só o cabeçalho.
fn object_rows(read: &ObjectsRead, needle: &str, collapsed: &HashSet<Group>) -> Vec<Row> {
    let objects: &DbObjects = match &read.result {
        Ok(objects) => objects,
        Err(motivo) => return vec![Row::Notice(format!("Objetos: {motivo}").into())],
    };
    let mut out = vec![];
    out.extend(group_rows(
        Group::Procedures,
        &objects.procedures,
        needle,
        collapsed,
        |n| n.as_str(),
        |_| String::new(),
    ));
    out.extend(group_rows(Group::Functions, &objects.functions, needle, collapsed, |n| n.as_str(), |_| String::new()));
    out.extend(group_rows(
        Group::Triggers,
        &objects.triggers,
        needle,
        collapsed,
        |t| t.name.as_str(),
        |t| format!("{} · {} {}", t.table, t.timing, t.event),
    ));
    out.extend(group_rows(
        Group::Events,
        &objects.events,
        needle,
        collapsed,
        |e| e.name.as_str(),
        |e| e.status.clone(),
    ));
    out
}

/// Linhas da lista (tabelas, com as colunas das abertas, e depois os objetos) e quantas tabelas
/// casam com o filtro.
fn rows(
    schema: &Schema,
    needle: &str,
    open: &HashSet<String>,
    read: Option<&ObjectsRead>,
    collapsed: &HashSet<Group>,
) -> (Vec<Row>, usize) {
    let mut out = vec![];
    let mut shown = 0;
    for t in schema.tables.iter().filter(|t| t.name.to_lowercase().contains(needle)) {
        shown += 1;
        let is_open = open.contains(&t.name);
        out.push(Row::Table { name: t.name.clone().into(), open: is_open, view: t.view });
        if is_open && !t.loaded {
            out.push(Row::Loading);
        } else if is_open {
            out.extend(t.columns.iter().map(|c| Row::Column {
                name: c.name.clone().into(),
                ty: c.ty.clone().into(),
                primary: c.primary,
            }));
        }
    }
    if let Some(read) = read {
        out.extend(object_rows(read, needle, collapsed));
    }
    (out, shown)
}

/// O seletor "Tabelas | Consultas" no topo da lateral (o `segmented` da v1). Trocar de modo pela
/// janela, que relê as consultas quando é o caso.
pub(super) fn selector(modo: Modo, win: Entity<MainWindow>, p: &Palette) -> AnyElement {
    // o padding fica no pai: o segmented ocupa a largura da lateral sem estourar a borda
    div()
        .p_2()
        .child(segmented(
            "sidebar-modo",
            &[(Modo::Tabelas, "Tabelas"), (Modo::Consultas, "Consultas")],
            modo,
            p,
            move |m, window, cx| win.update(cx, |w, cx| w.set_modo(m, window, cx)),
        ))
        .into_any_element()
}

/// A alça de arrasto da largura, na borda direita da lateral (as duas telas usam a mesma).
pub(super) fn resize_handle(p: &Palette, cx: &mut Context<MainWindow>) -> AnyElement {
    div()
        .id("sidebar-resize")
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(-3.))
        .w(px(6.))
        .cursor_col_resize()
        .hover(|s| s.bg(p.acc.opacity(0.35)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.resizing_sidebar = true;
                cx.stop_propagation();
            }),
        )
        .into_any_element()
}

pub(super) fn render(
    filter: &Entity<InputState>,
    schema: &Schema,
    open: &HashSet<String>,
    objects: &ObjectsView,
    width: f32,
    p: &Palette,
    cx: &mut Context<MainWindow>,
) -> AnyElement {
    // esta lateral é só a de tabelas: o seletor de modo é montado aqui
    let selector = selector(Modo::Tabelas, cx.entity(), p);
    let needle = filter.read(cx).value().trim().to_lowercase();
    let (list, shown) = rows(schema, &needle, open, objects.read.as_deref(), &objects.collapsed);
    let count = format!("{shown}/{} tabelas", schema.tables.len());
    let (hover, mut_, line, fg, err) = (p.bg3, p.mut_, p.line, p.fg, p.err);
    let mono = Palette::mono(cx);
    let conn = objects.conn.clone();
    // o detalhe de um objeto (tabela e momento e evento do trigger) não come o nome
    let detail_w = width * 0.45;
    let list = uniform_list(
        "tables",
        list.len(),
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            range
                .map(|i| match list[i].clone() {
                    Row::Table { name, open, view } => div()
                        .id(i)
                        .h(px(ROW_H))
                        .w_full()
                        .flex()
                        .items_center()
                        .px(px(10.))
                        .cursor_pointer()
                        .hover(|s| s.bg(hover))
                        .on_click(cx.listener({
                            let name = name.clone();
                            move |this, _, window, cx| {
                                this.open_table(&name, window, cx);
                            }
                        }))
                        .child(
                            div().flex_1().truncate().font_family(mono.clone()).text_size(px(12.5)).child(name.clone()),
                        )
                        .child(
                            div()
                                .id(("info", i))
                                .px(px(4.))
                                .rounded(px(4.))
                                .text_color(mut_)
                                .hover(|s| s.bg(line).text_color(fg))
                                .tooltip(|window, cx| Tooltip::new("Estrutura (DESCRIBE)").build(window, cx))
                                .on_click(cx.listener({
                                    let name = name.clone();
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_structure(&name, window, cx);
                                    }
                                }))
                                .child("ⓘ"),
                        )
                        .when(!view, |d| {
                            d.child(
                                div()
                                    .id(("idx", i))
                                    .px(px(4.))
                                    .rounded(px(4.))
                                    .text_color(mut_)
                                    .hover(|s| s.bg(line).text_color(fg))
                                    .tooltip(|window, cx| Tooltip::new("Índices (SHOW INDEX)").build(window, cx))
                                    .on_click(cx.listener({
                                        let name = name.clone();
                                        move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.open_indexes(&name, window, cx);
                                        }
                                    }))
                                    .child("⌗"),
                            )
                        })
                        .children((!view).then(|| {
                            let name = name.clone();
                            div()
                                .id(("editar", i))
                                .px(px(4.))
                                .rounded(px(4.))
                                .text_color(mut_)
                                .hover(|s| s.bg(line).text_color(fg))
                                .tooltip(|window, cx| Tooltip::new("Editar estrutura…").build(window, cx))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_table_editor(Some(name.to_string()), window, cx);
                                }))
                                .child("✎")
                        }))
                        .child({
                            let (conn, name) = (conn.clone(), name.clone());
                            div()
                                .id(("ddl", i))
                                .px(px(4.))
                                .rounded(px(4.))
                                .text_color(mut_)
                                .hover(|s| s.bg(line).text_color(fg))
                                .tooltip(|window, cx| Tooltip::new("Ver DDL (SHOW CREATE)").build(window, cx))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    let kind = if view { ObjectKind::View } else { ObjectKind::Table };
                                    this.open_definition(&conn, kind, &name, window, cx);
                                }))
                                .child("DDL")
                        })
                        // ✨ Documentar com IA: só para tabela, e só com o assistente ligado (#40)
                        .children((!view && cx.try_global::<AiRuntime>().is_some_and(AiRuntime::is_enabled)).then(
                            || {
                                let name = name.clone();
                                div()
                                    .id(("doc", i))
                                    .px(px(4.))
                                    .rounded(px(4.))
                                    .text_color(mut_)
                                    .hover(|s| s.bg(line).text_color(fg))
                                    .tooltip(|window, cx| {
                                        Tooltip::new("Documentar com IA (só o schema vai ao modelo)").build(window, cx)
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.revelar_aba(window, cx);
                                        let name = name.clone();
                                        this.active_tab()
                                            .clone()
                                            .update(cx, |t, cx| t.documentar_ai(&name, window, cx));
                                    }))
                                    .child("✨")
                            },
                        ))
                        .child(
                            div()
                                .id(("cols", i))
                                .px(px(4.))
                                .rounded(px(4.))
                                .text_color(mut_)
                                .when(open, |d| d.text_color(fg))
                                .hover(|s| s.bg(line).text_color(fg))
                                .tooltip(|window, cx| Tooltip::new("Colunas").build(window, cx))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_columns(&name, cx);
                                }))
                                .child("≡"),
                        ),
                    Row::Column { name, ty, primary } => div()
                        .id(i)
                        .h(px(ROW_H))
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl(px(24.))
                        .pr(px(10.))
                        .font_family(mono.clone())
                        .text_size(px(12.))
                        .child(div().truncate().when(primary, |d| d.underline()).child(name))
                        .child(div().flex_1())
                        .child(div().text_color(mut_).truncate().child(ty)),
                    Row::Loading => div()
                        .id(i)
                        .h(px(ROW_H))
                        .w_full()
                        .flex()
                        .items_center()
                        .pl(px(24.))
                        .text_size(px(12.))
                        .text_color(mut_)
                        .child("carregando colunas…"),
                    Row::Group { group, label, error, open } => {
                        let tip = label.clone();
                        let chevron = match (error, open) {
                            (true, _) => "",
                            (false, true) => "▾",
                            (false, false) => "▸",
                        };
                        div()
                            .id(("grupo", i))
                            .h(px(ROW_H))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px(px(10.))
                            .text_size(px(12.))
                            // erro não recolhe: não há itens para mostrar ou esconder
                            .when(!error, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(hover))
                                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(group, cx)))
                            })
                            .when(error, |d| d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
                            .child(div().w(px(12.)).flex_none().text_color(mut_).child(chevron))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(if error { err } else { fg })
                                    .child(label),
                            )
                    }
                    Row::Object { kind, name, detail } => {
                        let full: SharedString =
                            if detail.is_empty() { name.clone() } else { format!("{name} · {detail}").into() };
                        div()
                            .id(i)
                            .h(px(ROW_H))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .pl(px(24.))
                            .pr(px(10.))
                            .font_family(mono.clone())
                            .text_size(px(12.))
                            .cursor_pointer()
                            .hover(|s| s.bg(hover))
                            .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                            .on_click(cx.listener({
                                let (conn, name) = (conn.clone(), name.clone());
                                move |this, _, window, cx| this.open_definition(&conn, kind, &name, window, cx)
                            }))
                            .child(div().flex_1().min_w_0().truncate().child(name))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(px(detail_w))
                                    .min_w_0()
                                    .text_color(mut_)
                                    .truncate()
                                    .child(detail),
                            )
                    }
                    Row::Notice(text) => {
                        let tip = text.clone();
                        div()
                            .id(i)
                            .h(px(ROW_H))
                            .w_full()
                            .flex()
                            .items_center()
                            .pl(px(10.))
                            .pr(px(10.))
                            .text_size(px(12.))
                            .text_color(err)
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            .child(div().flex_1().min_w_0().truncate().child(text))
                    }
                })
                .collect()
        }),
    )
    .flex_1();
    div()
        .relative()
        .flex()
        .flex_col()
        .w(px(width))
        .flex_none()
        .min_h_0()
        .bg(p.bg2)
        .border_r_1()
        .border_color(p.line)
        .child(selector)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .p_2()
                .child(div().flex_1().child(Input::new(filter)))
                .child(
                    button("er-map", p)
                        .tooltip(|window, cx| {
                            Tooltip::new("Copiar o mapa do banco (Mermaid erDiagram, com FKs deduzidas)")
                                .build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, window, cx| this.copy_er_map(window, cx)))
                        .child("◫"),
                )
                .child(button("reload", p).on_click(cx.listener(|this, _, _, cx| this.reload_schema(cx))).child("⟳"))
                .child(
                    button("nova-tabela", p)
                        .tooltip(|window, cx| Tooltip::new("Criar tabela…").build(window, cx))
                        .on_click(cx.listener(|this, _, window, cx| this.open_table_editor(None, window, cx)))
                        .child("＋"),
                ),
        )
        .child(list)
        .child(
            div().px(px(10.)).py_1().text_size(px(12.)).text_color(mut_).border_t_1().border_color(p.line).child(count),
        )
        .child(resize_handle(p, cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mygui_db::objects::{EventInfo, TriggerInfo};
    use mygui_db::{DbError, TableInfo};

    fn leitura(objects: DbObjects) -> ObjectsRead {
        ObjectsRead { db: "app".into(), result: Ok(objects) }
    }

    fn vazio() -> DbObjects {
        DbObjects { procedures: Ok(vec![]), functions: Ok(vec![]), triggers: Ok(vec![]), events: Ok(vec![]) }
    }

    fn tabela(name: &str) -> TableInfo {
        TableInfo { name: name.into(), view: false, loaded: false, columns: vec![] }
    }

    #[test]
    fn grupo_vazio_nao_ocupa_linha() {
        assert!(object_rows(&leitura(vazio()), "", &HashSet::new()).is_empty());
    }

    #[test]
    fn grupos_seguem_a_ordem_da_lateral_com_a_contagem() {
        let objects = DbObjects {
            procedures: Ok(vec!["p_zeta".into(), "p_alfa".into()]),
            functions: Ok(vec![]),
            triggers: Ok(vec![TriggerInfo {
                name: "trg".into(),
                table: "pedido".into(),
                timing: "BEFORE".into(),
                event: "INSERT".into(),
            }]),
            events: Ok(vec![EventInfo { name: "ev".into(), status: "ENABLED".into() }]),
        };
        let rows = object_rows(&leitura(objects), "", &HashSet::new());
        assert_eq!(
            rows,
            vec![
                Row::Group { group: Group::Procedures, label: "Procedures (2)".into(), error: false, open: true },
                Row::Object { kind: ObjectKind::Procedure, name: "p_zeta".into(), detail: "".into() },
                Row::Object { kind: ObjectKind::Procedure, name: "p_alfa".into(), detail: "".into() },
                Row::Group { group: Group::Triggers, label: "Triggers (1)".into(), error: false, open: true },
                Row::Object { kind: ObjectKind::Trigger, name: "trg".into(), detail: "pedido · BEFORE INSERT".into() },
                Row::Group { group: Group::Events, label: "Events (1)".into(), error: false, open: true },
                Row::Object { kind: ObjectKind::Event, name: "ev".into(), detail: "ENABLED".into() },
            ]
        );
    }

    #[test]
    fn erro_de_um_tipo_so_aparece_no_grupo_dele() {
        let motivo = DbError::Edit("Sem permissão para ver os objetos.".into()).to_string();
        let objects = DbObjects {
            procedures: Err(DbError::Edit("Sem permissão para ver os objetos.".into())),
            functions: Ok(vec!["f".into()]),
            triggers: Ok(vec![]),
            events: Ok(vec![]),
        };
        let rows = object_rows(&leitura(objects), "", &HashSet::new());
        assert_eq!(
            rows,
            vec![
                Row::Group {
                    group: Group::Procedures,
                    label: format!("Procedures — {motivo}").into(),
                    error: true,
                    open: false,
                },
                Row::Group { group: Group::Functions, label: "Functions (1)".into(), error: false, open: true },
                Row::Object { kind: ObjectKind::Function, name: "f".into(), detail: "".into() },
            ]
        );
    }

    #[test]
    fn filtro_vale_para_os_objetos_sem_diferenca_de_caixa() {
        let objects = DbObjects {
            procedures: Ok(vec!["Lista_Pedidos".into(), "outra".into()]),
            functions: Ok(vec!["f_total".into()]),
            triggers: Ok(vec![]),
            events: Ok(vec![]),
        };
        let rows = object_rows(&leitura(objects), "pedido", &HashSet::new());
        assert_eq!(
            rows,
            vec![
                Row::Group { group: Group::Procedures, label: "Procedures (1)".into(), error: false, open: true },
                Row::Object { kind: ObjectKind::Procedure, name: "Lista_Pedidos".into(), detail: "".into() },
            ]
        );
    }

    #[test]
    fn grupo_recolhido_mostra_so_o_cabecalho() {
        let objects = DbObjects {
            procedures: Ok(vec!["p".into()]),
            functions: Ok(vec![]),
            triggers: Ok(vec![]),
            events: Ok(vec![EventInfo { name: "ev".into(), status: "DISABLED".into() }]),
        };
        let collapsed = HashSet::from([Group::Procedures]);
        let rows = object_rows(&leitura(objects), "", &collapsed);
        assert_eq!(
            rows,
            vec![
                Row::Group { group: Group::Procedures, label: "Procedures (1)".into(), error: false, open: false },
                Row::Group { group: Group::Events, label: "Events (1)".into(), error: false, open: true },
                Row::Object { kind: ObjectKind::Event, name: "ev".into(), detail: "DISABLED".into() },
            ]
        );
    }

    #[test]
    fn leitura_que_falhou_por_inteiro_vira_um_aviso() {
        let read = ObjectsRead { db: "app".into(), result: Err("conexão caiu".into()) };
        assert_eq!(object_rows(&read, "", &HashSet::new()), vec![Row::Notice("Objetos: conexão caiu".into())]);
    }

    #[test]
    fn lista_tem_objetos_depois_das_tabelas_e_o_filtro_vale_para_os_dois() {
        let schema = Schema { db: "app".into(), tables: vec![tabela("pedido"), tabela("cliente")] };
        let read = leitura(DbObjects {
            procedures: Ok(vec!["p_pedido".into()]),
            functions: Ok(vec![]),
            triggers: Ok(vec![]),
            events: Ok(vec![]),
        });
        let (linhas, shown) = rows(&schema, "pedido", &HashSet::new(), Some(&read), &HashSet::new());
        assert_eq!(shown, 1);
        assert_eq!(
            linhas,
            vec![
                Row::Table { name: "pedido".into(), open: false, view: false },
                Row::Group { group: Group::Procedures, label: "Procedures (1)".into(), error: false, open: true },
                Row::Object { kind: ObjectKind::Procedure, name: "p_pedido".into(), detail: "".into() },
            ]
        );
    }

    #[test]
    fn filtro_que_so_acha_objeto_zera_as_tabelas_e_mantem_o_erro_visivel() {
        let schema = Schema { db: "app".into(), tables: vec![tabela("cliente")] };
        let motivo = DbError::Edit("sem acesso".into()).to_string();
        let read = leitura(DbObjects {
            procedures: Err(DbError::Edit("sem acesso".into())),
            functions: Ok(vec!["f_pedido".into()]),
            triggers: Ok(vec![]),
            events: Ok(vec![]),
        });
        let (linhas, shown) = rows(&schema, "pedido", &HashSet::new(), Some(&read), &HashSet::new());
        // nenhuma tabela casa, e a função que casa aparece; o erro de procedures continua visível
        assert_eq!(shown, 0);
        assert_eq!(
            linhas,
            vec![
                Row::Group {
                    group: Group::Procedures,
                    label: format!("Procedures — {motivo}").into(),
                    error: true,
                    open: false,
                },
                Row::Group { group: Group::Functions, label: "Functions (1)".into(), error: false, open: true },
                Row::Object { kind: ObjectKind::Function, name: "f_pedido".into(), detail: "".into() },
            ]
        );
    }
}
