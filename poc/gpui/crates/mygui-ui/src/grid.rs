//! Grade de resultado virtualizada (só as linhas visíveis são desenhadas), no visual da v1:
//! mono 13, cabeçalho bg3 em negrito, números à direita, coluna # com fundo, zebra e filtro.
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClickEvent, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use mygui_db::{ForeignKey, ResultSet};

use crate::theme::Palette;

/// Altura de linha da v1: 3 + 13 × 1,4 + 3 + borda.
pub const ROW_HEIGHT: f32 = 25.;
/// Largura de um caractere da fonte mono a 13 px, para estimar a largura das colunas.
const CHAR_W: f32 = 7.9;

pub enum Source {
    Result(Arc<ResultSet>),
    /// Dados gerados na hora, para medir a rolagem de 100 mil × 50 sem depender do banco.
    Synthetic {
        rows: usize,
        cols: usize,
    },
}

/// Abrir o registro apontado por uma FK: (SQL, título da aba, numa aba nova?).
pub type FollowFk = Rc<dyn Fn(String, String, bool, &mut Window, &mut App)>;

/// Uma FK ligada às colunas do resultado: `columns[i]` é a posição da coluna `fk.columns[i]`.
struct FkLink {
    fk: ForeignKey,
    columns: Vec<usize>,
}

pub struct ResultGrid {
    source: Source,
    columns: Vec<Column>,
    numeric: Vec<bool>,
    /// Linhas que passam no filtro (`None` = todas).
    visible: Option<Vec<usize>>,
    /// Coluna do resultado → FK que passa por ela (como o `fkMap` da v1).
    fks: HashMap<usize, Rc<FkLink>>,
    follow: Option<FollowFk>,
}

impl ResultGrid {
    /// `available`: largura da área da grade. Como a `<table>` da v1, as colunas crescem na mesma
    /// proporção quando somadas não a preenchem.
    pub fn new(source: Source, available: f32) -> Self {
        let (names, numeric): (Vec<String>, Vec<bool>) = match &source {
            Source::Result(r) => (r.columns.clone(), r.numeric.clone()),
            Source::Synthetic { cols, .. } => {
                ((0..*cols).map(|c| format!("coluna_{c}")).collect(), (0..*cols).map(|c| c % 5 == 0).collect())
            }
        };
        let mut grid =
            ResultGrid { source, columns: vec![], numeric, visible: None, fks: HashMap::new(), follow: None };
        let digits = grid.rows().max(1).to_string().len() as f32;
        let index_w = digits * CHAR_W + 26.;
        let mut columns = vec![Column::new("#", "#").width(px(index_w)).fixed_left().resizable(false).p_0()];
        let mut widths = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            // largura pelo maior texto entre o nome e as primeiras 200 linhas, como a tabela da v1
            let longest = (0..grid.rows().min(200))
                .filter_map(|r| grid.cell(r, i).map(|s| s.chars().count()))
                .chain([name.chars().count() + 2])
                .max()
                .unwrap_or(4) as f32;
            widths.push((longest * CHAR_W + 26.).clamp(48., 460.));
        }
        let used: f32 = widths.iter().sum();
        let grow = if used > 0.0 { ((available - index_w) / used).max(1.0) } else { 1.0 };
        for (i, (name, w)) in names.iter().zip(widths).enumerate() {
            let col = Column::new(SharedString::from(format!("c{i}")), SharedString::from(name.clone()))
                .width(px((w * grow).floor()))
                .p_0();
            columns.push(col);
        }
        grid.columns = columns;
        grid
    }

    /// Liga as FKs da tabela às colunas do resultado pelo nome; FK com coluna fora do
    /// resultado fica de fora (como na v1).
    pub fn set_foreign_keys(&mut self, fks: Vec<ForeignKey>, follow: FollowFk) {
        let Source::Result(r) = &self.source else { return };
        for fk in fks {
            let columns: Option<Vec<usize>> =
                fk.columns.iter().map(|c| r.columns.iter().position(|x| x == c)).collect();
            let Some(columns) = columns else { continue };
            let link = Rc::new(FkLink { fk, columns });
            for &j in &link.columns {
                self.fks.entry(j).or_insert_with(|| link.clone());
            }
        }
        self.follow = Some(follow);
    }

    /// SQL do registro apontado pela FK da coluna `col` na linha `row` (da fonte).
    fn fk_target(&self, row: usize, col: usize) -> Option<(String, String)> {
        let link = self.fks.get(&col)?;
        let values: Option<Vec<(String, bool)>> =
            link.columns.iter().map(|&j| self.cell(row, j).map(|v| (v.to_string(), self.numeric[j]))).collect();
        let values = values?;
        let refs: Vec<(&str, bool)> = values.iter().map(|(v, n)| (v.as_str(), *n)).collect();
        Some((link.fk.lookup_sql(&refs), link.fk.ref_table.clone()))
    }

    fn total(&self) -> usize {
        match &self.source {
            Source::Result(r) => r.rows.len(),
            Source::Synthetic { rows, .. } => *rows,
        }
    }

    /// Linhas mostradas (depois do filtro).
    pub fn rows(&self) -> usize {
        self.visible.as_ref().map_or_else(|| self.total(), Vec::len)
    }

    /// Filtra as linhas que contêm `text` em alguma célula, sem diferenciar maiúsculas.
    pub fn set_filter(&mut self, text: &str) {
        let needle = text.trim().to_lowercase();
        self.visible = (!needle.is_empty()).then(|| {
            (0..self.total())
                .filter(|&r| {
                    (0..self.numeric.len()).any(|c| self.cell(r, c).is_some_and(|s| s.to_lowercase().contains(&needle)))
                })
                .collect()
        });
    }

    fn source_row(&self, row: usize) -> usize {
        self.visible.as_ref().map_or(row, |v| v[row])
    }

    fn cell(&self, row: usize, col: usize) -> Option<SharedString> {
        match &self.source {
            Source::Result(r) => r.rows[row][col].as_deref().map(|s| SharedString::from(s.replace('\n', "⏎"))),
            Source::Synthetic { cols, .. } => match col % 5 {
                0 => Some(format!("{}", row * cols + col).into()),
                1 => Some(format!("nome_{row}_{col}").into()),
                2 => Some(format!("2026-{:02}-{:02} 12:{:02}:00", row % 12 + 1, row % 28 + 1, col % 60).into()),
                3 => Some(format!("{}.{:02}", row * 7 % 10_000, col).into()),
                _ => (!row.is_multiple_of(7)).then(|| SharedString::from(format!("texto {row} da coluna {col}"))),
            },
        }
    }
}

