//! Estado da edição pela grade, como na v1: rascunho por célula (`drafts`), linha nova
//! (`newRow`), o editor aberto numa célula e, além da v1, as linhas marcadas para excluir.
use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::table::{Column, TableState};
use gpui_kit::{AppContext as _, Context, Entity, Focusable as _, SharedString, Subscription, Window, px};
use mygui_db::{Change, ChangeKind, InsertField, Row};

use super::{ResultGrid, Source};
use crate::tab::Editable;

/// Uma célula da grade: linha da fonte (ou a linha nova) e coluna (sem a `#`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Row(usize, usize),
    New(usize),
}

/// Atualiza um `Target` após a exclusão de linhas da fonte (`gone`): devolve `None` se a linha
/// apontada foi excluída ou ficou fora dos limites.
pub(crate) fn remap_target(target: Target, gone: &BTreeSet<usize>, len: usize) -> Option<Target> {
    match target {
        Target::Row(row, col) => {
            if gone.contains(&row) {
                None
            } else {
                let next = row - gone.range(..row).count();
                (next < len).then_some(Target::Row(next, col))
            }
        }
        Target::New(col) => Some(Target::New(col)),
    }
}

/// Valor de uma célula da linha nova: ausente é `DEFAULT`; `Some(None)` é NULL.
pub type NewValue = Option<Option<String>>;

pub struct NewRow {
    /// Colunas da tabela (`None` enquanto carrega).
    pub fields: Option<Vec<InsertField>>,
    pub values: BTreeMap<String, Option<String>>,
    /// Linha da fonte abaixo da qual a linha nova aparece (como o `after` da v1); `None` = no fim.
    pub after: Option<usize>,
}

pub(super) struct CellEditor {
    pub target: Target,
    pub input: Entity<InputState>,
    /// Para o Esc: o valor de antes de abrir o editor.
    previous: NewValue,
    _subs: Vec<Subscription>,
}

#[derive(Default)]
pub struct EditState {
    pub editable: Editable,
    /// `Some` = modo de edição; linha da fonte → coluna → valor novo (`None` = NULL).
    pub drafts: Option<BTreeMap<usize, BTreeMap<usize, Option<String>>>>,
    pub deleted: BTreeSet<usize>,
    pub new_row: Option<NewRow>,
    pub(super) editor: Option<CellEditor>,
    pub saving: bool,
    pub error: Option<SharedString>,
}

impl EditState {
    /// Fecha o editor da célula (ao gravar, ou quando a linha nova sai).
    pub fn close_editor(&mut self) {
        self.editor = None;
    }

    pub fn pending(&self) -> bool {
        self.new_row.is_some() || self.drafts.as_ref().is_some_and(|d| !d.is_empty()) || !self.deleted.is_empty()
    }

    pub fn change_count(&self) -> usize {
        let updates = self.drafts.as_ref().map_or(0, |d| d.keys().filter(|r| !self.deleted.contains(r)).count());
        updates + self.deleted.len()
    }
}

impl ResultGrid {
    pub fn set_editable(&mut self, editable: Editable) {
        self.edit.editable = editable;
    }

    pub fn edit(&self) -> &EditState {
        &self.edit
    }

    pub fn edit_mut(&mut self) -> &mut EditState {
        &mut self.edit
    }

    pub fn can_edit_column(&self, col: usize) -> bool {
        self.edit.editable.table.as_ref().is_some_and(|t| t.editable.contains(&col))
    }

    /// "Editar dados".
    pub fn begin_edits(&mut self) {
        if self.edit.editable.table.is_some() && self.edit.new_row.is_none() {
            self.edit.drafts.get_or_insert_default();
        }
    }

    /// "Descartar" / "Sair da edição". Durante a gravação não faz nada: a gravação segue e as
    /// alterações são consumidas por ela.
    pub fn discard(&mut self) {
        if self.edit.saving {
            return;
        }
        self.edit.drafts = None;
        self.edit.deleted.clear();
        self.edit.editor = None;
        self.edit.error = None;
        self.close_new_row();
    }

    fn close_new_row(&mut self) {
        // o editor, se aberto, era de uma célula da linha nova
        self.edit.editor = None;
        self.edit.new_row = None;
        self.columns.truncate(self.result_columns() + 1);
        self.names.truncate(self.result_columns());
    }

