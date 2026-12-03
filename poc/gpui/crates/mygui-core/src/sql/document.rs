use std::collections::HashMap;
use std::sync::OnceLock;

use super::{MAX_AUTO_SQL, SqlParseError, Statement, statements};

/// Início da linha → (fim da linha, fim da instrução).
type Folds = HashMap<usize, (usize, usize)>;
type Parsed<'a> = Result<(Vec<Statement<'a>>, Folds), SqlParseError>;

/// Texto do editor com as instruções e as setas de recolher, calculadas uma vez por versão.
pub struct Document<'a> {
    pub text: &'a str,
    pub line_starts: Vec<usize>,
    parsed: OnceLock<Parsed<'a>>,
}

impl<'a> Document<'a> {
    pub fn new(text: &'a str) -> Self {
        let line_starts = std::iter::once(0).chain(text.match_indices('\n').map(|(k, _)| k + 1)).collect();
        Self { text, line_starts, parsed: OnceLock::new() }
    }

    /// (início, fim) da linha que contém `pos`, sem o `\n`.
    pub fn line_at(&self, pos: usize) -> (usize, usize) {
        let k = self.line_starts.partition_point(|&s| s <= pos) - 1;
        let end = self.line_starts.get(k + 1).map_or(self.text.len(), |&s| s - 1);
        (self.line_starts[k], end)
    }

    fn parsed(&self) -> &Parsed<'a> {
        self.parsed.get_or_init(|| {
            let ranges = statements(self.text)?;
            let mut folds = HashMap::new();
            if self.text.len() <= MAX_AUTO_SQL {
                for r in &ranges {
                    let (first_from, first_to) = self.line_at(r.from);
                    if r.to > first_to {
                        folds.insert(first_from, (first_to, r.to));
                    }
                }
            }
            Ok((ranges, folds))
        })
    }

    pub fn error(&self) -> Option<&SqlParseError> {
        self.parsed().as_ref().err()
    }

    /// A instrução que roda com o cursor em `pos`: numa linha vazia ou de comentário, a anterior;
    /// antes de todas, a primeira.
    pub fn statement_at(&self, pos: usize) -> Result<Option<Statement<'a>>, SqlParseError> {
        let (ranges, _) = self.parsed().as_ref().map_err(Clone::clone)?;
        let (line_from, line_to) = self.line_at(pos);
        let low = ranges.partition_point(|r| r.from <= pos);
        let previous = low.checked_sub(1).map(|k| ranges[k]);
        let next = ranges.get(low).copied();
        Ok(match (previous, next) {
            (Some(p), _) if p.to >= line_from => Some(p),
            (_, Some(n)) if n.from <= line_to => Some(n),
            (p, n) => p.or(n),
        })
    }

    /// Setas de recolher: início da linha → (fim da linha, fim da instrução).
    /// Acima de `MAX_AUTO_SQL` não há nenhuma.
    pub fn folds(&self) -> Option<&Folds> {
        if self.text.len() > MAX_AUTO_SQL {
            return None;
        }
        self.parsed().as_ref().ok().map(|(_, folds)| folds)
    }

    pub fn fold_at(&self, line_start: usize) -> Option<(usize, usize)> {
        self.folds().and_then(|f| f.get(&line_start).copied())
    }
}
