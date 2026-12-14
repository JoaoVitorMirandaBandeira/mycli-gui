//! Grade de resultado virtualizada (só as linhas visíveis são desenhadas), no visual da v1:
//! mono 13, cabeçalho bg3 em negrito, números à direita, coluna # com fundo, zebra e filtro.
//!
//! Também é onde se edita (`edit.rs`): duplo clique abre o editor da célula, a linha nova fica
//! no fim, e Ctrl+clique copia o valor, como na v1.
mod edit;
mod nav;
pub(crate) mod paging;

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Div, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use mygui_core::{export, value_filter::ValueFilter};
use mygui_db::{ForeignKey, LinkKind, ResultSet};

pub(crate) use edit::remap_target;
pub use edit::{EditState, NewRow, Target};
pub use nav::Step;

use crate::theme::Palette;

/// Largura do selo FK/PK no cabeçalho (margem, borda e as duas letras).
const BADGE_W: f32 = 30.;
/// Altura de linha da v1: 3 + 13 × 1,4 + 3 + borda.
pub const ROW_HEIGHT: f32 = 25.;
/// Linhas mostradas de início; ao rolar até o fim vêm mais `MORE_ROWS` (como a v1, 300 e 600).
const FIRST_ROWS: usize = 300;
const MORE_ROWS: usize = 600;
/// Altura do cabeçalho da grade.
pub const GRID_HEADER: f32 = 30.;
/// Largura de um caractere da fonte mono a 13 px, para estimar a largura das colunas.
const CHAR_W: f32 = 7.9;

pub enum Source {
    Result(ResultSet),
    /// Dados gerados na hora, para medir a rolagem de 100 mil × 50 sem depender do banco.
    Synthetic {
        rows: usize,
        cols: usize,
    },
}

/// Abrir o registro apontado por uma FK: (SQL, título da aba, numa aba nova?).
pub type FollowFk = Rc<dyn Fn(String, String, bool, &mut Window, &mut App)>;
/// Aviso rápido no rodapé ("Copiado"), como o `toast` da v1.
pub type Toast = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;
/// Abrir o painel lateral para inspecionar (ou editar, se `edit == true`) uma célula.
pub type InspectCell = Rc<dyn Fn(Target, bool, &mut Window, &mut App)>;
/// Abrir a linha nova abaixo de uma linha da fonte (`None` = no fim): duplo clique no número.
pub type AddRowAt = Rc<dyn Fn(Option<usize>, &mut Window, &mut App)>;
/// Abrir o painel do registro de uma linha da fonte: clique no número da linha.
pub type OpenRecord = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Um campo de um registro (Vertical e painel do registro): nome, valor (`None` = NULL) e, nas
/// colunas de FK, o SQL do registro apontado e a tabela dele.
pub struct RecordField {
    pub name: SharedString,
    pub value: Option<SharedString>,
    pub fk: Option<(String, String)>,
}

pub struct CellInfo {
    pub column: String,
    pub row_label: String,
    pub value: Option<String>,
    pub editable: bool,
    pub nullable: bool,
    /// A coluna é do tipo `JSON` do servidor (e não texto que parece JSON).
    pub json: bool,
}

/// Uma FK ligada às colunas do resultado: `columns[i]` é a posição da coluna `fk.columns[i]`.
struct FkLink {
    fk: ForeignKey,
    columns: Vec<usize>,
}

pub struct ResultGrid {
    source: Source,
    paged: Option<paging::PagedGrid>,
    columns: Vec<Column>,
    /// Nomes das colunas (as do resultado e, com a linha nova aberta, as que faltam da tabela).
    names: Vec<String>,
    numeric: Vec<bool>,
    filter: String,
    /// Filtros por valor do menu da célula ("Filtrar por este valor"), só no que está em tela.
    value_filters: Vec<ValueFilter>,
    /// Linhas que passam no filtro, na ordem mostrada (`None` = todas, na ordem do banco).
    visible: Option<Vec<usize>>,
    /// Quantas das linhas que passam no filtro estão carregadas na grade (carga progressiva).
    shown_limit: usize,
    /// Ordenação pelo cabeçalho: coluna do resultado e `true` se crescente.
    sort: Option<(usize, bool)>,
    /// Coluna do resultado → FK que passa por ela (como o `fkMap` da v1).
    fks: HashMap<usize, Rc<FkLink>>,
    follow: Option<FollowFk>,
    toast: Option<Toast>,
    inspect: Option<InspectCell>,
    add_row: Option<AddRowAt>,
    open_record: Option<OpenRecord>,
    edit: EditState,
    /// Célula com o cursor (último clique): Ctrl+C copia, Delete marca a linha.
    current: Option<Target>,
    selection_anchor: Option<usize>,
    selected_rows: Option<std::ops::Range<usize>>,
    /// "Vertical" (o `\G` do mycli): um registro por bloco.
    pub vertical: bool,
    /// Largura natural de cada coluna do resultado (sem a `#`), antes de crescer para a janela.
    base_widths: Vec<f32>,
    index_w: f32,
    /// Largura da área com que as colunas foram dimensionadas por último.
    fitted: f32,
    /// Coluna em edição na última vez que as larguras foram calculadas.
    fitted_editing: Option<usize>,
}

/// Dados do resultado no momento em que o usuário pediu a exportação.
pub(crate) struct ExportSnapshot {
    pub(crate) params: ExportParams,
    rows: Vec<Vec<Option<SharedString>>>,
}

pub(crate) struct ExportParams {
    pub(crate) columns: Vec<String>,
    numeric: Vec<bool>,
    pub(crate) table: String,
    pub(crate) column: usize,
    pub(crate) source_table: Option<(String, String)>,
    pub(crate) update: Option<export::UpdateSpec>,
}

impl ExportSnapshot {
    pub(crate) fn write(&self, out: impl std::io::Write, format: export::Format) -> std::io::Result<()> {
        let params = &self.params;
        let sheet = export::Sheet {
            columns: &params.columns,
            numeric: &params.numeric,
            table: &params.table,
            column: params.column,
        };
        let mut writer = export::Writer::new(out, format, &sheet, params.update.as_ref(), true)?;
        for row in &self.rows {
            let cells = row.iter().map(|v| v.as_deref()).collect::<Vec<_>>();
            writer.row(&cells)?;
        }
        writer.finish()?;
        Ok(())
    }

    pub(crate) fn render(&self, format: export::Format) -> std::io::Result<String> {
        let mut bytes = Vec::new();
        self.write(&mut bytes, format)?;
        String::from_utf8(bytes).map_err(std::io::Error::other)
    }
}

