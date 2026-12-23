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
    /// Até `MAX_AUTO_SQL` (em unidades UTF-16, como o `length` da v1): só então há recolhimento.
    auto: bool,
    parsed: OnceLock<Parsed<'a>>,
}

/// Tamanho do texto como o JavaScript da v1 conta (`doc.length`: unidades UTF-16).
pub fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

impl<'a> Document<'a> {
    pub fn new(text: &'a str) -> Self {
        let line_starts = std::iter::once(0).chain(text.match_indices('\n').map(|(k, _)| k + 1)).collect();
        let auto = js_len(text) <= MAX_AUTO_SQL;
        Self { text, line_starts, auto, parsed: OnceLock::new() }
    }

    /// (início, fim) da linha que contém `pos`, sem o `\n` e sem o `\r` de um CRLF.
    pub fn line_at(&self, pos: usize) -> (usize, usize) {
        let k = self.line_starts.partition_point(|&s| s <= pos) - 1;
        let start = self.line_starts[k];
        let mut end = self.line_starts.get(k + 1).map_or(self.text.len(), |&s| s - 1);
        if end > start && self.text.as_bytes()[end - 1] == b'\r' {
            end -= 1;
        }
        (start, end)
    }

    fn parsed(&self) -> &Parsed<'a> {
        self.parsed.get_or_init(|| {
            let ranges = statements(self.text)?;
            let mut folds = HashMap::new();
            if self.auto {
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
        if !self.auto {
            return None;
        }
        self.parsed().as_ref().ok().map(|(_, folds)| folds)
    }

    pub fn fold_at(&self, line_start: usize) -> Option<(usize, usize)> {
        self.folds().and_then(|f| f.get(&line_start).copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linha_crlf_nao_inclui_o_retorno() {
        let doc = Document::new("SELECT 1;\r\nSELECT 2;");
        assert_eq!(doc.line_at(0), (0, 9));
        assert_eq!(doc.line_at(12), (11, 20));
    }

    #[test]
    fn limite_de_recolhimento_conta_como_a_v1() {
        // 160 mil "é": 320 mil bytes de UTF-8, mas 160 mil unidades UTF-16 (o `length` da v1)
        let text = "é".repeat(160_000);
        assert!(Document::new(&text).folds().is_some());
        let longo = "é".repeat(MAX_AUTO_SQL + 1);
        assert!(Document::new(&longo).folds().is_none());
    }

    #[test]
    fn acima_do_limite_consulta_sob_o_cursor_e_erro_continuam_certos() {
        // o que o Executar e o aviso de erro usam continua valendo sem recolhimento
        let espaco = " ".repeat(MAX_AUTO_SQL);
        let ok = format!("SELECT 1;\n{espaco}\nSELECT 2");
        let doc = Document::new(&ok);
        assert!(doc.folds().is_none() && doc.error().is_none());
        let pos = ok.len() - 1;
        let s = doc.statement_at(pos).expect("sem erro").expect("há consulta");
        assert_eq!(&ok[s.from..s.body_end], "SELECT 2");

        let ruim = format!("{espaco}\nCREATE PROCEDURE p() BEGIN SELECT 1; END;");
        let doc = Document::new(&ruim);
        assert!(doc.folds().is_none());
        assert!(doc.error().is_some());
        assert!(doc.statement_at(0).is_err());
    }
}
