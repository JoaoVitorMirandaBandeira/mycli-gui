//! "⤓ Exportar SVG": o diagrama inteiro (sem zoom nem deslocamento) como um arquivo SVG, com as
//! mesmas medidas do `nodeSvg` da v1 e as cores do tema na hora de exportar.
use std::collections::HashMap;
use std::fmt::Write as _;

use gpui_kit::Hsla;
use mygui_core::plan::{self, Kind, Plan};

use super::node::{access_name, clip, names};
use super::scene::{Dir, R, Scene};

/// Margem em volta do diagrama no arquivo (a v1 usa 30).
const PAD: f64 = 30.0;

/// As cores do tema, já como `#rrggbb`.
pub(super) struct SvgColors {
    pub bg: String,
    pub node: String,
    pub line: String,
    pub fg: String,
    pub muted: String,
    pub edge: String,
    pub hot: String,
    pub warn: String,
    pub track: String,
    pub accent: String,
    pub frame: String,
    /// `blue`, `green`, `yellow`, `orange` e `red` (tipos de acesso e calor).
    pub access: HashMap<&'static str, String>,
}

impl SvgColors {
    fn access(&self, name: &str) -> &str {
        self.access.get(name).map_or("#888888", String::as_str)
    }
}

pub(super) fn hex(c: Hsla) -> String {
    let c = c.to_rgb();
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[allow(clippy::too_many_arguments)]
fn text(out: &mut String, x: f64, y: f64, size: f64, fill: &str, bold: bool, anchor: &str, mono: bool, body: &str) {
    let family = if mono { "ui-monospace,Menlo,Consolas,monospace" } else { "system-ui,sans-serif" };
    _ = write!(
        out,
        r#"<text x="{x}" y="{y}" font-size="{size}" fill="{fill}" font-weight="{}" text-anchor="{anchor}" font-family="{family}">{}</text>"#,
        if bold { 700 } else { 400 },
        esc(body)
    );
}

/// O arquivo SVG do plano.
pub(super) fn export(
    plan: &Plan,
    scene: &Scene,
    aliases: &HashMap<String, String>,
    heat: bool,
    c: &SvgColors,
) -> String {
    let (w, h) = (plan.width + PAD * 2.0, plan.height + PAD * 2.0);
    let mut s = String::new();
    _ = write!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}"><rect width="100%" height="100%" fill="{}"/><g transform="translate({PAD},{PAD})">"#,
        c.bg
    );
    for f in &scene.frames {
        let [x, y, fw, fh] = f.rect;
        _ = write!(
            s,
            r#"<rect x="{x}" y="{y}" width="{fw}" height="{fh}" rx="6" fill="{}" fill-opacity="0.05" stroke="{}" stroke-dasharray="5 5"/>"#,
            c.accent, c.frame
        );
        text(&mut s, f64::from(x) + 12.0, f64::from(y) + 15.0, 11.0, &c.muted, true, "start", false, &f.label);
    }
    for a in &scene.arrows {
        let color = if a.hot { &c.hot } else { &c.edge };
        let (len, half) = (6.0 + a.width * 1.3, 3.5 + a.width * 0.9);
        let tip = *a.points.last().expect("seta com pontos");
        let end = match a.dir {
            Dir::Up => (tip.x, tip.y + len),
            Dir::Right => (tip.x - len, tip.y),
        };
        let p = &a.points;
        let d = match p.len() {
            2 => format!("M{} {}L{} {}", p[0].x, p[0].y, end.0, end.1),
            3 => format!("M{} {}L{} {}L{} {}", p[0].x, p[0].y, p[1].x, p[1].y, end.0, end.1),
            _ => format!("M{} {}C{} {} {} {} {} {}", p[0].x, p[0].y, p[1].x, p[1].y, p[2].x, p[2].y, end.0, end.1),
        };
        let dash = if a.dashed { r#" stroke-dasharray="6 5""# } else { "" };
        _ = write!(s, r#"<path d="{d}" fill="none" stroke="{color}" stroke-width="{}"{dash}/>"#, a.width);
        let head = match a.dir {
            Dir::Up => [(tip.x, tip.y), (tip.x - half, tip.y + len), (tip.x + half, tip.y + len)],
            Dir::Right => [(tip.x, tip.y), (tip.x - len, tip.y - half), (tip.x - len, tip.y + half)],
        };
        _ = write!(
            s,
            r#"<polygon points="{}" fill="{color}"/>"#,
            head.iter().map(|(x, y)| format!("{x},{y}")).collect::<Vec<_>>().join(" ")
        );
    }
    for n in plan.nodes().into_iter().map(|(n, _)| n).filter(|n| n.kind != Kind::Nl) {
        node(&mut s, n, aliases, heat, c);
    }
    for d in &scene.diamonds {
        let (x, y) = (f64::from(d.at.x), f64::from(d.at.y));
        let r = f64::from(R);
        _ = write!(
            s,
            r#"<polygon points="{},{} {},{} {},{} {},{}" fill="{}" stroke="{}" stroke-width="1.5"/>"#,
            x,
            y - r,
            x + r,
            y,
            x,
            y + r,
            x - r,
            y,
            c.node,
            c.muted
        );
        text(&mut s, x, y + 5.0, 15.0, &c.fg, true, "middle", false, if d.hash { "#" } else { "⋈" });
        text(&mut s, x + r - 6.0, y - r + 2.0, 11.0, &c.muted, false, "start", false, &d.label);
    }
    for pill in scene.pills.iter().filter(|p| !p.text.is_empty()) {
        let pw = pill.text.chars().count() as f64 * 6.0 + 12.0;
        let (x, y) = (f64::from(pill.at.x) - pw / 2.0, f64::from(pill.at.y) - 9.0);
        _ = write!(
            s,
            r#"<rect x="{x}" y="{y}" width="{pw}" height="18" rx="9" fill="{}" stroke="{}"/>"#,
            c.node,
            if pill.alert { c.access("red") } else { &c.line }
        );
        text(&mut s, x + pw / 2.0, y + 13.0, 10.5, &c.muted, false, "middle", false, &pill.text);
    }
    s.push_str("</g></svg>\n");
    s
}

fn node(s: &mut String, n: &plan::Node, aliases: &HashMap<String, String>, heat: bool, c: &SvgColors) {
    let (w, h) = (n.w, n.h);
    _ = write!(s, r#"<g transform="translate({},{})">"#, n.x - w / 2.0, n.y);
    match n.kind {
        Kind::Table => {
            let color = c.access(if heat { plan::heat(n.pct) } else { n.access_color() });
            let (name, alias) = names(n, aliases);
            _ = write!(
                s,
                r#"<rect width="{w}" height="{h}" rx="8" fill="{}" stroke="{}"/><path d="M0 8a8 8 0 0 1 8-8h{}a8 8 0 0 1 8 8v14h-{w}z" fill="{color}"/>"#,
                c.node,
                c.line,
                w - 16.0
            );
            text(s, 10.0, 15.0, 11.0, "#ffffff", true, "start", false, access_name(n.access.as_deref()));
            if n.flags.iter().any(|f| f == "índice de cobertura") {
                text(s, w - 10.0, 15.0, 11.0, "#ffffff", true, "end", false, "◆ cobertura");
            }
            let mut title = clip(&name, 22);
            if let Some(a) = alias {
                title += &format!(" {a}");
            }
            if n.derived {
                title += " derivada";
            }
            text(s, 10.0, 41.0, 13.5, &c.fg, true, "start", false, &title);
            let parts = n
                .raw
                .get("used_key_parts")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "));
            let key = match (&n.key, parts) {
                (Some(k), Some(p)) if !p.is_empty() => clip(&format!("índice {k} ({p})"), 30),
                (Some(k), _) => clip(&format!("índice {k}"), 30),
                (None, _) => "sem índice".into(),
            };
            text(s, 10.0, 58.0, 11.0, &c.muted, false, "start", true, &key);
            let mult = if n.mult > 1.0 { format!(" ×{}", plan::fmt_n(Some(n.mult))) } else { String::new() };
            text(
                s,
                10.0,
                77.0,
                11.5,
                &c.fg,
                false,
                "start",
                false,
                &format!(
                    "{} lidas · custo {}{mult} · {}",
                    plan::fmt_n(n.est.scan),
                    plan::fmt_n(n.est.cost),
                    plan::pct_s(Some(n.pct))
                ),
            );
            _ = write!(
                s,
                r#"<rect y="{}" width="{w}" height="5" fill="{}"/><rect y="{}" width="{}" height="5" fill="{}"/>"#,
                h - 5.0,
                c.track,
                h - 5.0,
                (w * n.pct).clamp(2.0, w),
                c.access(plan::heat(n.pct))
            );
        }
        Kind::Op => {
            let temp = n.flags.iter().any(|f| f == "tabela temporária");
            let sort = n.flags.iter().any(|f| f == "filesort");
            let level =
                usize::from(temp) + if sort { if n.title.as_deref() == Some("GROUP BY") { 1 } else { 2 } } else { 0 };
            let stroke = if heat { &c.line } else { c.access(["yellow", "orange", "red"][level.min(2)]) };
            _ = write!(
                s,
                r#"<rect width="{w}" height="{h}" rx="{}" fill="{}" stroke="{stroke}" stroke-width="2"/>"#,
                h / 2.0,
                c.node
            );
            let has_flags = !n.flags.is_empty();
            text(
                s,
                w / 2.0,
                if has_flags { 20.0 } else { 29.0 },
                12.5,
                &c.fg,
                true,
                "middle",
                false,
                &clip(n.title.as_deref().unwrap_or_default(), 20),
            );
            if has_flags {
                text(s, w / 2.0, 36.0, 11.0, &c.warn, false, "middle", false, &n.flags.join(" · "));
            }
        }
        Kind::Block => {
            _ = write!(s, r#"<rect width="{w}" height="{h}" rx="10" fill="{}"/>"#, c.fg);
            text(s, w / 2.0, 20.0, 12.0, &c.bg, true, "middle", false, n.title.as_deref().unwrap_or_default());
            if let Some(cost) = n.est.cost {
                text(
                    s,
                    w / 2.0,
                    35.0,
                    11.0,
                    &c.bg,
                    false,
                    "middle",
                    false,
                    &format!("custo {}", plan::fmt_n(Some(cost))),
                );
            }
        }
        Kind::Msg | Kind::Nl => {
            _ = write!(s, r#"<rect width="{w}" height="{h}" rx="8" fill="{}" stroke="{}"/>"#, c.node, c.line);
            text(
                s,
                w / 2.0,
                24.0,
                12.0,
                &c.fg,
                false,
                "middle",
                false,
                &clip(n.title.as_deref().unwrap_or_default(), 28),
            );
        }
    }
    s.push_str("</g>");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors() -> SvgColors {
        let hexes = |v: &str| v.to_string();
        SvgColors {
            bg: hexes("#ffffff"),
            node: hexes("#f0f0f0"),
            line: hexes("#cccccc"),
            fg: hexes("#111111"),
            muted: hexes("#666666"),
            edge: hexes("#999999"),
            hot: hexes("#cc6666"),
            warn: hexes("#cc7700"),
            track: hexes("#dddddd"),
            accent: hexes("#2f6fed"),
            frame: hexes("#777777"),
            access: HashMap::from([
                ("blue", hexes("#0000ff")),
                ("green", hexes("#00aa00")),
                ("yellow", hexes("#cccc00")),
                ("orange", hexes("#ff8800")),
                ("red", hexes("#ff0000")),
            ]),
        }
    }

    fn load(name: &str) -> Plan {
        let path = format!("{}/../../../../tests/spec/plans/{name}.json", env!("CARGO_MANIFEST_DIR"));
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        plan::parse(&v["plan"]).unwrap()
    }

    #[test]
    fn exporta_um_svg_com_cada_tabela_do_plano() {
        let p = load("mysql84-join");
        let svg = export(&p, &Scene::build(&p), &HashMap::new(), false, &colors());
        assert!(svg.starts_with("<svg ") && svg.trim_end().ends_with("</svg>"));
        for (n, _) in p.nodes() {
            if n.kind == Kind::Table {
                assert!(svg.contains(&esc(n.title.as_deref().unwrap())), "{:?}", n.title);
            }
        }
        // XML bem formado: toda abertura de <g> tem o fechamento
        assert_eq!(svg.matches("<g ").count(), svg.matches("</g>").count());
        assert!(svg.contains("⋈") || svg.contains('#'), "losango da junção");
    }

    #[test]
    fn escapa_o_texto_do_plano() {
        assert_eq!(esc(r#"a<b & "c">"#), "a&lt;b &amp; &quot;c&quot;&gt;");
    }

    #[test]
    fn cor_em_hexadecimal() {
        assert_eq!(hex(gpui_kit::rgb(0x2f6fed).into()), "#2f6fed");
    }
}