/// Posições no resultado das colunas `wanted` (as de uma FK de `db.table`), uma lista para cada
/// vez que a tabela entra na consulta: num auto-`JOIN` (`user u1 JOIN user u2`) cada alias tem a
/// sua. FK de uma coluna liga toda coluna que vem dela (`SELECT j.a, j.a AS b`). Sem os metadados
/// de origem, vale o nome da coluna.
fn fk_columns(r: &ResultSet, db: &str, table: &str, wanted: &[String]) -> Vec<Vec<usize>> {
    if r.origins.len() != r.columns.len() {
        let found: Option<Vec<usize>> = wanted.iter().map(|c| r.columns.iter().position(|x| x == c)).collect();
        return found.into_iter().collect();
    }
    let from = |j: usize| r.origins[j].db == db && r.origins[j].org_table == table;
    if let [only] = wanted {
        return (0..r.columns.len()).filter(|&j| from(j) && r.origins[j].org_name == *only).map(|j| vec![j]).collect();
    }
    let mut aliases: Vec<&str> = Vec::new();
    for j in (0..r.columns.len()).filter(|&j| from(j)) {
        if !aliases.contains(&r.origins[j].table.as_str()) {
            aliases.push(&r.origins[j].table);
        }
    }
    aliases
        .into_iter()
        .filter_map(|alias| {
            wanted
                .iter()
                .map(|c| {
                    (0..r.columns.len())
                        .find(|&j| from(j) && r.origins[j].table == alias && r.origins[j].org_name == *c)
                })
                .collect()
        })
        .collect()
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
        let mut grid = ResultGrid {
            source,
            paged: None,
            columns: vec![],
            names,
            numeric,
            filter: String::new(),
            value_filters: Vec::new(),
            visible: None,
            shown_limit: FIRST_ROWS,
            sort: None,
            fks: HashMap::new(),
            follow: None,
            toast: None,
            inspect: None,
            add_row: None,
            open_record: None,
            edit: EditState::default(),
            current: None,
            selection_anchor: None,
            selected_rows: None,
            vertical: false,
            base_widths: vec![],
            index_w: 0.0,
            fitted: 0.0,
            fitted_editing: None,
        };
        let digits = grid.matching().max(1).to_string().len() as f32;
        let index_w = digits * CHAR_W + 26.;
        let mut widths = Vec::with_capacity(grid.names.len());
        for (i, name) in grid.names.iter().enumerate() {
            // largura pelo maior texto entre o nome e as primeiras 200 linhas, como a tabela da v1
            let longest = (0..grid.rows().min(200))
                .filter_map(|r| grid.cell(r, i).map(|s| s.chars().count()))
                .chain([name.chars().count() + 2])
                .max()
                .unwrap_or(4) as f32;
            widths.push((longest * CHAR_W + 26.).clamp(48., 460.));
        }
        grid.index_w = index_w;
        grid.base_widths = widths;
        grid.columns = std::iter::once(Column::new("#", "#").width(px(index_w)).fixed_left().resizable(false).p_0())
            .chain(grid.names.iter().enumerate().map(|(i, name)| {
                Column::new(SharedString::from(format!("c{i}")), SharedString::from(name.clone())).p_0()
            }))
            .collect();
        grid.fit(available);
        grid
    }

    /// As colunas do resultado crescem na mesma proporção quando somadas não preenchem a área
    /// (como a `<table>` da v1) e voltam ao tamanho natural quando a janela é menor. Devolve
    /// `true` se a largura mudou: quem mostra a grade atualiza a tabela.
    pub fn fit(&mut self, available: f32) -> bool {
        let editing = self.editing_col();
        if (available - self.fitted).abs() < 0.5 && editing == self.fitted_editing {
            return false;
        }
        self.fitted = available;
        self.fitted_editing = editing;
        let used: f32 = self.base_widths.iter().sum();
        let grow = if used > 0.0 { ((available - self.index_w) / used).max(1.0) } else { 1.0 };
        for (i, w) in self.base_widths.iter().enumerate() {
            if let Some(col) = self.columns.get_mut(i + 1) {
                col.width = px(column_width(*w, grow, editing == Some(i)));
            }
        }
        true
    }

    /// As colunas roláveis ultrapassam a largura ajustada da grade (precisa de barra horizontal)?
    pub fn has_horizontal_overflow(&self) -> bool {
        let scrollable: f32 = self.columns.iter().skip(1).map(|c| f32::from(c.width)).sum();
        self.fitted > 0.0 && scrollable + self.index_w > self.fitted
    }

    pub fn set_toast(&mut self, toast: Toast) {
        self.toast = Some(toast);
    }

    pub fn set_inspect(&mut self, inspect: InspectCell) {
        self.inspect = Some(inspect);
    }

    pub fn set_add_row(&mut self, add_row: AddRowAt) {
        self.add_row = Some(add_row);
    }

    pub fn set_open_record(&mut self, open_record: OpenRecord) {
        self.open_record = Some(open_record);
    }

    /// Linha da fonte da última linha mostrada: onde o duplo clique na área vazia insere.
    pub fn last_source_row(&self) -> Option<usize> {
        self.rows().checked_sub(1).map(|i| self.source_row(i))
    }

    fn is_json_column(&self, col: usize) -> bool {
        match &self.source {
            Source::Result(r) => r.json.get(col).copied().unwrap_or(false),
            Source::Synthetic { .. } => false,
        }
    }

    /// Move o cursor da grade para `target` (o ⤢ inspeciona uma célula que não tinha o cursor).
    pub fn set_current(&mut self, target: Target) {
        self.current = Some(target);
    }

    pub fn current_target(&self) -> Option<Target> {
        self.current
    }

    /// Valor da coluna `name` na linha com o cursor (`None` se não há cursor, a coluna não existe
    /// ou é NULL).
    pub fn current_row_value(&self, name: &str) -> Option<String> {
        let Some(Target::Row(row, _)) = self.current else { return None };
        let col = self.column_names().iter().position(|n| n == name)?;
        self.shown(row, col)
    }

    pub fn cell_info(&self, target: Target) -> Option<CellInfo> {
        match target {
            Target::Row(row, col) if row < self.total() && col < self.numeric.len() => {
                let value = match &self.source {
                    Source::Result(_) => self.shown(row, col),
                    Source::Synthetic { .. } => self.cell(row, col).map(|s| s.to_string()),
                };
                let editable = self.can_edit_column(col)
                    && self.edit.new_row.is_none()
                    && !self.edit.saving
                    && !self.edit.deleted.contains(&row);
                Some(CellInfo {
                    column: self.names[col].clone(),
                    row_label: format!("Linha {}", row + 1),
                    value,
                    editable,
                    nullable: !self.edit.editable.table.as_ref().is_some_and(|t| t.not_null.contains(&col)),
                    json: self.is_json_column(col),
                })
            }
            Target::New(col) => {
                let field = self.new_field(col)?;
                Some(CellInfo {
                    column: self.names.get(col)?.clone(),
                    row_label: "Linha nova".into(),
                    value: self.new_value(col).flatten(),
                    editable: !self.edit.saving,
                    nullable: field.nullable,
                    json: self.is_json_column(col),
                })
            }
            Target::Row(..) => None,
        }
    }

    /// Tabelas reais (banco, tabela) de onde vêm as colunas do resultado, sem repetir e na ordem
    /// em que aparecem: as de um `JOIN` também, com ou sem alias. Colunas calculadas não contam.
    pub fn source_tables(&self) -> Vec<(String, String)> {
        let Source::Result(r) = &self.source else { return vec![] };
        let mut out: Vec<(String, String)> = Vec::new();
        for o in &r.origins {
            if o.db.is_empty() || o.org_table.is_empty() || o.org_name.is_empty() {
                continue;
            }
            if !out.iter().any(|(d, t)| *d == o.db && *t == o.org_table) {
                out.push((o.db.clone(), o.org_table.clone()));
            }
        }
        out
    }

    /// Liga as FKs de `db.table` às colunas do resultado que vêm dessa tabela (pela origem que o
    /// servidor informa, então vale com alias e `JOIN`); FK com coluna fora do resultado fica de
    /// fora (como na v1). A primeira FK ligada a uma coluna é a que vale.
    pub fn set_foreign_keys(&mut self, db: &str, table: &str, fks: Vec<ForeignKey>, follow: FollowFk) {
        // a PK só abre o próprio registro quando o resultado mistura tabelas (JOIN)
        let mixed = self.source_tables().len() > 1;
        let Source::Result(r) = &self.source else { return };
        for fk in fks {
            if fk.kind == LinkKind::Primary && !mixed {
                continue;
            }
            for columns in fk_columns(r, db, table, &fk.columns) {
                let link = Rc::new(FkLink { fk: fk.clone(), columns });
                for &j in &link.columns {
                    self.fks.entry(j).or_insert_with(|| link.clone());
                }
            }
        }
        self.follow = Some(follow);
        self.widen_for_badges();
    }

    /// O selo FK/PK chega depois (as FKs vêm do servidor em segundo plano): a coluna cresce para
    /// caber o nome com o selo, sem cortar o conteúdo, e a grade se reajusta.
    fn widen_for_badges(&mut self) {
        let mut changed = false;
        for &c in self.fks.keys() {
            if let (Some(name), Some(w)) = (self.names.get(c), self.base_widths.get_mut(c)) {
                let need = (name.chars().count() + 2) as f32 * CHAR_W + 26. + BADGE_W;
                if *w < need {
                    *w = need;
                    changed = true;
                }
            }
        }
        if changed {
            let available = self.fitted;
            self.fitted = -1.0;
            self.fit(available);
        }
    }

    /// Liga colunas soltas a um registro (o `ON` da consulta diz para onde apontam).
    pub fn add_links(&mut self, links: Vec<(usize, ForeignKey)>, follow: FollowFk) {
        for (column, fk) in links {
            self.fks.entry(column).or_insert_with(|| Rc::new(FkLink { fk, columns: vec![column] }));
        }
        self.follow = Some(follow);
        self.widen_for_badges();
    }

    /// SQL do registro apontado pela FK da coluna `col` na linha `row` (da fonte).
    fn fk_target(&self, row: usize, col: usize) -> Option<(String, String)> {
        let link = self.fks.get(&col)?;
        let values: Option<Vec<(String, bool)>> =
            link.columns.iter().map(|&j| self.raw_cell(row, j).map(|v| (v.to_string(), self.numeric[j]))).collect();
        let values = values?;
        let refs: Vec<(&str, bool)> = values.iter().map(|(v, n)| (v.as_str(), *n)).collect();
        Some((link.fk.lookup_sql(&refs)?, link.fk.ref_table.clone()))
    }

    fn total(&self) -> usize {
        if let Some(paged) = &self.paged {
            return paged.len();
        }
        match &self.source {
            Source::Result(r) => r.rows.len(),
            Source::Synthetic { rows, .. } => *rows,
        }
    }

    pub fn total_rows(&self) -> usize {
        self.total()
    }

    /// Linhas mostradas (depois do filtro), sem a linha nova.
    pub fn rows(&self) -> usize {
        if self.paged.is_some() { self.matching() } else { self.matching().min(self.shown_limit) }
    }

    /// Linhas que passam no filtro, carregadas ou não na grade.
    pub fn matching(&self) -> usize {
        self.visible.as_ref().map_or_else(|| self.total(), Vec::len)
    }

    /// Ainda há linhas do resultado para carregar ao rolar até o fim?
    fn has_unshown(&self) -> bool {
        self.rows() < self.matching()
    }

    /// Carrega mais uma leva de linhas na grade; `false` se já estão todas.
    fn show_more(&mut self) -> bool {
        let more = self.has_unshown();
        if more {
            self.shown_limit += MORE_ROWS;
        }
        more
    }

    /// Texto da contagem na barra: o total, `mostradas de total` com filtro, e quantas estão
    /// carregadas quando a grade ainda não mostra todas. `truncated`: o resultado foi cortado.
    pub fn count_label(&self, truncated: bool) -> String {
        let (total, matching) = (self.total(), self.matching());
        let plus = if truncated { "+" } else { "" };
        let mut label =
            if matching == total { format!("{total}{plus}") } else { format!("{matching} de {total}{plus}") };
        label.push_str(if self.paged.is_some() { " linha(s) carregada(s)" } else { " linha(s)" });
        if !self.value_filters.is_empty() {
            label.push_str(&format!(" · {} filtro(s) por valor", self.value_filters.len()));
        }
        if self.has_unshown() {
            label.push_str(&format!(" · mostrando {}", self.rows()));
        }
        label
    }

    /// Colunas do resultado.
    pub fn column_names(&self) -> &[String] {
        &self.names[..self.numeric.len()]
    }

    /// Filtra as linhas que contêm `text` em alguma célula, sem diferenciar maiúsculas.
    pub fn set_filter(&mut self, text: &str) {
        self.filter = text.to_string();
        self.rebuild_view();
    }

    /// "Filtrar por este valor" / "Excluir este valor" na célula `(row, col)` da fonte.
    pub fn filter_by_value(&mut self, row: usize, col: usize, exclude: bool) {
        if row >= self.total() || col >= self.numeric.len() {
            return;
        }
        let value = self.raw_cell(row, col).map(|s| s.to_string());
        mygui_core::value_filter::add(&mut self.value_filters, ValueFilter { col, value, exclude });
        self.rebuild_view();
    }

    /// Tira todos os filtros por valor.
    pub fn clear_value_filters(&mut self) {
        self.value_filters.clear();
        self.rebuild_view();
    }

    /// Quantos filtros por valor estão ativos na grade.
    pub fn value_filter_count(&self) -> usize {
        self.value_filters.len()
    }

    /// "Copiar como WHERE": a condição da célula `(row, col)` da fonte, só o texto.
    fn where_text(&self, row: usize, col: usize) -> Option<String> {
        if row >= self.total() || col >= self.numeric.len() {
            return None;
        }
        let value = self.raw_cell(row, col);
        Some(mygui_db::edit::where_equals(&self.names[col], value.as_deref(), self.numeric[col]))
    }

    /// Clique no cabeçalho da coluna `col`: crescente, depois decrescente, depois sem ordem.
    pub fn toggle_sort(&mut self, col: usize) {
        if col >= self.numeric.len() {
            return;
        }
        self.sort = match self.sort {
            Some((c, true)) if c == col => Some((col, false)),
            Some((c, false)) if c == col => None,
            _ => Some((col, true)),
        };
        self.rebuild_view();
    }

    /// Recalcula as linhas mostradas: o filtro e depois a ordenação (estável).
    pub(super) fn refresh_paged_view(&mut self) {
        self.rebuild_view();
    }

    fn rebuild_view(&mut self) {
        // outro filtro ou ordem: a carga progressiva recomeça do início, como a v1
        self.shown_limit = FIRST_ROWS;
        self.selected_rows = None;
        let needle = self.filter.trim().to_lowercase();
        if needle.is_empty() && self.sort.is_none() && self.value_filters.is_empty() {
            self.visible = None;
            return;
        }
        let mut rows: Vec<usize> = (0..self.total())
            .filter(|&r| self.value_filters.iter().all(|f| f.keeps(self.raw_cell(r, f.col).as_deref())))
            .filter(|&r| {
                needle.is_empty()
                    || (0..self.numeric.len())
                        .any(|c| self.filter_text(r, c).is_some_and(|s| s.to_lowercase().contains(&needle)))
            })
            .collect();
        if let Some((col, asc)) = self.sort {
            rows.sort_by(|&a, &b| {
                let ord =
                    mygui_core::sort::cmp_cells(self.raw_cell(a, col).as_deref(), self.raw_cell(b, col).as_deref());
                if asc { ord } else { ord.reverse() }
            });
        }
        self.visible = Some(rows);
    }

    fn source_row(&self, row: usize) -> usize {
        self.visible.as_ref().map_or(row, |v| v[row])
    }

    /// Texto que o filtro procura: o valor inteiro, não só o que a grade desenha.
    fn filter_text(&self, row: usize, col: usize) -> Option<SharedString> {
        if let Some(paged) = &self.paged {
            return paged.cell(row, col, |s| s.replace('\n', "⏎").into());
        }
        match &self.source {
            Source::Result(_) => self.shown_str(row, col).map(|s| SharedString::from(s.replace('\n', "⏎"))),
            Source::Synthetic { .. } => self.cell(row, col),
        }
    }

    /// Valor original, como veio do banco.
    fn raw_cell(&self, row: usize, col: usize) -> Option<SharedString> {
        if let Some(paged) = &self.paged {
            return paged.cell(row, col, |s| s.to_string().into());
        }
        match &self.source {
            Source::Result(r) => r.rows.get(row)?.get(col)?.as_deref().map(|s| SharedString::from(s.to_string())),
            Source::Synthetic { .. } => self.cell(row, col),
        }
    }

    /// Texto da célula na grade (com o rascunho; quebra de linha vira ⏎; cortado em
    /// [`mygui_core::cell::GRID_PREVIEW_BYTES`]).
    fn cell(&self, row: usize, col: usize) -> Option<SharedString> {
        if let Some(paged) = &self.paged {
            return paged.cell(row, col, |s| mygui_core::cell::grid_preview(s).into());
        }
        match &self.source {
            Source::Result(_) => {
                self.shown_str(row, col).map(|s| SharedString::from(mygui_core::cell::grid_preview(s)))
            }
            Source::Synthetic { rows, cols } => {
                if row >= *rows || col >= *cols {
                    return None;
                }
                match col % 5 {
                    0 => Some(format!("{}", row * cols + col).into()),
                    1 => Some(format!("nome_{row}_{col}").into()),
                    2 => Some(format!("2026-{:02}-{:02} 12:{:02}:00", row % 12 + 1, row % 28 + 1, col % 60).into()),
                    3 => Some(format!("{}.{:02}", row * 7 % 10_000, col).into()),
                    _ => (!row.is_multiple_of(7)).then(|| SharedString::from(format!("texto {row} da coluna {col}"))),
                }
            }
        }
    }

    /// Registros para o modo Vertical: até `limit`, na ordem da grade, com os rascunhos.
    pub fn records(&self, limit: usize) -> Vec<(usize, Vec<RecordField>)> {
        (0..self.rows().min(limit))
            .map(|i| {
                let row = self.source_row(i);
                (row, self.record_fields(row))
            })
            .collect()
    }

    /// Os campos de uma linha (da fonte) com os rascunhos e o ↗ das colunas de FK; `None` se a
    /// linha não está entre as mostradas (saiu do filtro ou foi apagada).
    pub fn record(&self, source_row: usize) -> Option<Vec<RecordField>> {
        self.display_index(source_row).map(|_| self.record_fields(source_row))
    }

    fn record_fields(&self, row: usize) -> Vec<RecordField> {
        self.column_names()
            .iter()
            .enumerate()
            .map(|(c, name)| RecordField {
                name: SharedString::from(name.clone()),
                value: self.shown(row, c).map(SharedString::from),
                // célula alterada: o valor ainda não é o do banco, então não leva ao registro apontado
                fk: if self.is_changed(row, c) { None } else { self.fk_target(row, c) },
            })
            .collect()
    }

    /// Linhas do resultado local, na ordem da grade e depois dos filtros.
    pub(crate) fn export_snapshot(&self, selection: bool) -> ExportSnapshot {
        let range = if selection { self.selection_range().unwrap_or(0..0) } else { 0..self.matching() };
        let rows = range
            .map(|i| {
                let row = self.source_row(i);
                (0..self.numeric.len()).map(|c| self.raw_cell(row, c)).collect()
            })
            .collect();
        ExportSnapshot { params: self.export_params(), rows }
    }

    pub(crate) fn export_params(&self) -> ExportParams {
        let editable = &self.edit().editable;
        let source_table = match &self.source {
            Source::Result(result) => {
                let origins = result
                    .origins
                    .iter()
                    .map(|o| mygui_core::sql::ColumnOrigin {
                        db: &o.db,
                        org_table: &o.org_table,
                        name: &o.name,
                        org_name: &o.org_name,
                    })
                    .collect::<Vec<_>>();
                mygui_core::sql::select_source(&origins)
            }
            Source::Synthetic { .. } => None,
        };
        let table = editable
            .table
            .as_ref()
            .map(|t| export::qualified_table(&t.db, &t.table))
            .or_else(|| {
                editable.insert.as_ref().or(source_table.as_ref()).map(|(db, table)| export::qualified_table(db, table))
            })
            .unwrap_or_default();
        let update = editable.table.as_ref().map(|table| export::UpdateSpec {
            db: table.db.clone(),
            table: table.table.clone(),
            keys: table.keys.iter().map(|&(col, _)| col).collect(),
            columns: table.editable.clone(),
        });
        let column = match self.current {
            Some(Target::Row(_, c)) if c < self.numeric.len() => c,
            _ => 0,
        };
        ExportParams {
            columns: self.column_names().to_vec(),
            numeric: self.numeric.clone(),
            table,
            column,
            source_table,
            update,
        }
    }

    pub(crate) fn selection_range(&self) -> Option<std::ops::Range<usize>> {
        if let Some(range) = &self.selected_rows {
            return Some(range.clone());
        }
        let Target::Row(row, _) = self.current? else { return None };
        let index = self.display_index(row)?;
        Some(index..index + 1)
    }

    fn select_row(&mut self, row: usize, shift: bool) {
        if shift
            && let (Some(start), Some(end)) =
                (self.selection_anchor.and_then(|anchor| self.display_index(anchor)), self.display_index(row))
        {
            self.selected_rows = Some(start.min(end)..start.max(end) + 1);
        } else {
            self.selection_anchor = Some(row);
            self.selected_rows = None;
        }
    }

    fn say(&self, text: &str, window: &mut Window, cx: &mut App) {
        say(self.toast.clone(), text, window, cx);
    }

    fn copy(&self, text: String, window: &mut Window, cx: &mut App) {
        copy(self.toast.clone(), text, window, cx);
    }

    /// Valor de uma célula para copiar: o texto como está, NULL vazio (como a v1).
    fn copy_text(&self, target: Target) -> Option<String> {
        match target {
            Target::Row(row, col) if row < self.total() && col < self.numeric.len() => Some(match &self.source {
                Source::Result(_) => self.shown(row, col).unwrap_or_default(),
                Source::Synthetic { .. } => self.cell(row, col).map(|s| s.to_string()).unwrap_or_default(),
            }),
            Target::New(col) => Some(self.new_value(col).flatten().unwrap_or_default()),
            Target::Row(..) => None,
        }
    }

    /// Ctrl+C na grade: o valor da célula com o cursor.
    pub fn current_text(&self) -> Option<String> {
        self.current.and_then(|t| self.copy_text(t))
    }

    /// Delete na grade: marca (ou desmarca) a linha da célula com o cursor.
    pub fn delete_current(&mut self) -> bool {
        match self.current {
            Some(Target::Row(row, _)) if row < self.total() && self.edit.editable.table.is_some() => {
                self.toggle_delete(row);
                true
            }
            _ => false,
        }
    }

    fn click(&mut self, target: Target, e: &ClickEvent, window: &mut Window, cx: &mut Context<TableState<Self>>) {
        self.current = Some(target);
        if let Target::Row(row, _) = target {
            self.select_row(row, e.modifiers().shift);
            if e.modifiers().shift {
                cx.notify();
                return;
            }
        }
        if e.modifiers().control || e.modifiers().platform {
            if let Some(text) = self.copy_text(target) {
                self.copy(text, window, cx);
            }
            return;
        }
        let double = e.click_count() >= 2;
        let editing = self.edit.drafts.is_some() || matches!(target, Target::New(_));
        if (double || editing) && !self.is_editing(target) {
            if self.start_editor(target, window, cx) {
                return;
            }
            if double && let Target::Row(row, col) = target {
                if self.can_edit_column(col) && self.shown(row, col).is_some_and(|v| v.contains('\n')) {
                    if let Some(inspect) = self.inspect.clone() {
                        inspect(target, true, window, cx);
                    } else {
                        self.say("Texto com quebra de linha: altere pelo editor SQL", window, cx);
                    }
                } else if let Some(text) = self.copy_text(target) {
                    self.copy(text, window, cx);
                }
            }
        }
    }

    /// O editor aberto na célula, com NULL e DEFAULT ao lado (como o `.cell-editor` da v1).
    fn render_editor(&self, null: bool, default: bool, p: &Palette, cx: &mut Context<TableState<Self>>) -> Div {
        let Some(input) = self.editor_input() else { return div() };
        let small = |label: &'static str| {
            div()
                .id(label)
                .flex_none()
                .px(px(5.))
                .rounded(px(4.))
                .border_1()
                .border_color(p.line)
                .bg(p.bg3)
                .text_size(px(11.))
                .cursor_pointer()
                .child(label)
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .gap_1()
            .px(px(2.))
            // em coluna estreita o campo encolhe em vez de vazar para a vizinha
            .overflow_hidden()
            // clique dentro do editor (mover o cursor, o 2º clique do duplo) não chega à grade,
            // que tomaria o foco e fecharia o editor
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|state, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    state.delegate_mut().cancel_editor();
                    window.focus(&gpui_kit::Focusable::focus_handle(state, cx), cx);
                    cx.stop_propagation();
                    cx.notify();
                } else if e.keystroke.key == "tab"
                    && !e.keystroke.modifiers.control
                    && !e.keystroke.modifiers.platform
                    && !e.keystroke.modifiers.alt
                {
                    // linha nova: Tab e Shift+Tab andam entre as células, sem sair do teclado
                    if state.delegate().in_new_row() {
                        cx.stop_propagation();
                        if let Some(col) = state.delegate_mut().tab_new_row(!e.keystroke.modifiers.shift, window, cx) {
                            state.scroll_to_col(col + 1, cx);
                        }
                        cx.notify();
                    }
                }
            }))
            .child(div().flex_1().min_w(px(16.)).child(Input::new(input).xsmall()))
            .when(null, |d| {
                d.child(small("NULL").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|state, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        state.delegate_mut().set_from_editor(Some(None));
                        // o editor fechou: sem isto o foco some e Ctrl+C, Delete e as setas morrem
                        window.focus(&gpui_kit::Focusable::focus_handle(state, cx), cx);
                        cx.notify();
                    }),
                ))
            })
            .when(default, |d| {
                d.child(small("DEFAULT").on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|state, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        state.delegate_mut().set_from_editor(None);
                        window.focus(&gpui_kit::Focusable::focus_handle(state, cx), cx);
                        cx.notify();
                    }),
                ))
            })
    }

    /// Célula da linha nova (fundo verde, como o `tr.new-row` da v1).
    fn render_new_cell(&self, col_ix: usize, cell: Div, p: &Palette, cx: &mut Context<TableState<Self>>) -> AnyElement {
        let cell = cell.bg(p.ok.opacity(0.13));
        if col_ix == 0 {
            return cell.justify_end().text_color(p.ok).child("＋").into_any_element();
        }
        let col = col_ix - 1;
        let target = Target::New(col);
        let field = self.new_field(col);
        if self.is_editing(target) {
            let (null, default) = field.map_or((false, false), |f| (f.nullable, !f.required));
            return cell.px_0().child(self.render_editor(null, default, p, cx)).into_any_element();
        }
        let loaded = self.edit.new_row.as_ref().is_some_and(|n| n.fields.is_some());
        let (label, muted): (SharedString, bool) = match (loaded, field) {
            (false, _) => ("".into(), true),
            (true, None) => ("—".into(), true),
            (true, Some(f)) => match self.new_value(col) {
                Some(Some(v)) => (v.into(), false),
                Some(None) => ("NULL".into(), true),
                None if f.required => ("".into(), true),
                None => ("DEFAULT".into(), true),
            },
        };
        let clickable = field.is_some() && !self.edit.saving;
        cell.id(("new", col))
            .when(muted, |d| d.text_color(p.nul).italic())
            .when(clickable, |d| {
                d.cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |state, _, window, cx| {
                            if state.delegate().is_editing(target) {
                                window.prevent_default();
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .on_click(cx.listener(move |state, e: &ClickEvent, window, cx| {
                        state.delegate_mut().click(target, e, window, cx);
                        if state.delegate().edit.editor.is_none() {
                            window.focus(&gpui_kit::Focusable::focus_handle(state, cx), cx);
                        }
                        cx.notify();
                    }))
            })
            .child(div().min_w_0().truncate().child(label))
            .into_any_element()
    }
}

fn say(toast: Option<Toast>, text: &str, window: &mut Window, cx: &mut App) {
    if let Some(toast) = toast {
        toast(SharedString::from(text.to_string()), window, cx);
    }
}

fn copy(toast: Option<Toast>, text: String, window: &mut Window, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    say(toast, "Copiado", window, cx);
}

/// Largura mínima da coluna com o editor aberto: o campo, o NULL e o DEFAULT precisam caber.
const MIN_EDIT_WIDTH: f32 = 190.;

/// Largura de uma coluna: a natural vezes o crescimento da janela; a coluna em edição nunca fica
/// mais estreita que `MIN_EDIT_WIDTH` (numa coluna de 48 px o campo sumiria entre os botões).
fn column_width(base: f32, grow: f32, editing: bool) -> f32 {
    let w = (base * grow).floor();
    if editing { w.max(MIN_EDIT_WIDTH) } else { w }
}

pub(crate) fn hover_chip(
    id: (&'static str, usize),
    group: &'static str,
    label: &'static str,
    p: &Palette,
) -> gpui_kit::Stateful<Div> {
    div()
        .id(id)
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
        .group_hover(group, |s| s.opacity(1.))
        .hover(|s| s.bg(p.acc).text_color(p.accfg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(label)
}

impl TableDelegate for ResultGrid {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows()
            + usize::from(self.edit.new_row.is_some())
            + usize::from(self.has_unshown() || self.paging_status().is_some_and(|s| !s.is_empty()))
    }

    fn has_more(&self, _: &App) -> bool {
        self.has_unshown() || (self.can_fetch() && self.filter.trim().is_empty() && self.value_filters.is_empty())
    }

    fn load_more(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        if self.paged.is_some() {
            self.fetch(false, cx);
        } else if self.show_more() {
            cx.notify();
        }
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn render_last_empty_col(&mut self, _: &mut Window, _: &mut Context<TableState<Self>>) -> impl IntoElement {
        div()
    }

    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let p = Palette::of(cx);
        let sorted = col_ix.checked_sub(1).and_then(|c| self.sort.filter(|&(s, _)| s == c)).map(|(_, asc)| asc);
        // tooltip do selo FK: a restrição, as colunas, a tabela apontada e as regras ON DELETE/UPDATE
        let link = col_ix.checked_sub(1).and_then(|c| self.fks.get(&c));
        let fk_title: Option<SharedString> = link.map(|l| l.fk.title().into());
        let badge = link.map(|l| l.fk.badge());
        div()
            .id(("th", col_ix))
            .h_full()
            .flex()
            .items_center()
            .font_weight(FontWeight::SEMIBOLD)
            .when_some(fk_title, |d, title| d.tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx)))
            .when(col_ix == 0, |d| {
                // TableState::render_th soma pr(8) em colunas com .p_0(); largura explícita cobre a célula toda
                // e mantém `#` alinhado aos números das linhas. A borda direita vem de `fixed_cols_border`.
                d.w(self.columns[0].width).flex_shrink_0().px(px(12.)).bg(p.bg2).justify_end().text_color(p.mut_)
            })
            .when(col_ix > 0, |d| {
                // A divisória direita vem do resize handle da TableState (alinhada ao corpo),
                // e TableState::render_th já soma 8 px de padding direito (4 + 8 = 12 px).
                d.w_full().pl(px(12.)).pr(px(4.)).cursor_pointer().on_click(cx.listener(
                    move |state, _: &ClickEvent, _, cx| {
                        state.delegate_mut().toggle_sort(col_ix - 1);
                        state.refresh(cx);
                    },
                ))
            })
            .child(self.columns[col_ix].name.clone())
            .when_some(sorted, |d, asc| {
                d.child(div().ml(px(6.)).text_color(p.acc).text_size(px(10.)).child(if asc { "▲" } else { "▼" }))
            })
            .when_some(badge, |d, badge| {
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
                        .child(badge),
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
        let cell = div().size_full().relative().flex().items_center().px(px(12.)).border_r_1().border_color(p.line);
        // última linha: aviso de que há mais por carregar (a carga vem ao rolar até aqui)
        if row_ix == self.rows() + usize::from(self.edit.new_row.is_some()) {
            let note = (col_ix == 1).then(|| {
                self.paging_status().map(str::to_owned).unwrap_or_else(|| {
                    format!("Mostrando {} de {} — role para carregar mais…", self.rows(), self.matching())
                })
            });
            return cell
                .text_color(p.mut_)
                .italic()
                .children(note.map(|n| div().truncate().child(n)))
                .into_any_element();
        }
        // a linha nova pode estar no meio (duplo clique no número): os dados abaixo dela descem
        let Some(data_ix) = self.data_index(row_ix) else {
            return self.render_new_cell(col_ix, cell, &p, cx);
        };
        let row = self.source_row(data_ix);
        let deleted = self.edit.deleted.contains(&row);
        let selected = self.selected_rows.as_ref().is_some_and(|range| range.contains(&data_ix));
        let cell = cell.when(selected, |d| d.bg(p.acc.opacity(0.12)));
        let cell = cell.when(deleted, |d| d.bg(p.err.opacity(0.14)).text_color(p.err).line_through());
        if col_ix == 0 {
            return cell
                .id(("rn", row_ix))
                .bg(if deleted { p.err.opacity(0.14) } else { p.bg2 })
                .justify_end()
                .text_color(if deleted { p.err } else { p.mut_ })
                .cursor_pointer()
                .on_click(cx.listener(move |state, e: &ClickEvent, window, cx| {
                    let grid = state.delegate();
                    if e.modifiers().shift {
                        let grid = state.delegate_mut();
                        grid.select_row(row, true);
                        grid.current = Some(Target::Row(row, 0));
                        cx.notify();
                        return;
                    }
                    // duplo clique: linha nova logo abaixo; um clique: o registro inteiro no painel
                    if e.click_count() >= 2 {
                        if grid.can_insert_now()
                            && let Some(add) = grid.add_row.clone()
                        {
                            add(Some(row), window, cx);
                        }
                    } else if let Some(open) = grid.open_record.clone() {
                        state.delegate_mut().select_row(row, false);
                        state.delegate_mut().current = Some(Target::Row(row, 0));
                        open(row, window, cx);
                        cx.notify();
                    }
                }))
                .child(SharedString::from((data_ix + 1).to_string()))
                .into_any_element();
        }
        let col = col_ix - 1;
        if col >= self.numeric.len() {
            // coluna que só a linha nova tem
            return cell.text_color(p.nul).child("—").into_any_element();
        }
        let target = Target::Row(row, col);
        if self.is_editing(target) {
            return cell.px_0().child(self.render_editor(true, false, &p, cx)).into_any_element();
        }
        let numeric = self.numeric[col];
        let changed = self.is_changed(row, col);
        let can_edit = self.can_edit_column(col) && self.edit.new_row.is_none() && !self.edit.saving;
        let cell = cell
            .id(("cell", row_ix * 4096 + col))
            .when(can_edit, |d| d.cursor_text())
            .when(numeric, |d| d.justify_end())
            // `td.changed` da v1: barra amarela à esquerda
            .when(changed, |d| d.child(div().absolute().left_0().top_0().bottom_0().w(px(3.)).bg(p.warn)))
            .when(self.current == Some(target), |d| {
                d.child(div().absolute().inset_0().border_1().border_color(p.acc.opacity(0.7)))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |state, _, window, cx| {
                    if state.delegate().is_editing(target) {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |state, _, _, cx| {
                    state.delegate_mut().current = Some(target);
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |state, e: &ClickEvent, window, cx| {
                state.delegate_mut().click(target, e, window, cx);
                if state.delegate().edit.editor.is_none() {
                    window.focus(&gpui_kit::Focusable::focus_handle(state, cx), cx);
                }
                cx.notify();
            }));
        match self.cell(row, col) {
            Some(text) => {
                let is_long = self.shown_str(row, col).is_some_and(mygui_core::cell::is_long_or_json);
                let cell = cell.child(div().min_w_0().truncate().child(text));
                match (self.fk_target(row, col), self.follow.clone()) {
                    // ↗ aparece com o mouse sobre a célula (`.fkgo` da v1); Ctrl+clique abre noutra aba
                    (Some((sql, title)), Some(follow)) if !changed => {
                        let cell = cell.group("fk-cell").child(
                            hover_chip(("fk", row_ix * 4096 + col), "fk-cell", "↗", &p).on_click(
                                move |e: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    follow(
                                        sql.clone(),
                                        title.clone(),
                                        e.modifiers().control || e.modifiers().platform,
                                        window,
                                        cx,
                                    );
                                },
                            ),
                        );
                        // valor longo ou JSON numa coluna de FK: o ⤢ fica ao lado do ↗
                        match (is_long, self.inspect.clone()) {
                            (true, Some(inspect)) => cell
                                .child(hover_chip(("inspect", row_ix * 4096 + col), "fk-cell", "⤢", &p).on_click(
                                    move |_, window, cx| {
                                        cx.stop_propagation();
                                        inspect(target, false, window, cx);
                                    },
                                ))
                                .into_any_element(),
                            _ => cell.into_any_element(),
                        }
                    }
                    _ if is_long => match self.inspect.clone() {
                        Some(inspect) => cell
                            .group("inspect-cell")
                            .child(hover_chip(("inspect", row_ix * 4096 + col), "inspect-cell", "⤢", &p).on_click(
                                move |_, window, cx| {
                                    cx.stop_propagation();
                                    inspect(target, false, window, cx);
                                },
                            ))
                            .into_any_element(),
                        None => cell.into_any_element(),
                    },
                    _ => cell.into_any_element(),
                }
            }
            None => cell.text_color(p.nul).italic().child("NULL").into_any_element(),
        }
    }

    /// Botão direito numa linha: copiar o valor, editar a célula, excluir a linha.
    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(row) = self.source_row_at(row_ix) else { return menu };
        let target = match self.current {
            Some(Target::Row(r, c)) if r == row => Target::Row(row, c),
            _ => Target::Row(row, 0),
        };
        let Target::Row(_, col) = target else { return menu };
        let view = cx.entity();
        let mut menu = menu.item(PopupMenuItem::new("Copiar valor").on_click({
            let view = view.clone();
            move |_, window, cx| {
                let grid = view.read(cx).delegate();
                let (text, toast) = (grid.copy_text(target), grid.toast.clone());
                if let Some(text) = text {
                    copy(toast, text, window, cx);
                }
            }
        }));
        if let Some(text) = self.where_text(row, col) {
            let toast = self.toast.clone();
            let label = mygui_core::value_filter::where_menu_label(&self.names[col]);
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                copy(toast.clone(), text.clone(), window, cx);
            }));
        }
        if col < self.numeric.len() {
            let value = self.raw_cell(row, col);
            for exclude in [false, true] {
                let view = view.clone();
                let label = mygui_core::value_filter::menu_label(&self.names[col], value.as_deref(), exclude);
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    view.update(cx, |s, cx| {
                        s.delegate_mut().filter_by_value(row, col, exclude);
                        s.refresh(cx);
                        cx.notify();
                    });
                }));
            }
        }
        if !self.value_filters.is_empty() {
            let view = view.clone();
            let label = format!("Limpar filtros por valor ({})", self.value_filters.len());
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                view.update(cx, |s, cx| {
                    s.delegate_mut().clear_value_filters();
                    s.refresh(cx);
                    cx.notify();
                });
            }));
        }
        if let Some(inspect) = self.inspect.clone() {
            menu = menu.item(PopupMenuItem::new("Inspecionar valor (Espaço)").on_click(move |_, window, cx| {
                inspect(target, false, window, cx);
            }));
        }
        let edit = &self.edit;
        let free = edit.new_row.is_none() && !edit.saving;
        if self.can_edit_column(col) && free && !edit.deleted.contains(&row) {
            let view = view.clone();
            let inspect = self.inspect.clone();
            menu = menu.item(PopupMenuItem::new("Editar célula").on_click(move |_, window, cx| {
                let started = view.update(cx, |s, cx| {
                    let started = s.delegate_mut().start_editor(target, window, cx);
                    cx.notify();
                    started
                });
                // texto com quebra de linha não cabe no editor da célula: edita pelo painel
                if !started && let Some(inspect) = &inspect {
                    inspect(target, true, window, cx);
                }
            }));
        }
        if edit.editable.table.is_some() && free {
            let label = if edit.deleted.contains(&row) { "Desfazer exclusão" } else { "Excluir linha (Delete)" };
            menu = menu.separator().item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                view.update(cx, |s, cx| {
                    s.delegate_mut().toggle_delete(row);
                    cx.notify();
                });
            }));
        }
        menu
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        if col_ix == 0 {
            return Some((self.data_index(row_ix).unwrap_or(row_ix) + 1).to_string().into());
        }
        let col = col_ix - 1;
        match self.source_row_at(row_ix) {
            Some(row) if col < self.numeric.len() => Some(self.cell(row, col).unwrap_or("NULL".into())),
            Some(_) => None,
            None => self.new_value(col).map(|v| v.unwrap_or_else(|| "NULL".into()).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_in_edit_never_narrower_than_the_minimum() {
        assert_eq!(column_width(48., 1., true), MIN_EDIT_WIDTH);
        assert_eq!(column_width(48., 1., false), 48.);
        assert_eq!(column_width(300., 1., true), 300.);
        assert_eq!(column_width(100., 1.5, false), 150.);
        assert_eq!(column_width(100., 1.5, true), MIN_EDIT_WIDTH);
    }
    use crate::tab::Editable;
    use mygui_db::TableEdit;
    use mygui_db::edit::KeyKind;

    fn editable_grid() -> ResultGrid {
        let row = |cells: &[Option<&str>]| cells.iter().map(|c| c.map(Into::into)).collect();
        let set = ResultSet {
            columns: vec!["id".into(), "nome".into()],
            numeric: vec![true, false],
            rows: vec![row(&[Some("1"), Some("Ana")]), row(&[Some("2"), Some("Bia")])],
            ..Default::default()
        };
        let mut grid = ResultGrid::new(Source::Result(set), 800.0);
        grid.set_editable(Editable {
            table: Some(TableEdit {
                db: "app".into(),
                table: "clientes".into(),
                keys: vec![(0, KeyKind::Integer)],
                editable: vec![1],
                not_null: vec![0],
            }),
            insert: None,
            reason: None,
        });
        grid
    }

    #[test]
    fn header_click_cycles_ascending_descending_off_and_keeps_the_filter() {
        let row = |cells: &[Option<&str>]| cells.iter().map(|c| c.map(Into::into)).collect();
        let set = ResultSet {
            columns: vec!["id".into(), "nome".into()],
            numeric: vec![true, false],
            rows: vec![row(&[Some("10"), Some("Ana")]), row(&[Some("9"), None]), row(&[Some("2"), Some("Bia")])],
            ..Default::default()
        };
        let mut grid = ResultGrid::new(Source::Result(set), 800.0);
        let order = |g: &ResultGrid| (0..g.rows()).map(|i| g.source_row(i)).collect::<Vec<_>>();
        assert_eq!(order(&grid), [0, 1, 2]);
        grid.toggle_sort(0);
        assert_eq!(order(&grid), [2, 1, 0]);
        grid.toggle_sort(0);
        assert_eq!(order(&grid), [0, 1, 2]);
        grid.toggle_sort(0);
        assert_eq!(grid.sort, None);
        assert!(grid.visible.is_none());
        grid.toggle_sort(1);
        assert_eq!(order(&grid), [0, 2, 1], "NULL por último");
        grid.set_filter("a");
        assert_eq!(order(&grid), [0, 2]);
        grid.toggle_sort(1);
        assert_eq!(order(&grid), [2, 0]);
    }

    #[test]
    fn value_filters_narrow_the_view_and_copy_as_where() {
        let mut grid = big_grid(14);
        grid.filter_by_value(3, 1, false);
        assert_eq!(grid.matching(), 2, "n3 nas linhas 3 e 10");
        assert_eq!(grid.count_label(false), "2 de 14 linha(s) · 1 filtro(s) por valor");
        grid.filter_by_value(3, 1, true);
        assert_eq!(grid.matching(), 12, "a última escolha no mesmo valor vale");
        grid.filter_by_value(0, 0, true);
        assert_eq!(grid.matching(), 11);
        grid.set_filter("n5");
        assert_eq!(grid.matching(), 2);
        grid.clear_value_filters();
        grid.set_filter("");
        assert!(grid.visible.is_none());
        assert_eq!(grid.where_text(3, 1).as_deref(), Some("`nome` = 'n3'"));
        assert_eq!(grid.where_text(3, 0).as_deref(), Some("`id` = 3"));
        assert_eq!(grid.where_text(99, 0), None);
    }

    #[test]
    fn excluding_the_only_value_leaves_zero_rows_and_clear_restores_all() {
        let row = |cells: &[Option<&str>]| cells.iter().map(|c| c.map(Into::into)).collect();
        let set = ResultSet {
            columns: vec!["id".into(), "status".into()],
            numeric: vec![true, false],
            rows: vec![row(&[Some("1"), Some("ativo")]), row(&[Some("2"), Some("ativo")])],
            ..Default::default()
        };
        let mut grid = ResultGrid::new(Source::Result(set), 800.0);
        assert_eq!(grid.value_filter_count(), 0);
        grid.filter_by_value(0, 1, true);
        assert_eq!(grid.matching(), 0);
        assert_eq!(grid.rows(), 0);
        assert_eq!(grid.value_filter_count(), 1);
        assert_eq!(grid.count_label(false), "0 de 2 linha(s) · 1 filtro(s) por valor");
        grid.clear_value_filters();
        assert_eq!(grid.matching(), 2);
        assert_eq!(grid.rows(), 2);
        assert_eq!(grid.value_filter_count(), 0);
    }

    fn big_grid(n: usize) -> ResultGrid {
        let rows =
            (0..n).map(|i| vec![Some(i.to_string().into()), Some(format!("n{}", i % 7).into())].into()).collect();
        let set = ResultSet {
            columns: vec!["id".into(), "nome".into()],
            numeric: vec![true, false],
            rows,
            ..Default::default()
        };
        ResultGrid::new(Source::Result(set), 800.0)
    }

    #[test]
    fn rows_load_progressively_and_the_count_says_how_many() {
        let mut grid = big_grid(1000);
        assert_eq!((grid.rows(), grid.matching()), (300, 1000));
        assert_eq!(grid.count_label(false), "1000 linha(s) · mostrando 300");
        assert_eq!(grid.count_label(true), "1000+ linha(s) · mostrando 300");
        assert!(grid.has_unshown());
        assert!(grid.show_more());
        assert_eq!(grid.rows(), 900);
        assert!(grid.show_more());
        assert_eq!((grid.rows(), grid.has_unshown()), (1000, false));
        assert!(!grid.show_more());
        assert_eq!(grid.count_label(false), "1000 linha(s)");
        // CSV leva o resultado todo, não só o que a grade carregou
        let mut grid = big_grid(1000);
        assert_eq!(grid.export_snapshot(false).render(export::Format::Csv).unwrap().lines().count(), 1001);
        // o filtro volta ao começo e a contagem mostra quantas passam
        grid.show_more();
        grid.set_filter("n3");
        assert_eq!(grid.shown_limit, 300);
        assert_eq!(grid.matching(), 143);
        assert_eq!(grid.rows(), 143);
        assert_eq!(grid.count_label(false), "143 de 1000 linha(s)");
        // A exportação guarda as linhas filtradas enquanto o diálogo de arquivo está aberto.
        grid.edit.editable.insert = Some(("app".into(), "t".into()));
        let snapshot = grid.export_snapshot(false);
        grid.set_filter("");
        assert_eq!(snapshot.render(export::Format::Ndjson).unwrap().lines().count(), 143);
        assert_eq!(snapshot.render(export::Format::Tsv).unwrap().lines().count(), 144);
        assert!(snapshot.render(export::Format::Insert).unwrap().starts_with("INSERT INTO `app`.`t` ("));
    }

    #[test]
    fn range_export_uses_selected_rows_in_grid_order() {
        let mut grid = big_grid(10);
        grid.set_filter("n3");
        grid.toggle_sort(0);
        grid.toggle_sort(0);
        grid.select_row(3, false);
        grid.select_row(3, true);
        let file = grid.export_snapshot(true).render(export::Format::Ndjson).unwrap();
        assert_eq!(file, r#"{"id": 3, "nome": "n3"}"#);

        grid.set_filter("");
        grid.select_row(6, false);
        grid.select_row(4, true);
        let file = grid.export_snapshot(true).render(export::Format::Ndjson).unwrap();
        let ids = file
            .lines()
            .map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap()["id"].as_u64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ids, [6, 5, 4]);
    }

    #[test]
    fn restoring_the_view_loads_up_to_the_row_and_puts_the_cursor_back() {
        let mut grid = big_grid(1000);
        assert_eq!(grid.restore_current(Target::Row(700, 1)), Some((700, 1)));
        assert_eq!(grid.rows(), 701, "carregou até a linha guardada");
        assert_eq!(grid.current_target(), Some(Target::Row(700, 1)));
        assert_eq!(grid.reveal_row(5), Some(5));
        // linha que não existe mais ou saiu do filtro: nada muda
        assert_eq!(grid.restore_current(Target::Row(5000, 0)), None);
        assert_eq!(grid.restore_current(Target::New(0)), None);
        grid.set_filter("n3");
        assert_eq!(grid.reveal_row(0), None, "a linha 0 (n0) não passa no filtro");
    }

    #[test]
    fn new_row_after_an_unloaded_row_loads_up_to_it() {
        let mut grid = big_grid(1000);
        grid.edit.editable.insert = Some(("app".into(), "t".into()));
        assert!(grid.open_new_row(Some(450)));
        assert_eq!(grid.rows(), 451, "carrega até a linha de referência");
        assert_eq!(grid.new_pos(), Some(451));
    }

    fn insertable_grid() -> ResultGrid {
        let mut grid = editable_grid();
        grid.edit.editable.insert = Some(("app".into(), "clientes".into()));
        grid
    }

    /// Resultado com origem por coluna: (alias, tabela real, coluna real, nome no resultado).
    fn joined_grid(cols: &[(&str, &str, &str, &str)], row: &[&str]) -> ResultGrid {
        let origins = cols
            .iter()
            .map(|(alias, table, org, name)| mygui_db::Origin {
                db: "app".into(),
                table: (*alias).into(),
                org_table: (*table).into(),
                name: (*name).into(),
                org_name: (*org).into(),
            })
            .collect();
        let set = ResultSet {
            columns: cols.iter().map(|c| c.3.to_string()).collect(),
            origins,
            numeric: vec![true; cols.len()],
            rows: vec![row.iter().map(|v| Some((*v).into())).collect()],
            ..Default::default()
        };
        ResultGrid::new(Source::Result(set), 800.0)
    }

    fn fk(columns: &[&str], ref_table: &str, ref_columns: &[&str]) -> ForeignKey {
        ForeignKey {
            name: "fk".into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            ref_db: "app".into(),
            ref_table: ref_table.into(),
            ref_columns: ref_columns.iter().map(|c| c.to_string()).collect(),
            on_delete: "RESTRICT".into(),
            on_update: "RESTRICT".into(),
            kind: LinkKind::Declared,
        }
    }

    #[test]
    fn fk_links_by_origin_in_a_join_with_aliases() {
        // SELECT j.id AS job_id, j.sentence_id AS id_sentenca, s.sentence, 1+1 AS x FROM jobs j JOIN sentence s …
        let mut grid = joined_grid(
            &[
                ("j", "jobs", "id", "job_id"),
                ("j", "jobs", "sentence_id", "id_sentenca"),
                ("s", "sentence", "sentence", "codigo"),
                ("", "", "", "x"),
            ],
            &["25913995", "10498", "RB.INT.GA.001", "2"],
        );
        assert_eq!(grid.source_tables(), [("app".into(), "jobs".into()), ("app".into(), "sentence".into())]);
        let follow: FollowFk = Rc::new(|_, _, _, _, _| {});
        grid.set_foreign_keys("app", "jobs", vec![fk(&["sentence_id"], "sentence", &["id"])], follow.clone());
        // a FK de outra tabela não pega coluna de mesmo nome que vem de `jobs`
        grid.set_foreign_keys("app", "sentence", vec![fk(&["id"], "outra", &["id"])], follow);
        assert!(grid.fk_target(0, 0).is_none());
        assert_eq!(
            grid.fk_target(0, 1),
            Some(("SELECT * FROM `app`.`sentence` WHERE `id` = 10498 LIMIT 200;".into(), "sentence".into()))
        );
        assert!(grid.fk_target(0, 2).is_none());
        assert!(grid.fk_target(0, 3).is_none());
    }

    #[test]
    fn primary_key_opens_its_own_record_only_when_the_result_mixes_tables() {
        let pk = ForeignKey { kind: LinkKind::Primary, ..fk(&["id"], "jobs", &["id"]) };
        let follow: FollowFk = Rc::new(|_, _, _, _, _| {});
        let mut joined = joined_grid(&[("j", "jobs", "id", "job_id"), ("s", "sentence", "id", "sid")], &["7", "9"]);
        joined.set_foreign_keys("app", "jobs", vec![pk.clone()], follow.clone());
        assert_eq!(joined.fk_target(0, 0).unwrap().0, "SELECT * FROM `app`.`jobs` WHERE `id` = 7 LIMIT 200;");
        assert!(joined.fk_target(0, 1).is_none());
        let mut single = joined_grid(&[("jobs", "jobs", "id", "id")], &["7"]);
        single.set_foreign_keys("app", "jobs", vec![pk], follow);
        assert!(single.fk_target(0, 0).is_none(), "já é a própria tabela");
    }

    #[test]
    fn badge_widens_the_column_so_the_values_are_not_cut() {
        let mut grid = joined_grid(
            &[("j", "jobs", "id", "job_id"), ("s", "sentence", "x", "cliente_nome_bem_longo")],
            &["25913995", "mackenziehomolog3-mackenziehomolog3"],
        );
        let before: Vec<f32> = grid.base_widths.clone();
        let pk = ForeignKey { kind: LinkKind::Primary, ..fk(&["id"], "jobs", &["id"]) };
        grid.set_foreign_keys("app", "jobs", vec![pk], Rc::new(|_, _, _, _, _| {}));
        assert!(grid.base_widths[0] >= before[0] + BADGE_W - 0.5, "a coluna com selo cresce");
        assert_eq!(grid.base_widths[1], before[1], "as outras ficam");
    }

    #[test]
    fn composite_fk_pairs_columns_of_the_same_alias_in_a_self_join() {
        // SELECT a.pai_x, b.pai_x, a.pai_y, b.pai_y FROM t a JOIN t b …
        let mut grid = joined_grid(
            &[
                ("a", "t", "pai_x", "ax"),
                ("b", "t", "pai_x", "bx"),
                ("a", "t", "pai_y", "ay"),
                ("b", "t", "pai_y", "by"),
            ],
            &["1", "3", "2", "4"],
        );
        grid.set_foreign_keys("app", "t", vec![fk(&["pai_x", "pai_y"], "p", &["x", "y"])], Rc::new(|_, _, _, _, _| {}));
        let a = "SELECT * FROM `app`.`p` WHERE `x` = 1 AND `y` = 2 LIMIT 200;";
        let b = "SELECT * FROM `app`.`p` WHERE `x` = 3 AND `y` = 4 LIMIT 200;";
        assert_eq!(grid.fk_target(0, 0).unwrap().0, a);
        assert_eq!(grid.fk_target(0, 2).unwrap().0, a);
        assert_eq!(grid.fk_target(0, 1).unwrap().0, b);
        assert_eq!(grid.fk_target(0, 3).unwrap().0, b);
    }

    #[test]
    fn record_carries_the_fk_link_only_while_the_cell_is_unchanged() {
        let mut grid = editable_grid();
        let fk = ForeignKey {
            name: "fk_nome".into(),
            columns: vec!["nome".into()],
            ref_db: "app".into(),
            ref_table: "pessoas".into(),
            ref_columns: vec!["nome".into()],
            on_delete: "CASCADE".into(),
            on_update: "RESTRICT".into(),
            kind: LinkKind::Declared,
        };
        grid.set_foreign_keys("app", "clientes", vec![fk], Rc::new(|_, _, _, _, _| {}));
        let fields = grid.record(1).expect("linha 1 está à mostra");
        assert_eq!(fields[0].name.as_ref(), "id");
        assert!(fields[0].fk.is_none());
        let (sql, table) = fields[1].fk.clone().expect("coluna de FK");
        assert_eq!(sql, "SELECT * FROM `app`.`pessoas` WHERE `nome` = 'Bia' LIMIT 200;");
        assert_eq!(table, "pessoas");

        grid.begin_edits();
        grid.apply_panel_value(Target::Row(1, 1), Some("Beatriz".into()));
        let changed = grid.record(1).unwrap();
        assert_eq!(changed[1].value.as_deref(), Some("Beatriz"));
        assert!(changed[1].fk.is_none(), "valor ainda não gravado não aponta para registro");

        grid.set_filter("ana");
        assert!(grid.record(1).is_none(), "saiu do filtro: o painel fecha");
        assert_eq!(grid.records(10).len(), 1);
    }

    #[test]
    fn new_row_goes_below_the_chosen_row_and_pushes_the_rest_down() {
        let mut grid = insertable_grid();
        assert!(grid.can_insert_now());
        assert!(grid.open_new_row(Some(0)));
        assert!(!grid.can_insert_now(), "já há linha nova");
        // 0 = Ana, 1 = linha nova, 2 = Bia
        assert_eq!(grid.new_pos(), Some(1));
        assert_eq!(grid.source_row_at(0), Some(0));
        assert_eq!(grid.source_row_at(1), None);
        assert_eq!(grid.source_row_at(2), Some(1));
        assert_eq!(grid.data_index(2), Some(1));
        assert_eq!(grid.table_row(0), 0);
        assert_eq!(grid.table_row(1), 2);
        assert_eq!(grid.rows(), 2);
    }

    #[test]
    fn new_row_at_the_end_or_after_a_filtered_out_row() {
        let mut grid = insertable_grid();
        assert!(grid.open_new_row(None));
        assert_eq!(grid.new_pos(), Some(2));
        grid.discard();

        assert!(grid.open_new_row(Some(1)));
        assert_eq!(grid.new_pos(), Some(2), "abaixo da última");
        grid.discard();

        grid.set_filter("ana");
        assert!(grid.open_new_row(Some(1)), "Bia saiu do filtro");
        assert_eq!(grid.new_pos(), Some(1), "sem a linha de referência, vai para o fim");
    }

    #[test]
    fn arrows_follow_the_sorted_view_and_skip_over_the_new_row() {
        let mut grid = insertable_grid();
        grid.toggle_sort(1);
        grid.toggle_sort(1); // Nome decrescente: Bia (fonte 1), Ana (fonte 0)
        assert_eq!(grid.source_row(0), 1);
        assert_eq!(grid.move_current(Step::Down), Some((0, 0)), "sem cursor cai na primeira célula");
        assert_eq!(grid.current_target(), Some(Target::Row(1, 0)));
        assert_eq!(grid.move_current(Step::Down), Some((1, 0)));
        assert_eq!(grid.current_target(), Some(Target::Row(0, 0)));
        assert_eq!(grid.move_current(Step::Right), Some((1, 1)));
        assert_eq!(grid.move_current(Step::Down), Some((1, 1)), "última linha: fica");

        // com a linha nova no fim, a seta desce até ela
        grid.open_new_row(None);
        assert_eq!(grid.move_current(Step::Down), Some((2, 1)));
        assert_eq!(grid.current_target(), Some(Target::New(1)));
        assert!(grid.in_new_row());
        assert_eq!(grid.move_current(Step::Up), Some((1, 1)));
        assert!(!grid.in_new_row());
    }

    #[test]
    fn deleting_last_row_clears_current_and_bounds_checks_accesses() {
        let mut grid = editable_grid();
        grid.current = Some(Target::Row(1, 1));
        assert!(grid.delete_current());
        let (rows, _): (Vec<_>, Vec<_>) = grid.changes().into_iter().unzip();
        grid.apply_saved(&rows, vec![None]);
        assert_eq!(grid.rows(), 1);
        assert_eq!(grid.current_target(), None);
        assert_eq!(grid.current_text(), None);
        assert!(grid.cell_info(Target::Row(1, 1)).is_none());
        assert_eq!(grid.raw_cell(1, 1), None);
    }

    #[test]
    fn deleting_earlier_row_shifts_current_target() {
        let mut grid = editable_grid();
        grid.current = Some(Target::Row(1, 1));
        grid.toggle_delete(0);
        let (rows, _): (Vec<_>, Vec<_>) = grid.changes().into_iter().unzip();
        let gone = grid.apply_saved(&rows, vec![None]);
        assert_eq!(gone, std::collections::BTreeSet::from([0]));
        assert_eq!(grid.rows(), 1);
        assert_eq!(grid.current_target(), Some(Target::Row(0, 1)));
        assert_eq!(grid.current_text().as_deref(), Some("Bia"));
    }

    #[test]
    fn out_of_bounds_grid_operations_do_not_panic() {
        let mut grid = editable_grid();
        grid.toggle_delete(99);
        grid.apply_panel_value(Target::Row(99, 1), Some("x".into()));
        assert!(grid.changes().is_empty());
        assert!(grid.cell_info(Target::Row(99, 1)).is_none());
        assert_eq!(grid.raw_cell(99, 1), None);

        let gone = std::collections::BTreeSet::from([0, 2]);
        assert_eq!(remap_target(Target::Row(0, 1), &gone, 2), None);
        assert_eq!(remap_target(Target::Row(1, 1), &gone, 2), Some(Target::Row(0, 1)));
        assert_eq!(remap_target(Target::Row(3, 1), &gone, 2), Some(Target::Row(1, 1)));
        assert_eq!(remap_target(Target::Row(5, 1), &gone, 2), None);
        assert_eq!(remap_target(Target::New(0), &gone, 2), Some(Target::New(0)));
    }

    #[test]
    fn horizontal_overflow_tracks_column_widths_and_extra_new_row_columns() {
        let mut grid = insertable_grid();
        assert!(!grid.has_horizontal_overflow(), "duas colunas cabem em 800 px");

        assert!(grid.fit(120.0));
        assert!(grid.has_horizontal_overflow(), "janela estreita precisa de barra horizontal");

        assert!(grid.fit(800.0));
        assert!(!grid.has_horizontal_overflow(), "ao alargar de volta, cabe sem barra");

        assert!(grid.open_new_row(None));
        let extra: Vec<mygui_db::InsertField> = (0..8)
            .map(|i| mygui_db::InsertField {
                name: format!("coluna_extra_{i}"),
                ty: "varchar(50)".into(),
                nullable: true,
                required: false,
            })
            .collect();
        grid.set_new_fields(extra);
        assert!(grid.has_horizontal_overflow(), "colunas extras da linha nova passam da largura");
    }
}
