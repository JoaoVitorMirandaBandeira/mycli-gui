//! Teclado na grade (#73): setas, Home/End e PageUp/PageDown movem a célula ativa (`current`, a
//! que Ctrl+C, Delete e Espaço usam), e Tab/Shift+Tab andam entre as células da linha nova.
use gpui_kit::component::table::TableState;
use gpui_kit::{Context, Window};

use super::ResultGrid;
use super::edit::Target;

/// Linhas que PageUp e PageDown pulam.
const PAGE_ROWS: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

impl Step {
    /// A tecla (nome do `Keystroke`) que move o cursor, sem modificadores.
    pub fn from_key(key: &str) -> Option<Step> {
        Some(match key {
            "up" => Step::Up,
            "down" => Step::Down,
            "left" => Step::Left,
            "right" => Step::Right,
            "home" => Step::Home,
            "end" => Step::End,
            "pageup" => Step::PageUp,
            "pagedown" => Step::PageDown,
            _ => return None,
        })
    }
}

/// Para onde o passo leva numa grade de `rows` × `cols` células (linha, coluna). Sem cursor, o
/// primeiro movimento cai na primeira célula. Nas bordas fica onde está.
fn step_cell(rows: usize, cols: usize, from: Option<(usize, usize)>, step: Step) -> Option<(usize, usize)> {
    if rows == 0 || cols == 0 {
        return None;
    }
    let Some((row, col)) = from else { return Some((0, 0)) };
    let (row, col) = (row.min(rows - 1), col.min(cols - 1));
    Some(match step {
        Step::Up => (row.saturating_sub(1), col),
        Step::Down => ((row + 1).min(rows - 1), col),
        Step::Left => (row, col.saturating_sub(1)),
        Step::Right => (row, (col + 1).min(cols - 1)),
        Step::Home => (row, 0),
        Step::End => (row, cols - 1),
        Step::PageUp => (row.saturating_sub(PAGE_ROWS), col),
        Step::PageDown => ((row + PAGE_ROWS).min(rows - 1), col),
    })
}

impl ResultGrid {
    /// A célula ativa em coordenadas da tabela (linha da tabela, coluna sem a `#`).
    fn current_cell(&self) -> Option<(usize, usize)> {
        match self.current? {
            Target::Row(source, col) => Some((self.table_row(self.display_index(source)?), col)),
            Target::New(col) => Some((self.new_pos()?, col)),
        }
    }

    /// Move a célula ativa. Devolve (linha da tabela, coluna) para a tabela rolar até ela.
    pub fn move_current(&mut self, step: Step) -> Option<(usize, usize)> {
        let rows = self.rows() + usize::from(self.edit.new_row.is_some());
        let (row, col) = step_cell(rows, self.numeric.len(), self.current_cell(), step)?;
        self.current = Some(match self.data_index(row) {
            Some(data) => Target::Row(self.source_row(data), col),
            None => Target::New(col),
        });
        Some((row, col))
    }

    /// Faz a linha da fonte aparecer na grade (carrega até ela) e devolve a linha da tabela;
    /// `None` se ela não existe ou não passa no filtro.
    pub fn reveal_row(&mut self, source_row: usize) -> Option<usize> {
        let at = self.display_index(source_row)?;
        self.shown_limit = self.shown_limit.max(at + 1);
        Some(self.table_row(at))
    }

    /// Põe o cursor em `target` (de antes de uma navegação) se a linha ainda existe; devolve
    /// (linha da tabela, coluna) dele.
    pub fn restore_current(&mut self, target: Target) -> Option<(usize, usize)> {
        let Target::Row(source, col) = target else { return None };
        let row = self.reveal_row(source)?;
        let col = col.min(self.numeric.len().checked_sub(1)?);
        self.current = Some(Target::Row(source, col));
        Some((row, col))
    }

    /// A linha nova tem o cursor ou o editor?
    pub fn in_new_row(&self) -> bool {
        match &self.edit.editor {
            Some(editor) => matches!(editor.target, Target::New(_)),
            None => matches!(self.current, Some(Target::New(_))),
        }
    }

    /// Tab (`forward`) e Shift+Tab: passa para a célula editável vizinha da linha nova e abre o
    /// editor nela. O valor do editor atual já está guardado (a cada tecla). Devolve a coluna que
    /// recebeu o cursor, ou `None` se não há vizinha (o editor atual fica aberto).
    pub fn tab_new_row(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<usize> {
        let from = match (&self.edit.editor, self.current) {
            (Some(editor), _) => match editor.target {
                Target::New(col) => col,
                Target::Row(..) => return None,
            },
            (None, Some(Target::New(col))) => col,
            _ => return None,
        };
        let editable = |g: &Self, c: usize| g.new_field(c).is_some();
        let next = if forward {
            (from + 1..self.names.len()).find(|&c| editable(self, c))
        } else {
            (0..from).rev().find(|&c| editable(self, c))
        }?;
        self.edit.editor = None;
        self.current = Some(Target::New(next));
        self.start_editor(Target::New(next), window, cx);
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setas_andam_uma_celula_e_param_nas_bordas() {
        let go = |from, step| step_cell(4, 3, from, step);
        assert_eq!(go(Some((1, 1)), Step::Up), Some((0, 1)));
        assert_eq!(go(Some((0, 1)), Step::Up), Some((0, 1)));
        assert_eq!(go(Some((1, 1)), Step::Down), Some((2, 1)));
        assert_eq!(go(Some((3, 1)), Step::Down), Some((3, 1)));
        assert_eq!(go(Some((1, 1)), Step::Left), Some((1, 0)));
        assert_eq!(go(Some((1, 0)), Step::Left), Some((1, 0)));
        assert_eq!(go(Some((1, 1)), Step::Right), Some((1, 2)));
        assert_eq!(go(Some((1, 2)), Step::Right), Some((1, 2)));
    }

    #[test]
    fn home_end_e_paginas() {
        assert_eq!(step_cell(100, 5, Some((50, 2)), Step::Home), Some((50, 0)));
        assert_eq!(step_cell(100, 5, Some((50, 2)), Step::End), Some((50, 4)));
        assert_eq!(step_cell(100, 5, Some((50, 2)), Step::PageDown), Some((65, 2)));
        assert_eq!(step_cell(100, 5, Some((95, 2)), Step::PageDown), Some((99, 2)));
        assert_eq!(step_cell(100, 5, Some((3, 2)), Step::PageUp), Some((0, 2)));
    }

    #[test]
    fn sem_cursor_a_primeira_tecla_cai_na_primeira_celula() {
        assert_eq!(step_cell(4, 3, None, Step::Down), Some((0, 0)));
        assert_eq!(step_cell(4, 3, None, Step::Right), Some((0, 0)));
        assert_eq!(step_cell(0, 3, None, Step::Down), None);
        assert_eq!(step_cell(4, 0, Some((0, 0)), Step::Down), None);
    }

    #[test]
    fn cursor_fora_da_grade_volta_para_dentro() {
        // o resultado encolheu (filtro) com o cursor numa linha que não existe mais
        assert_eq!(step_cell(2, 2, Some((9, 9)), Step::Up), Some((0, 1)));
    }

    #[test]
    fn so_as_teclas_de_movimento_valem() {
        assert_eq!(Step::from_key("up"), Some(Step::Up));
        assert_eq!(Step::from_key("pagedown"), Some(Step::PageDown));
        assert_eq!(Step::from_key("space"), None);
        assert_eq!(Step::from_key("tab"), None);
    }
}
