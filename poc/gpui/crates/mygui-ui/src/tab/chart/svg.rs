use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use resvg::{tiny_skia, usvg};

use super::data::{Kind, Point};

pub(super) const WIDTH: f32 = 900.;
pub(super) const HEIGHT: f32 = 460.;
const INK: &str = "#223047";
const MUTED: &str = "#4d6178";
const ACCENT: &str = "#1d66a7";
const COLORS: [&str; 12] = [
    "#1d66a7", "#c05321", "#17816f", "#893c9d", "#8a6b00", "#c23b64", "#517840", "#4958ba", "#966044", "#007e98",
    "#594663", "#a34e00",
];

pub(super) fn document(kind: Kind, points: &[Point], x: &str, y: &str, partial: bool) -> String {
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}" role="img">
<title>{}</title><rect width="100%" height="100%" fill="#ffffff"/>
<g font-family="sans-serif" text-rendering="geometricPrecision">"##,
        escape(&short(&format!("{y} por {x}"), 150))
    );
    text(&mut svg, (26., 32.), "start", 19, INK, &format!("{y} por {x}"), 83);
    if partial {
        text(&mut svg, (874., 441.), "end", 12, MUTED, "Resultado parcial", 30);
    }
    if kind == Kind::Pie {
        pie(&mut svg, points);
    } else {
        cartesian(&mut svg, kind, points);
    }
    svg.push_str("</g></svg>\n");
    svg
}