impl TableDelegate for ResultGrid {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let p = Palette::of(cx);
        div()
            .size_full()
            .flex()
            .items_center()
            .px(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .border_r_1()
            .border_color(p.line)
            .when(col_ix == 0, |d| d.bg(p.bg2).justify_end().text_color(p.mut_))
            .child(self.columns[col_ix].name.clone())
            .when(col_ix > 0 && self.fks.contains_key(&(col_ix - 1)), |d| {
                // `.fkb` da v1
                d.child(
                    div()
                        .ml(px(6.))
                        .px(px(3.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(p.acc)
                        .text_color(p.acc)
                        .text_size(px(10.))
                        .font_weight(FontWeight::BOLD)
                        .child("FK"),
                )
            })
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let p = Palette::of(cx);
        let cell = div().size_full().flex().items_center().px(px(12.)).border_r_1().border_color(p.line);
        if col_ix == 0 {
            return cell.bg(p.bg2).justify_end().text_color(p.mut_).child(SharedString::from((row_ix + 1).to_string()));
        }
        let (col, row) = (col_ix - 1, self.source_row(row_ix));
        let numeric = self.numeric[col];
        match self.cell(row, col) {
            Some(text) => {
                let cell = cell.when(numeric, |d| d.justify_end()).child(div().min_w_0().truncate().child(text));
                match (self.fk_target(row, col), self.follow.clone()) {
                    // ↗ aparece com o mouse sobre a célula (`.fkgo` da v1); Ctrl+clique abre noutra aba
                    (Some((sql, title)), Some(follow)) => cell.group("fk-cell").child(
                        div()
                            .id(("fk", row_ix * 4096 + col))
                            .flex_none()
                            .ml(px(8.))
                            .px(px(6.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(p.acc)
                            .bg(p.bg)
                            .text_color(p.acc)
                            .text_size(px(12.))
                            .cursor_pointer()
                            .opacity(0.)
                            .group_hover("fk-cell", |s| s.opacity(1.))
                            .hover(|s| s.bg(p.acc).text_color(p.accfg))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |e: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                follow(sql.clone(), title.clone(), e.modifiers().control, window, cx);
                            })
                            .child("↗"),
                    ),
                    _ => cell,
                }
            }
            None => cell.when(numeric, |d| d.justify_end()).text_color(p.nul).italic().child("NULL"),
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        if col_ix == 0 {
            Some((row_ix + 1).to_string().into())
        } else {
            Some(self.cell(self.source_row(row_ix), col_ix - 1).unwrap_or("NULL".into()))
        }
    }
}