    fn result_columns(&self) -> usize {
        self.numeric.len()
    }

    /// Valor mostrado numa célula da fonte: o rascunho, se houver.
    pub(super) fn shown(&self, row: usize, col: usize) -> Option<String> {
        if let Some(paged) = &self.paged {
            return paged.cell(row, col, str::to_owned);
        }
        self.shown_str(row, col).map(str::to_string)
    }

    /// Como [`Self::shown`], sem copiar o valor (células grandes não são duplicadas a cada quadro).
    pub(super) fn shown_str(&self, row: usize, col: usize) -> Option<&str> {
        match self.edit.drafts.as_ref().and_then(|d| d.get(&row)).and_then(|r| r.get(&col)) {
            Some(v) => v.as_deref(),
            None => self.raw(row, col),
        }
    }

    fn raw(&self, row: usize, col: usize) -> Option<&str> {
        match &self.source {
            Source::Result(r) => r.rows.get(row)?.get(col).and_then(|v| v.as_deref()),
            Source::Synthetic { .. } => None,
        }
    }

    pub(super) fn is_changed(&self, row: usize, col: usize) -> bool {
        self.edit.drafts.as_ref().and_then(|d| d.get(&row)).is_some_and(|r| r.contains_key(&col))
    }

    /// Campo da linha nova na coluna `col` (só a primeira coluna com o nome, como a v1).
    pub(super) fn new_field(&self, col: usize) -> Option<&InsertField> {
        let name = self.names.get(col)?;
        if self.names.iter().position(|n| n == name) != Some(col) {
            return None;
        }
        self.edit.new_row.as_ref()?.fields.as_ref()?.iter().find(|f| &f.name == name)
    }

    pub(super) fn new_value(&self, col: usize) -> NewValue {
        let name = self.names.get(col)?;
        self.edit.new_row.as_ref()?.values.get(name).cloned()
    }

    /// Marca ou desmarca a linha para excluir (entra no modo de edição).
    pub fn toggle_delete(&mut self, row: usize) {
        if self.edit.editable.table.is_none() || self.edit.new_row.is_some() || self.edit.saving || row >= self.total()
        {
            return;
        }
        self.begin_edits();
        if !self.edit.deleted.remove(&row) {
            self.edit.deleted.insert(row);
        }
    }

    /// A linha da fonte sob o índice da tabela (`None` na linha nova).
    pub fn source_row_at(&self, row_ix: usize) -> Option<usize> {
        self.data_index(row_ix).map(|d| self.source_row(d))
    }

    /// Posição de uma linha da fonte entre as mostradas (depois do filtro e da ordenação).
    pub fn display_index(&self, source: usize) -> Option<usize> {
        match &self.visible {
            None => (source < self.total()).then_some(source),
            Some(v) => v.iter().position(|&r| r == source),
        }
    }

    /// Linha da tabela em que a linha nova aparece: logo abaixo de `after`, se ela está à mostra,
    /// ou no fim. `None` sem linha nova.
    pub fn new_pos(&self) -> Option<usize> {
        let new_row = self.edit.new_row.as_ref()?;
        let end = self.rows();
        Some(new_row.after.and_then(|a| self.display_index(a)).map_or(end, |d| d + 1))
    }

    /// Índice entre as linhas de dados mostradas da linha `row_ix` da tabela (a linha nova, se
    /// aberta, empurra as de baixo); `None` na própria linha nova.
    pub(super) fn data_index(&self, row_ix: usize) -> Option<usize> {
        let data = match self.new_pos() {
            Some(pos) if row_ix == pos => return None,
            Some(pos) if row_ix > pos => row_ix - 1,
            _ => row_ix,
        };
        (data < self.rows()).then_some(data)
    }

    /// Linha da tabela da linha de dados mostrada `data`.
    pub(super) fn table_row(&self, data: usize) -> usize {
        data + usize::from(self.new_pos().is_some_and(|pos| data >= pos))
    }

    /// Dá para abrir uma linha nova agora (duplo clique no número ou na área vazia)?
    pub fn can_insert_now(&self) -> bool {
        self.edit.editable.insert.is_some()
            && self.edit.new_row.is_none()
            && self.edit.drafts.is_none()
            && !self.edit.saving
            && !self.vertical
    }

