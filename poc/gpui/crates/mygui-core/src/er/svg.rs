//! SVG do mapa a partir do layout: cartões com título e colunas, uma linha por ligação (tracejada
//! quando é deduzida) e textos escapados para XML. Não há `foreignObject` nem tamanho zero, para o
//! `resvg` e os navegadores abrirem o arquivo igual.
use std::collections::HashSet;
use std::fmt::Write as _;

use super::layout::{CARD_HEADER_HEIGHT, CARD_ROW_HEIGHT, Card, Layout};
use super::{ErTable, Origin, Relation, column_label, ends, index, link_label};

const MARGIN: u32 = 16;
/// Tamanho mínimo do SVG, para o mapa vazio continuar visível.
const MIN_WIDTH: u32 = 160;
const MIN_HEIGHT: u32 = 80;
const INK: &str = "#1f2937";
const MUTED: &str = "#6b7280";
const HEADER_FILL: &str = "#e5e7eb";
const KEY_FILL: &str = "#2563eb";
/// Quanto a curva de um laço ou arco passa da borda do cartão (0,75 × o controle de 48 px).
const BULGE: u32 = 36;

/// Desenha o mapa. `layout.cards[i]` é o cartão de `tables[i]`; ligações com ponta fora de
/// `tables` não aparecem. Autorreferência vira um laço do lado direito do cartão, e duas tabelas
/// empilhadas na mesma faixa de x ligam-se por um arco do lado direito.
pub fn svg(tables: &[ErTable], relations: &[Relation], layout: &Layout) -> String {
    let width = layout.width.saturating_add(2 * MARGIN + BULGE).max(MIN_WIDTH);
    let height = layout.height.saturating_add(2 * MARGIN).max(MIN_HEIGHT);
    let mut out = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" role="img">"##
    );
    out.push_str(r##"<rect width="100%" height="100%" fill="#ffffff"/>"##);
    out.push_str(r#"<g font-family="sans-serif">"#);
    if tables.is_empty() {
        let _ = write!(
            out,
            r#"<text x="{}" y="{}" font-size="14" text-anchor="middle" fill="{MUTED}">Sem tabelas no mapa</text>"#,
            width / 2,
            height / 2
        );
    }

    let names = index(tables);
    // as linhas vêm antes dos cartões: ficam por baixo e só aparecem nos vãos
    for (pos, a, b) in ends(&names, relations) {
        let (Some(ca), Some(cb)) = (layout.cards.get(a), layout.cards.get(b)) else { continue };
        let r = &relations[pos];
        let (ta, tb) = (&tables[a], &tables[b]);
        let ya = row_y(ta, ca, r.from_columns.first().map_or("", String::as_str));
        let yb = row_y(tb, cb, r.to_columns.first().map_or("", String::as_str));
        let dash = match r.origin {
            Origin::Declared => "",
            Origin::Inferred(_) => r#" stroke-dasharray="6 4""#,
        };
        let origin = match r.origin {
            Origin::Declared => "FK declarada".to_string(),
            Origin::Inferred(c) => format!("deduzida, confiança {}", c.label()),
        };
        let title = escape(&format!("{} [{origin}]", link_label(r)));
        let y = ya + MARGIN;
        // a linha de destino; se for a mesma linha da origem, desce 4 px para o laço ter altura
        let y2 = (if ya == yb { ya + 4 } else { yb }) + MARGIN;
        if a == b {
            // laço do lado direito: sai da linha de origem e volta na de destino
            let x0 = ca.x + ca.width + MARGIN;
            let c = x0 + 48;
            let _ = write!(
                out,
                r#"<path d="M {x0} {y} C {c} {y}, {c} {y2}, {x0} {y2}" fill="none" stroke="{MUTED}" stroke-width="1.5"{dash}><title>{title}</title></path>"#,
            );
        } else if ca.x + ca.width <= cb.x {
            // a à esquerda de b: da borda direita de a à borda esquerda de b
            let _ = write!(
                out,
                r#"<line x1="{}" y1="{y}" x2="{}" y2="{y2}" stroke="{MUTED}" stroke-width="1.5"{dash}><title>{title}</title></line>"#,
                ca.x + ca.width + MARGIN,
                cb.x + MARGIN,
            );
        } else if cb.x + cb.width <= ca.x {
            // a à direita de b: da borda esquerda de a à borda direita de b
            let _ = write!(
                out,
                r#"<line x1="{}" y1="{y}" x2="{}" y2="{y2}" stroke="{MUTED}" stroke-width="1.5"{dash}><title>{title}</title></line>"#,
                ca.x + MARGIN,
                cb.x + cb.width + MARGIN,
            );
        } else {
            // empilhadas na mesma faixa de x: arco pela borda direita, para não cruzar os cartões
            let x0 = ca.x + ca.width + MARGIN;
            let x2 = cb.x + cb.width + MARGIN;
            let c = x0.max(x2) + 48;
            let _ = write!(
                out,
                r#"<path d="M {x0} {y} C {c} {y}, {c} {y2}, {x2} {y2}" fill="none" stroke="{MUTED}" stroke-width="1.5"{dash}><title>{title}</title></path>"#,
            );
        }
    }

    let fks: HashSet<(&str, &str)> =
        relations.iter().flat_map(|r| r.from_columns.iter().map(move |c| (r.from.as_str(), c.as_str()))).collect();
    for (t, card) in tables.iter().zip(&layout.cards) {
        let (x, y) = (card.x + MARGIN, card.y + MARGIN);
        let _ = write!(
            out,
            r##"<rect x="{x}" y="{y}" width="{}" height="{}" rx="6" fill="#ffffff" stroke="#9ca3af"/>"##,
            card.width, card.height,
        );
        let _ = write!(
            out,
            r#"<rect x="{x}" y="{y}" width="{}" height="{CARD_HEADER_HEIGHT}" rx="6" fill="{HEADER_FILL}"/>"#,
            card.width,
        );
        let _ = write!(
            out,
            r#"<text x="{}" y="{}" font-size="13" font-weight="bold" fill="{INK}">{}</text>"#,
            x + 12,
            y + 19,
            escape(&t.name),
        );
        for (i, c) in t.columns.iter().enumerate() {
            let row = CARD_HEADER_HEIGHT + CARD_ROW_HEIGHT * u32::try_from(i).unwrap_or(u32::MAX) + 14;
            let _ = write!(
                out,
                r#"<text x="{}" y="{}" font-size="12" fill="{INK}">{}</text>"#,
                x + 12,
                y + row,
                escape(&column_label(c)),
            );
            let keys: Vec<&str> = [(c.primary, "PK"), (fks.contains(&(t.name.as_str(), c.name.as_str())), "FK")]
                .iter()
                .filter(|k| k.0)
                .map(|k| k.1)
                .collect();
            if !keys.is_empty() {
                let _ = write!(
                    out,
                    r#"<text x="{}" y="{}" font-size="10" font-weight="bold" text-anchor="end" fill="{KEY_FILL}">{}</text>"#,
                    x + card.width - 12,
                    y + row,
                    keys.join(","),
                );
            }
        }
    }
    out.push_str("</g></svg>");
    out
}

/// Y da linha de uma coluna dentro do cartão; sem a coluna, a metade do título.
fn row_y(table: &ErTable, card: &Card, column: &str) -> u32 {
    match table.columns.iter().position(|c| c.name == column) {
        Some(i) => card.y + CARD_HEADER_HEIGHT + CARD_ROW_HEIGHT * u32::try_from(i).unwrap_or(u32::MAX) + 10,
        None => card.y + CARD_HEADER_HEIGHT / 2,
    }
}

/// Texto seguro para XML: escapa `& < > " '` e troca o que XML 1.0 não aceita (controle, `U+FFFE`,
/// `U+FFFF`) por `U+FFFD`.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if is_xml_char(c) => out.push(c),
            _ => out.push('\u{FFFD}'),
        }
    }
    out
}

fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::er::Confidence;
    use crate::er::fixtures::{col, link, pk, table};

    fn two_tables() -> (Vec<ErTable>, Vec<Relation>) {
        let tables = vec![
            table("clientes", vec![pk("id", "int")]),
            table("pedidos", vec![pk("id", "int"), col("cliente_id", "int")]),
        ];
        let relations = vec![
            link("pedidos", &["cliente_id"], "clientes", &["id"], Origin::Declared),
            link("pedidos", &["cliente_id"], "clientes", &["id"], Origin::Inferred(Confidence::High)),
        ];
        (tables, relations)
    }

    fn render(tables: &[ErTable], relations: &[Relation]) -> String {
        let l = super::super::layout(tables, relations);
        svg(tables, relations, &l)
    }

    #[test]
    fn mapa_vazio_tem_tamanho_visivel() {
        let out = render(&[], &[]);
        assert!(out.starts_with("<svg"), "{out}");
        assert!(out.contains(r#"width="160" height="80""#), "{out}");
        assert!(out.contains(r#"text-anchor="middle""#) && out.contains("Sem tabelas no mapa"));
    }

    #[test]
    fn tracejado_so_na_deduzida() {
        let (tables, relations) = two_tables();
        let out = render(&tables, &relations);
        assert_eq!(out.matches("<line ").count(), 2);
        assert_eq!(out.matches("stroke-dasharray").count(), 1, "{out}");
        assert!(out.contains("FK declarada"));
        assert!(out.contains("deduzida, confiança alta"));
    }

    #[test]
    fn cartoes_e_chaves_aparecem() {
        let (tables, relations) = two_tables();
        let out = render(&tables, &relations);
        assert_eq!(out.matches("<rect ").count(), 1 + 4, "fundo + 2 cartões com cabeçalho e corpo");
        assert!(out.contains(">PK</text>"), "{out}");
        // `cliente_id` aponta para fora: marcada como FK
        assert!(out.contains(">FK</text>"), "{out}");
    }

    #[test]
    fn autorreferencia_vira_laco_que_cabe_no_svg() {
        let tables = vec![table("pessoa", vec![pk("id", "int"), col("gerente_id", "int")])];
        let relations = vec![link("pessoa", &["gerente_id"], "pessoa", &["id"], Origin::Declared)];
        let l = super::super::layout(&tables, &relations);
        let out = svg(&tables, &relations, &l);
        // `id` está acima de `gerente_id`: o laço sai da linha de gerente_id e volta na de id
        let card = l.cards[0];
        let ya = card.y + CARD_HEADER_HEIGHT + CARD_ROW_HEIGHT + 10;
        let yb = card.y + CARD_HEADER_HEIGHT + 10;
        let (x0, y, y2) = (card.x + card.width + MARGIN, ya + MARGIN, yb + MARGIN);
        let c = x0 + 48;
        let path = format!(r#"<path d="M {x0} {y} C {c} {y}, {c} {y2}, {x0} {y2}""#);
        assert!(out.contains(&path), "{out}");
        let svg_width = l.width + 2 * MARGIN + BULGE;
        assert!(out.contains(&format!(r#"width="{svg_width}""#)), "{out}");
        assert!(x0 + BULGE <= svg_width, "o laço passa da borda");
        assert!(!out.contains("<line "));
    }

    #[test]
    fn empilhadas_na_mesma_coluna_ligam_por_arco() {
        // triângulo: `a` é a raiz e `b`, `c` ficam na mesma coluna, então a ligação entre elas é um arco
        let tables = vec![
            table("a", vec![pk("id", "int"), col("b_id", "int"), col("c_id", "int")]),
            table("b", vec![pk("id", "int"), col("c_id", "int")]),
            table("c", vec![pk("id", "int")]),
        ];
        let relations = vec![
            link("a", &["b_id"], "b", &["id"], Origin::Declared),
            link("a", &["c_id"], "c", &["id"], Origin::Declared),
            link("b", &["c_id"], "c", &["id"], Origin::Inferred(Confidence::Medium)),
        ];
        let out = render(&tables, &relations);
        assert_eq!(out.matches("<line ").count(), 2, "{out}");
        assert_eq!(out.matches("<path d=").count(), 1, "{out}");
        assert!(out.contains("stroke-dasharray"), "{out}");
    }

    #[test]
    fn nomes_sao_escapados_para_xml() {
        let tables = vec![table("a<&>\"'", vec![pk("x&y", "int")])];
        let out = render(&tables, &[]);
        assert!(out.contains("a&lt;&amp;&gt;&quot;&apos;"), "{out}");
        assert!(out.contains("x&amp;y"), "{out}");
        assert!(!out.contains("a<&>"), "{out}");
        assert!(!out.contains("<&"), "{out}");
    }

    #[test]
    fn controle_invalido_vira_substituto() {
        let tables = vec![table("a\u{1}b", vec![])];
        let out = render(&tables, &[]);
        assert!(out.contains("a\u{FFFD}b"), "{out}");
        assert!(!out.contains('\u{1}'));
    }

    #[test]
    fn unicode_crase_e_espaco_passam_intactos() {
        let tables = vec![table("ação `x` y", vec![col("coluna ç", "varchar(10)")])];
        let out = render(&tables, &[]);
        assert!(out.contains("ação `x` y"), "{out}");
        assert!(out.contains("coluna ç  varchar"), "{out}");
    }

    #[test]
    fn ligacao_com_ponta_fora_do_mapa_nao_desenha() {
        let (tables, mut relations) = two_tables();
        relations.push(link("pedidos", &["cliente_id"], "fantasma", &["id"], Origin::Declared));
        let out = render(&tables, &relations);
        assert_eq!(out.matches("<line ").count(), 2);
        assert!(!out.contains("fantasma"));
    }
}
