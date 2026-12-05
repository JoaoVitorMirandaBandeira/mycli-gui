//! Comentar e descomentar linhas (Ctrl+/): alterna `-- ` no começo das linhas tocadas pela seleção.
use std::ops::Range;

/// A troca a aplicar no editor: o texto das linhas tocadas e a seleção depois dela.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentEdit {
    /// Trecho do texto original que `text` substitui (linhas inteiras, sem o `\n` final).
    pub range: Range<usize>,
    pub text: String,
    /// Seleção (ou cursor) a restaurar, nos offsets do texto já trocado.
    pub selection: Range<usize>,
}

const MARK: &str = "-- ";

/// O `-- ` (ou `--` sozinho na linha) no começo da linha, depois da indentação: `(posição, tamanho)`.
fn mark_in(line: &str) -> Option<(usize, usize)> {
    let at = line.len() - line.trim_start_matches([' ', '\t']).len();
    let rest = &line[at..];
    if rest.starts_with(MARK) {
        Some((at, MARK.len()))
    } else if rest.trim_end() == "--" {
        Some((at, 2))
    } else {
        None
    }
}

/// Alterna o comentário nas linhas tocadas por `selection` (offsets em bytes). Se toda linha com
/// texto já começa por `-- `, tira a marca; senão põe `-- ` na coluna da menor indentação.
/// Linhas em branco ficam como estão. `None` quando não há linha com texto.
///
/// Uma seleção que termina no começo de uma linha não toca essa linha, como nos outros editores.
pub fn toggle_line_comment(text: &str, selection: Range<usize>) -> Option<CommentEdit> {
    let (start, end) = (selection.start.min(text.len()), selection.end.min(text.len()));
    let from = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let last = if end > start && text[..end].ends_with('\n') { end - 1 } else { end };
    let to = text[last..].find('\n').map_or(text.len(), |i| last + i);
    let lines: Vec<(usize, &str)> = {
        let mut at = from;
        text[from..to]
            .split('\n')
            .map(|l| {
                let item = (at, l);
                at += l.len() + 1;
                item
            })
            .collect()
    };
    let code: Vec<&(usize, &str)> = lines.iter().filter(|(_, l)| !l.trim().is_empty()).collect();
    if code.is_empty() {
        return None;
    }
    let uncomment = code.iter().all(|(_, l)| mark_in(l).is_some());
    let indent = code.iter().map(|(_, l)| l.len() - l.trim_start_matches([' ', '\t']).len()).min().unwrap_or(0);

    // (posição no texto original, bytes acrescentados (+) ou tirados (-))
    let mut changes: Vec<(usize, isize)> = Vec::new();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for &(at, line) in &lines {
        if line.trim().is_empty() {
            out.push(line.to_string());
        } else if uncomment {
            let (col, len) = mark_in(line)?; // `uncomment` só vale se toda linha com texto tem a marca
            out.push(format!("{}{}", &line[..col], &line[col + len..]));
            changes.push((at + col, -(len as isize)));
        } else {
            out.push(format!("{}{MARK}{}", &line[..indent], &line[indent..]));
            changes.push((at + indent, MARK.len() as isize));
        }
    }
    let map = |pos: usize| -> usize {
        let mut shift = 0isize;
        for &(p, delta) in &changes {
            if delta > 0 {
                if pos >= p {
                    shift += delta;
                }
            } else if pos > p {
                shift += delta.max(-((pos - p) as isize));
            }
        }
        (pos as isize + shift) as usize - from
    };
    let new_start = from + map(start);
    let new_end = from + map(end);
    Some(CommentEdit { range: from..to, text: out.join("\n"), selection: new_start..new_end })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Aplica a troca e devolve o texto resultante.
    fn apply(text: &str, e: &CommentEdit) -> String {
        format!("{}{}{}", &text[..e.range.start], e.text, &text[e.range.end..])
    }

    fn toggle(text: &str, sel: Range<usize>) -> (String, Range<usize>) {
        let e = toggle_line_comment(text, sel).expect("há linha com texto");
        (apply(text, &e), e.selection)
    }

    #[test]
    fn comenta_a_linha_do_cursor() {
        let (out, sel) = toggle("select 1;\nselect 2;", 12..12);
        assert_eq!(out, "select 1;\n-- select 2;");
        assert_eq!(sel, 15..15);
    }

    #[test]
    fn descomenta_a_linha_do_cursor() {
        let (out, sel) = toggle("select 1;\n-- select 2;", 15..15);
        assert_eq!(out, "select 1;\nselect 2;");
        assert_eq!(sel, 12..12);
    }

    #[test]
    fn comenta_varias_linhas_na_menor_indentacao() {
        let text = "select\n    a,\n  b\nfrom t";
        let (out, _) = toggle(text, 0..text.len());
        assert_eq!(out, "-- select\n--     a,\n--   b\n-- from t");
        let (out, _) = toggle("  select\n      a", 0..16);
        assert_eq!(out, "  -- select\n  --     a");
    }

    #[test]
    fn descomentar_exige_todas_as_linhas_comentadas() {
        // mistura: comenta de novo todas (as já comentadas ganham outro nível)
        let (out, _) = toggle("-- a\nb", 0..6);
        assert_eq!(out, "-- -- a\n-- b");
        let (out, _) = toggle("-- a\n-- b", 0..9);
        assert_eq!(out, "a\nb");
    }

    #[test]
    fn linhas_em_branco_ficam_como_estao() {
        let (out, _) = toggle("a\n\nb", 0..4);
        assert_eq!(out, "-- a\n\n-- b");
        let (out, _) = toggle("-- a\n\n-- b", 0..10);
        assert_eq!(out, "a\n\nb");
    }

    #[test]
    fn so_linha_em_branco_nao_muda_nada() {
        assert_eq!(toggle_line_comment("a\n\nb", 2..2), None);
        assert_eq!(toggle_line_comment("", 0..0), None);
    }

    #[test]
    fn selecao_que_termina_no_inicio_de_linha_nao_toca_a_seguinte() {
        let (out, _) = toggle("a\nb\nc", 0..4);
        assert_eq!(out, "-- a\n-- b\nc");
    }

    #[test]
    fn dois_tracos_colados_nao_sao_comentario() {
        // no MySQL `--x` não é comentário: comenta por cima em vez de "descomentar"
        let (out, _) = toggle("--x", 0..0);
        assert_eq!(out, "-- --x");
        let (out, _) = toggle("--", 0..0);
        assert_eq!(out, "");
    }

    #[test]
    fn mantem_a_selecao_nas_mesmas_letras() {
        let text = "select a,\n b";
        let (out, sel) = toggle(text, 7..12); // "a,\n b"
        assert_eq!(out, "-- select a,\n--  b");
        assert_eq!(&out[sel.start..sel.end], "a,\n--  b");
    }

    #[test]
    fn crlf_preserva_o_retorno_de_carro() {
        let (out, _) = toggle("a\r\nb\r\n", 0..3);
        assert_eq!(out, "-- a\r\nb\r\n");
        let (out, _) = toggle("-- a\r\nb", 0..0);
        assert_eq!(out, "a\r\nb");
    }

    #[test]
    fn aceita_utf8() {
        let (out, sel) = toggle("select 'é';", 10..10); // depois do é
        assert_eq!(out, "-- select 'é';");
        assert_eq!(sel, 13..13);
    }
}