    /// Alterações pendentes, em ordem de linha: excluir vence alterar.
    pub fn changes(&self) -> Vec<(usize, Change)> {
        let Source::Result(r) = &self.source else { return vec![] };
        let row = |i: usize| -> Option<Row> { r.rows.get(i).cloned() };
        let mut out: Vec<(usize, Change)> = self
            .edit
            .drafts
            .iter()
            .flatten()
            .filter(|(i, values)| !values.is_empty() && !self.edit.deleted.contains(i))
            .filter_map(|(&i, values)| {
                let values = values.iter().map(|(&j, v)| (j, v.clone())).collect();
                Some((i, Change { row: row(i)?, kind: ChangeKind::Update(values) }))
            })
            .chain(
                self.edit.deleted.iter().filter_map(|&i| Some((i, Change { row: row(i)?, kind: ChangeKind::Delete }))),
            )
            .collect();
        out.sort_by_key(|(i, _)| *i);
        out
    }

    /// Depois de gravar: as linhas ficam como o banco devolveu; as excluídas saem da grade.
    /// Devolve os índices originais das linhas excluídas.
    pub fn apply_saved(&mut self, rows: &[usize], saved: Vec<Option<Row>>) -> BTreeSet<usize> {
        let Source::Result(r) = &mut self.source else { return BTreeSet::new() };
        let r = std::sync::Arc::make_mut(r);
        let mut gone = BTreeSet::new();
        for (&i, row) in rows.iter().zip(saved) {
            match row {
                Some(row) => {
                    if let Some(slot) = r.rows.get_mut(i) {
                        *slot = row;
                    }
                }
                None => _ = gone.insert(i),
            }
        }
        let mut i = 0;
        r.rows.retain(|_| {
            i += 1;
            !gone.contains(&(i - 1))
        });
        let remaining = r.rows.len();
        self.edit.drafts = None;
        self.edit.deleted.clear();
        self.edit.editor = None;
        self.edit.error = None;
        self.current = self.current.and_then(|t| remap_target(t, &gone, remaining));
        let filter = self.filter.clone();
        self.set_filter(&filter);
        gone
    }

    /// "＋ Linha": abre a linha nova abaixo de `after` (ou no fim); as colunas chegam depois.
    pub fn open_new_row(&mut self, after: Option<usize>) -> bool {
        if self.edit.editable.insert.is_none()
            || self.edit.new_row.is_some()
            || self.edit.drafts.is_some()
            || self.edit.saving
        {
            return false;
        }
        self.edit.error = None;
        self.vertical = false;
        // a linha de referência tem que estar entre as carregadas
        if let Some(at) = after.and_then(|a| self.display_index(a)) {
            self.shown_limit = self.shown_limit.max(at + 1);
        }
        self.edit.new_row = Some(NewRow { fields: None, values: BTreeMap::new(), after });
        true
    }

    /// Colunas da tabela chegaram: as que não estão no resultado entram à direita (como a v1).
    /// Devolve a coluna a editar primeiro (a primeira obrigatória).
    pub fn set_new_fields(&mut self, fields: Vec<InsertField>) -> Option<usize> {
        let new_row = self.edit.new_row.as_mut()?;
        let missing: Vec<&InsertField> = fields.iter().filter(|f| !self.names.contains(&f.name)).collect();
        for f in missing {
            let w = ((f.name.chars().count() + 2) as f32 * super::CHAR_W + 26.).clamp(90., 460.);
            let i = self.names.len();
            self.columns.push(
                Column::new(SharedString::from(format!("c{i}")), SharedString::from(f.name.clone())).width(px(w)).p_0(),
            );
            self.names.push(f.name.clone());
        }
        new_row.fields = Some(fields);
        let editable: Vec<usize> = (0..self.names.len()).filter(|&c| self.new_field(c).is_some()).collect();
        editable.iter().copied().find(|&c| self.new_field(c).is_some_and(|f| f.required)).or(editable.first().copied())
    }

    pub fn new_row_failed(&mut self, error: String) {
        self.close_new_row();
        self.edit.error = Some(error.into());
    }

