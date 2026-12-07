//! Regras para detecção, formatação e resumo de células longas ou JSON.
use crate::num::{pt_br_text, to_fixed};

/// Limite acima do qual evitamos formatar/destacar automaticamente (512 KB).
pub const PRETTY_LIMIT: usize = 512 * 1024;
/// Limiar para mostrar o botão discreto de inspeção no hover da célula.
pub const LONG_THRESHOLD: usize = 80;
/// Máximo de bytes de uma célula que a grade desenha (#25): `TEXT`/`JSON`/`BLOB` grandes não
/// são copiados inteiros a cada quadro; o valor completo fica no painel do registro e no inspetor.
pub const GRID_PREVIEW_BYTES: usize = 2048;

pub fn looks_like_json(text: &str) -> bool {
    let t = text.trim();
    (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']'))
}

pub fn is_long_or_json(text: &str) -> bool {
    // mais de LONG_THRESHOLD caracteres: basta achar o de número LONG_THRESHOLD, sem contar tudo
    text.contains('\n') || text.chars().nth(LONG_THRESHOLD).is_some() || looks_like_json(text)
}

/// Texto da célula na grade: no máximo [`GRID_PREVIEW_BYTES`] (sem partir caractere), com
/// quebra de linha como `⏎` e `…` no fim quando o valor foi cortado.
pub fn grid_preview(text: &str) -> String {
    let (head, cut) = if text.len() > GRID_PREVIEW_BYTES {
        let mut end = GRID_PREVIEW_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        (&text[..end], true)
    } else {
        (text, false)
    };
    let mut out = head.replace('\n', "⏎");
    if cut {
        out.push('…');
    }
    out
}

pub fn pretty_json(text: &str) -> Option<String> {
    if !looks_like_json(text) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    serde_json::to_string_pretty(&value).ok()
}

pub fn minify_json(text: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    serde_json::to_string(&value).map_err(|e| e.to_string())
}

pub fn validate_json(text: &str) -> Result<(), String> {
    serde_json::from_str::<serde_json::Value>(text).map(|_| ()).map_err(|e| e.to_string())
}

pub fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    // o arredondamento que sobe para 1024,0 KB vira MB (1048575 bytes é 1,0 MB)
    let kb = to_fixed(bytes as f64 / 1024.0, 1);
    if kb.parse::<f64>().is_ok_and(|v| v < 1024.0) {
        return format!("{} KB", one_decimal(&kb));
    }
    format!("{} MB", one_decimal(&to_fixed(bytes as f64 / (1024.0 * 1024.0), 1)))
}

/// `1.0` → `1,0`, sempre com uma casa (o `pt_br_text` cortaria o zero).
fn one_decimal(text: &str) -> String {
    let (int, frac) = text.split_once('.').unwrap_or((text, "0"));
    format!("{},{frac}", pt_br_text(int))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detecta_e_formata_json() {
        assert!(looks_like_json(r#" {"a":1} "#));
        assert!(looks_like_json("[1, 2, 3]"));
        assert!(!looks_like_json("texto comum"));
        assert!(!looks_like_json("{incompleto"));

        let pretty = pretty_json(r#"{"b":1,"a":[true,null]}"#).expect("json válido");
        assert!(pretty.contains('\n'));
        assert_eq!(minify_json(&pretty).expect("minifica"), r#"{"b":1,"a":[true,null]}"#);
        assert!(validate_json(&pretty).is_ok());
    }

    #[test]
    fn recusa_json_invalido() {
        assert!(pretty_json("{a: 1}").is_none());
        assert!(validate_json("{a: 1}").is_err());
        assert!(minify_json("[1,").is_err());
    }

    #[test]
    fn identifica_texto_longo_ou_multilinha() {
        assert!(!is_long_or_json("curto"));
        assert!(is_long_or_json("linha 1\nlinha 2"));
        assert!(is_long_or_json(&"x".repeat(LONG_THRESHOLD + 1)));
        assert!(is_long_or_json(r#"{"k":1}"#));
    }

    #[test]
    fn formata_tamanho_em_pt_br() {
        assert_eq!(format_bytes(42), "42 B");
        assert_eq!(format_bytes(14_540), "14,2 KB");
        assert_eq!(format_bytes(1_887_437), "1,8 MB");
        assert_eq!(format_bytes(1_048_575), "1,0 MB");
        assert_eq!(format_bytes(1024), "1,0 KB");
    }

    #[test]
    fn previa_da_grade_corta_celulas_grandes() {
        assert_eq!(grid_preview("a\nb"), "a⏎b");
        let exact = "x".repeat(GRID_PREVIEW_BYTES);
        assert_eq!(grid_preview(&exact), exact);
        let big = "y".repeat(5 * 1024 * 1024);
        let shown = grid_preview(&big);
        assert_eq!(shown.len(), GRID_PREVIEW_BYTES + '…'.len_utf8());
        assert!(shown.ends_with('…'));
        // não parte caractere de vários bytes no limite
        let multi = format!("a{}", "é".repeat(GRID_PREVIEW_BYTES));
        let shown = grid_preview(&multi);
        assert!(shown.ends_with('…'));
        assert!(shown.len() <= GRID_PREVIEW_BYTES + '…'.len_utf8());
    }

    #[test]
    fn texto_longo_sem_contar_tudo() {
        assert!(!is_long_or_json(&"x".repeat(LONG_THRESHOLD)));
        assert!(is_long_or_json(&"é".repeat(LONG_THRESHOLD + 1)));
    }
}