fn cartesian(svg: &mut String, kind: Kind, points: &[Point]) {
    const LEFT: f64 = 92.;
    const RIGHT: f64 = 864.;
    const TOP: f64 = 58.;
    const BOTTOM: f64 = 368.;
    let min = points.iter().map(|p| p.value).fold(0., f64::min);
    let max = points.iter().map(|p| p.value).fold(0., f64::max);
    // Normalizar antes de subtrair preserva escalas que atravessam zero com números muito grandes.
    let scale = min.abs().max(max.abs());
    let scale = if scale == 0. { 1. } else { scale };
    let (low, high) = if min == max { (0., 1.) } else { (min / scale, max / scale) };
    let y = |value: f64| BOTTOM - (BOTTOM - TOP) * (value / scale - low) / (high - low);
    for i in 0..=4 {
        let ratio = f64::from(i) / 4.;
        let py = BOTTOM - ratio * (BOTTOM - TOP);
        let value = (low * (1. - ratio) + high * ratio) * scale;
        let label = number(value);
        text(svg, (LEFT - 9., py + 4.), "end", 12, MUTED, &label, 15);
        _ = write!(svg, r##"<path d="M{LEFT},{py} H{RIGHT}" stroke="#d8e2ed"/>"##);
    }
    let zero = y(0.);
    _ = write!(svg, r##"<path d="M{LEFT},{TOP} V{BOTTOM} M{LEFT},{zero} H{RIGHT}" stroke="#8c9caf"/>"##);
    let slot = (RIGHT - LEFT) / points.len() as f64;
    let first = points.first().and_then(|p| p.time).unwrap_or_default();
    let last = points.last().and_then(|p| p.time).unwrap_or_default();
    let temporal = kind == Kind::Line && last > first && points.iter().all(|p| p.time.is_some());
    let x = |i: usize, point: &Point| {
        if temporal {
            LEFT + 8. + (RIGHT - LEFT - 16.) * (point.time.unwrap_or(first) - first) / (last - first)
        } else {
            LEFT + (i as f64 + 0.5) * slot
        }
    };
    let mut line = String::new();
    let mut previous_label_x = f64::NEG_INFINITY;
    for (i, point) in points.iter().enumerate() {
        let (px, py) = (x(i, point), y(point.value));
        let tip = escape(&format!("{} · {}", short(&point.label, 100), number(point.value)));
        if kind == Kind::Bars {
            let w = (slot * 0.72).clamp(0.5, 44.);
            let top = py.min(zero);
            let h = (py - zero).abs().max(1.);
            _ = write!(
                svg,
                r#"<rect x="{:.2}" y="{top:.2}" width="{w:.2}" height="{h:.2}" fill="{ACCENT}"><title>{tip}</title></rect>"#,
                px - w / 2.
            );
        } else {
            _ = write!(line, "{}{px:.2},{py:.2} ", if i == 0 { "M" } else { "L" });
            let radius = if points.len() > 150 { 1.5 } else { 3. };
            _ = write!(
                svg,
                r#"<circle cx="{px:.2}" cy="{py:.2}" r="{radius}" fill="{ACCENT}"><title>{tip}</title></circle>"#
            );
        }
        let last_x = x(points.len() - 1, &points[points.len() - 1]);
        if (px - previous_label_x >= 110. && last_x - px >= 110.)
            || i == 0
            || i + 1 == points.len() && px - previous_label_x >= 75.
        {
            text(svg, (px, BOTTOM + 24.), "middle", 11, MUTED, &point.label, 16);
            previous_label_x = px;
        }
    }
    if !line.is_empty() {
        _ = write!(svg, r#"<path d="{line}" fill="none" stroke="{ACCENT}" stroke-width="2"/>"#);
    }
}

fn pie(svg: &mut String, points: &[Point]) {
    const CX: f64 = 266.;
    const CY: f64 = 237.;
    const R: f64 = 158.;
    let scale = points.iter().map(|p| p.value).fold(0., f64::max);
    let total = points.iter().map(|p| p.value / scale).sum::<f64>();
    let polar = |angle: f64| (CX + R * angle.cos(), CY + R * angle.sin());
    let mut angle = -std::f64::consts::FRAC_PI_2;
    for (i, point) in points.iter().enumerate() {
        let color = COLORS[i];
        let part = (point.value / scale) / total;
        let tip = escape(&format!("{} · {}", short(&point.label, 100), number(point.value)));
        if part >= 1. {
            _ = write!(svg, r#"<circle cx="{CX}" cy="{CY}" r="{R}" fill="{color}"><title>{tip}</title></circle>"#);
        } else if part > 0. {
            let (x1, y1) = polar(angle);
            angle += part * std::f64::consts::TAU;
            let (x2, y2) = polar(angle);
            let large = u8::from(part > 0.5);
            _ = write!(
                svg,
                r#"<path d="M{CX},{CY} L{x1:.5},{y1:.5} A{R},{R} 0 {large},1 {x2:.5},{y2:.5} Z" fill="{color}"><title>{tip}</title></path>"#
            );
        }
        let y = 78. + i as f64 * 29.;
        _ = write!(svg, r#"<rect x="470" y="{}" width="12" height="12" rx="2" fill="{color}"/>"#, y - 10.);
        let label = short(&point.label, 28);
        let value = format!("{} ({:.1}%)", number(point.value), part * 100.);
        text(svg, (492., y), "start", 13, INK, &format!("{label} · {value}"), 58);
    }
}

fn number(value: f64) -> String {
    if value != 0. && !(0.01..1_000_000.).contains(&value.abs()) {
        format!("{value:.2e}")
    } else {
        format!("{value:.2}").trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn text(svg: &mut String, (x, y): (f64, f64), anchor: &str, size: usize, color: &str, value: &str, limit: usize) {
    let visible = escape(&short(value, limit));
    _ = write!(
        svg,
        r#"<text x="{x:.2}" y="{y:.2}" text-anchor="{anchor}" font-size="{size}" fill="{color}">{visible}</text>"#
    );
}

fn short(value: &str, limit: usize) -> String {
    let mut chars = value.chars().map(|c| if c.is_whitespace() { ' ' } else { c });
    let mut label: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

fn escape(text: &str) -> String {
    let mut escaped = String::new();
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\r' | '\n' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}' => {
                escaped.push(c)
            }
            _ => escaped.push('\u{fffd}'),
        }
    }
    escaped
}

pub(super) fn png(svg: &str) -> Result<Vec<u8>, String> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let fonts = FONTS.get_or_init(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        let sans = ["DejaVu Sans", "Arial", "Liberation Sans", "Noto Sans", "Helvetica"]
            .into_iter()
            .find(|&family| {
                fonts
                    .query(&usvg::fontdb::Query {
                        families: &[usvg::fontdb::Family::Name(family)],
                        ..Default::default()
                    })
                    .is_some()
            })
            .map(str::to_string)
            .or_else(|| fonts.faces().next()?.families.first().map(|(name, _)| name.clone()));
        if let Some(sans) = sans {
            fonts.set_sans_serif_family(sans);
        }
        Arc::new(fonts)
    });
    let options = usvg::Options { fontdb: fonts.clone(), ..Default::default() };
    let tree = usvg::Tree::from_str(svg, &options).map_err(|e| e.to_string())?;
    let mut pixels = tiny_skia::Pixmap::new(WIDTH as u32 * 2, HEIGHT as u32 * 2)
        .ok_or("Não foi possível alocar a imagem do gráfico.")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(2., 2.), &mut pixels.as_mut());
    pixels.encode_png().map_err(|e| e.to_string())
}