    /// Valores da linha nova para o `INSERT` (sem as colunas em `DEFAULT`).
    pub fn new_values(&self) -> Vec<(String, Option<String>)> {
        self.edit
            .new_row
            .as_ref()
            .map_or_else(Vec::new, |n| n.values.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    }

    pub fn finish_insert(&mut self) {
        self.close_new_row();
        self.edit.error = None;
    }

    fn set_value(&mut self, target: Target, value: NewValue) {
        match target {
            Target::Row(row, col) => {
                if row >= self.total() {
                    return;
                }
                let Some(value) = value else { return };
                let original = self.raw(row, col).map(str::to_string);
                let Some(drafts) = self.edit.drafts.as_mut() else { return };
                let cells = drafts.entry(row).or_default();
                if value == original {
                    cells.remove(&col);
                } else {
                    cells.insert(col, value);
                }
                if cells.is_empty() {
                    drafts.remove(&row);
                }
            }
            Target::New(col) => {
                let Some(name) = self.names.get(col).cloned() else { return };
                let Some(new_row) = self.edit.new_row.as_mut() else { return };
                match value {
                    Some(v) => _ = new_row.values.insert(name, v),
                    None => _ = new_row.values.remove(&name),
                }
            }
        }
    }

    /// Coluna do resultado com o editor aberto.
    pub(super) fn editing_col(&self) -> Option<usize> {
        self.edit.editor.as_ref().map(|e| match e.target {
            Target::Row(_, col) | Target::New(col) => col,
        })
    }

    pub(super) fn is_editing(&self, target: Target) -> bool {
        self.edit.editor.as_ref().is_some_and(|e| e.target == target)
    }

    pub(super) fn editor_input(&self) -> Option<&Entity<InputState>> {
        self.edit.editor.as_ref().map(|e| &e.input)
    }

    /// Abre o editor na célula. Texto com quebra de linha não cabe no editor de uma linha:
    /// devolve `false` e a célula fica como está.
    pub fn start_editor(&mut self, target: Target, window: &mut Window, cx: &mut Context<TableState<Self>>) -> bool {
        if self.edit.saving {
            return false;
        }
        let previous: NewValue = match target {
            Target::Row(row, col) => {
                if row >= self.total()
                    || !self.can_edit_column(col)
                    || self.edit.new_row.is_some()
                    || self.edit.deleted.contains(&row)
                {
                    return false;
                }
                self.begin_edits();
                Some(self.shown(row, col))
            }
            Target::New(col) => {
                if self.new_field(col).is_none() {
                    return false;
                }
                self.new_value(col)
            }
        };
        let text = previous.clone().flatten().unwrap_or_default();
        if text.contains('\n') {
            return false;
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let subs = vec![cx.subscribe_in(
            &input,
            window,
            move |state: &mut TableState<Self>, input, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    let v = input.read(cx).value().to_string();
                    state.delegate_mut().set_value(target, Some(Some(v)));
                    cx.notify();
                }
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    if !state.delegate().is_editing(target) {
                        return;
                    }
                    state.delegate_mut().edit.editor = None;
                    if matches!(e, InputEvent::PressEnter { .. }) {
                        window.focus(&state.focus_handle(cx), cx);
                    }
                    cx.notify();
                }
                InputEvent::Focus => {}
            },
        )];
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.edit.editor = Some(CellEditor { target, input, previous, _subs: subs });
        true
    }

    /// Esc: volta o valor de antes e fecha o editor.
    pub(super) fn cancel_editor(&mut self) {
        if let Some(editor) = self.edit.editor.take() {
            self.set_value(editor.target, editor.previous);
        }
    }

    /// Botões NULL e DEFAULT do editor.
    pub(super) fn set_from_editor(&mut self, value: NewValue) {
        if let Some(editor) = self.edit.editor.take() {
            self.set_value(editor.target, value);
        }
    }

    /// Aplica valor vindo do painel lateral no rascunho da grade (ou na linha nova).
    /// `false` quando nada foi aplicado (gravando, linha excluída, coluna não editável).
    pub fn apply_panel_value(&mut self, target: Target, value: Option<String>) -> bool {
        if self.edit.saving {
            return false;
        }
        if let Target::Row(row, col) = target {
            if row >= self.total()
                || !self.can_edit_column(col)
                || self.edit.new_row.is_some()
                || self.edit.deleted.contains(&row)
            {
                return false;
            }
            self.begin_edits();
        }
        self.set_value(target, Some(value));
        true
    }
}
