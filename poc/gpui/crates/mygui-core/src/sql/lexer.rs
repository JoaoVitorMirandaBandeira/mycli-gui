//! Tokens do analisador: comentários, textos entre aspas, diretivas e `DELIMITER`.

/// O `\s` do JavaScript.
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

pub fn trim_js(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

pub(super) fn starts_with_ci(s: &str, i: usize, word: &str) -> bool {
    s.as_bytes().get(i..i + word.len()).is_some_and(|b| b.eq_ignore_ascii_case(word.as_bytes()))
}

pub(super) fn char_at(s: &str, i: usize) -> Option<char> {
    s.get(i..).and_then(|r| r.chars().next())
}

/// Fim de `/*` até o primeiro `*/`, ou o fim do texto.
pub(super) fn block_end(s: &str, from: usize) -> usize {
    s[from..].find("*/").map_or(s.len(), |k| from + k + 2)
}

pub(super) fn is_directive_open(s: &str, i: usize) -> bool {
    s[i..].starts_with("/*") && (s[i + 2..].starts_with('!') || starts_with_ci(s, i + 2, "m!"))
}

/// Comentário comum ou espaço: devolve o fim do token.
pub(super) fn trivia(s: &str, i: usize) -> Option<usize> {
    let b = s.as_bytes();
    let c = char_at(s, i)?;
    if c != '\n' && is_js_space(c) {
        let mut j = i;
        while let Some(c) = char_at(s, j).filter(|&c| c != '\n' && is_js_space(c)) {
            j += c.len_utf8();
        }
        return Some(j);
    }
    let line_end = |j: usize| s[j..].find('\n').map_or(s.len(), |k| j + k);
    match c {
        '\n' => Some(i + 1),
        '-' if b.get(i + 1) == Some(&b'-') && b.get(i + 2).is_none_or(|&n| n <= 0x20 || n == 0x7f) => Some(line_end(i)),
        '#' => Some(line_end(i)),
        '/' if b.get(i + 1) == Some(&b'*') && !is_directive_open(s, i) => Some(block_end(s, i + 2)),
        _ => None,
    }
}

/// Como o servidor lê a barra invertida dentro de textos e identificadores entre aspas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quotes {
    /// O padrão: `\` escapa em `'…'` e `"…"`, nunca em crases.
    Escape,
    /// `NO_BACKSLASH_ESCAPES`: `\` nunca escapa.
    NoEscape,
    /// `ANSI_QUOTES` sem `NO_BACKSLASH_ESCAPES`: `"…"` é identificador (sem escape) e `\` só
    /// escapa em `'…'`.
    Ansi,
}

impl From<bool> for Quotes {
    fn from(no_backslash_escapes: bool) -> Self {
        if no_backslash_escapes { Quotes::NoEscape } else { Quotes::Escape }
    }
}

impl Quotes {
    pub(super) const ALL: [Quotes; 3] = [Quotes::Escape, Quotes::NoEscape, Quotes::Ansi];

    fn backslash_escapes(self, q: u8) -> bool {
        match self {
            Quotes::Escape => q != b'`',
            Quotes::NoEscape => false,
            Quotes::Ansi => q == b'\'',
        }
    }
}

/// Texto entre aspas ou crases, aceitando o texto sem fechar até o fim; a barra invertida segue
/// `mode`.
pub(super) fn quoted(s: &str, i: usize, mode: Quotes) -> Option<usize> {
    quoted_closed(s, i, mode).map(|(end, _)| end)
}

/// Como [`quoted`], dizendo também se o texto fechou antes do fim.
pub(super) fn quoted_closed(s: &str, i: usize, mode: Quotes) -> Option<(usize, bool)> {
    let b = s.as_bytes();
    let q = *b.get(i)?;
    if !matches!(q, b'\'' | b'"' | b'`') {
        return None;
    }
    let mut j = i + 1;
    loop {
        match b.get(j) {
            None => return Some((j, false)),
            Some(&c) if c == q => {
                if b.get(j + 1) == Some(&q) {
                    j += 2;
                } else {
                    return Some((j + 1, true));
                }
            }
            Some(b'\\') if mode.backslash_escapes(q) => {
                if j + 1 >= b.len() {
                    return Some((j + 1, false));
                }
                j += 1 + char_at(s, j + 1).map_or(1, char::len_utf8);
            }
            Some(_) => j += char_at(s, j).map_or(1, char::len_utf8),
        }
    }
}

/// Início do corpo de um comentário executável (`/*!…*/`, `/*M!…*/`), depois da versão e dos espaços.
pub(super) fn directive_body_start(s: &str, i: usize) -> Option<usize> {
    if !is_directive_open(s, i) {
        return None;
    }
    let mut j = i + if s.as_bytes()[i + 2] == b'!' { 3 } else { 4 };
    while s.as_bytes().get(j).is_some_and(u8::is_ascii_digit) {
        j += 1;
    }
    while let Some(c) = char_at(s, j).filter(|&c| is_js_space(c)) {
        j += c.len_utf8();
    }
    Some(j)
}

/// Comentário executável (`/*!…*/`, `/*M!…*/`): devolve (fim, conteúdo). O `*/` que fecha a
/// diretiva é o primeiro fora de textos e crases, como o servidor o lê (ex.: `/*! '*/' */`).
pub(super) fn directive(s: &str, i: usize, mode: Quotes) -> Option<(usize, &str)> {
    let j = directive_body_start(s, i)?;
    let b = s.as_bytes();
    let mut k = j;
    loop {
        match b.get(k) {
            None => return Some((s.len(), &s[j..])),
            Some(b'*') if b.get(k + 1) == Some(&b'/') => return Some((k + 2, &s[j..k])),
            Some(b'\'' | b'"' | b'`') => k = quoted(s, k, mode).unwrap_or(s.len()),
            Some(_) => k += char_at(s, k).map_or(1, char::len_utf8),
        }
    }
}

pub(super) fn plain(s: &str, i: usize) -> Option<usize> {
    let mut j = i;
    while let Some(c) = char_at(s, j).filter(|&c| !is_js_space(c) && !"'\"`#;/-".contains(c)) {
        j += c.len_utf8();
    }
    (j > i).then_some(j)
}

/// Linha `DELIMITER x` começando em `i`: devolve (fim, argumento).
pub(super) fn delimiter_line(s: &str, i: usize) -> Option<(usize, &str)> {
    let b = s.as_bytes();
    let mut j = i;
    while matches!(b.get(j), Some(b' ' | b'\t')) {
        j += 1;
    }
    if !starts_with_ci(s, j, "delimiter") || !matches!(b.get(j + 9), None | Some(b' ' | b'\t' | b'\r' | b'\n')) {
        return None;
    }
    j += 9;
    while matches!(b.get(j), Some(b' ' | b'\t')) {
        j += 1;
    }
    let arg_end = s[j..].find(['\r', '\n']).map_or(s.len(), |k| j + k);
    let end = match &s[arg_end..] {
        "" => arg_end,
        r if r.starts_with("\r\n") => arg_end + 2,
        r if r.starts_with('\n') => arg_end + 1,
        _ => return None,
    };
    Some((end, &s[j..arg_end]))
}
