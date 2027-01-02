//! Bar, line and pie charts drawn straight onto an `image` buffer and saved
//! as PNG. No rasteriser or font crate is in the build, so shapes are filled
//! by hand and the labels use a small built-in 5x7 capital-letter font; the
//! exact figures also go in the caption sent with the picture.

use image::{ImageFormat, Rgb, RgbImage};
use std::io::Cursor;

pub const DEFAULT_W: u32 = 800;
pub const DEFAULT_H: u32 = 500;
pub const MAX_LABELS: usize = 60;
pub const MAX_SERIES: usize = 8;

pub const BACKGROUND: [u8; 3] = [255, 255, 255];
const INK: [u8; 3] = [51, 51, 51];
const GRID: [u8; 3] = [229, 229, 229];
const AXIS: [u8; 3] = [153, 153, 153];

/// One colour per series, in order (Tableau 10).
pub const PALETTE: [[u8; 3]; 8] = [
    [31, 119, 180],
    [255, 127, 14],
    [44, 160, 44],
    [214, 39, 40],
    [148, 103, 189],
    [140, 86, 75],
    [227, 119, 194],
    [23, 190, 207],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartKind {
    Bar,
    Line,
    Pie,
}

impl ChartKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "bar" | "bars" | "column" | "columns" | "histogram" => Some(ChartKind::Bar),
            "line" | "lines" | "trend" => Some(ChartKind::Line),
            "pie" | "donut" | "doughnut" => Some(ChartKind::Pie),
            _ => None,
        }
    }
    pub fn word(self) -> &'static str {
        match self {
            ChartKind::Bar => "bar",
            ChartKind::Line => "line",
            ChartKind::Pie => "pie",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    pub name: String,
    pub values: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartSpec {
    pub title: String,
    pub labels: Vec<String>,
    pub series: Vec<Series>,
    pub kind: ChartKind,
}

impl ChartSpec {
    /// Checks the shape: labels, at least one series, one value per label.
    pub fn check(&self) -> Result<(), String> {
        if self.labels.is_empty() {
            return Err("a chart needs at least one label".to_string());
        }
        if self.labels.len() > MAX_LABELS {
            return Err(format!("too many labels (max {MAX_LABELS})"));
        }
        if self.series.is_empty() {
            return Err("a chart needs at least one series of values".to_string());
        }
        if self.series.len() > MAX_SERIES {
            return Err(format!("too many series (max {MAX_SERIES})"));
        }
        for s in &self.series {
            if s.values.len() != self.labels.len() {
                return Err(format!(
                    "series \"{}\" has {} values for {} labels",
                    s.name,
                    s.values.len(),
                    self.labels.len()
                ));
            }
            if s.values.iter().any(|v| !v.is_finite()) {
                return Err(format!("series \"{}\" has a value that is not a number", s.name));
            }
        }
        if self.kind == ChartKind::Pie && self.series[0].values.iter().any(|v| *v < 0.0) {
            return Err("a pie chart can't show a negative value".to_string());
        }
        if self.kind == ChartKind::Pie && self.series[0].values.iter().sum::<f64>() <= 0.0 {
            return Err("a pie chart needs some value above zero".to_string());
        }
        Ok(())
    }

    /// The figures in words, for the caption: the picture's own letters are
    /// small capitals, so the exact numbers are said here too.
    pub fn caption(&self) -> String {
        let mut out = if self.title.trim().is_empty() {
            format!("{} chart", self.kind.word())
        } else {
            format!("{} ({} chart)", self.title.trim(), self.kind.word())
        };
        let shown =
            if self.kind == ChartKind::Pie { &self.series[..1.min(self.series.len())] } else { &self.series[..] };
        for s in shown {
            let items: Vec<String> =
                self.labels.iter().zip(&s.values).map(|(l, v)| format!("{l}: {}", fmt_num(*v))).collect();
            if shown.len() > 1 || !s.name.trim().is_empty() {
                out.push_str(&format!("\n{}: {}", s.name.trim(), items.join(", ")));
            } else {
                out.push_str(&format!("\n{}", items.join(", ")));
            }
        }
        out
    }
}

pub fn fmt_num(x: f64) -> String {
    let r = (x * 100.0).round() / 100.0;
    if (r - r.trunc()).abs() < 1e-9 {
        format!("{}", r as i64)
    } else {
        format!("{r:.2}").trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

// ---------------- geometry ----------------

const LEFT: u32 = 80;
const RIGHT: u32 = 24;
const TOP: u32 = 56;
const BOTTOM: u32 = 84;

/// The plot area inside the margins: (x0, y0, x1, y1), x1/y1 exclusive.
pub fn plot_area(w: u32, h: u32) -> (u32, u32, u32, u32) {
    (LEFT, TOP, w.saturating_sub(RIGHT).max(LEFT + 10), h.saturating_sub(BOTTOM).max(TOP + 10))
}

/// The value range the axis covers, always including zero, with a round top.
pub fn value_range(spec: &ChartSpec) -> (f64, f64) {
    let all = spec.series.iter().flat_map(|s| s.values.iter().copied());
    let (mut lo, mut hi) = all.fold((0.0f64, 0.0f64), |(lo, hi), v| (lo.min(v), hi.max(v)));
    if hi <= lo {
        hi = lo + 1.0;
    }
    hi = nice_up(hi);
    if lo < 0.0 {
        lo = -nice_up(-lo);
    }
    (lo, hi)
}

fn nice_up(x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let mag = 10f64.powf(x.log10().floor());
    for step in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if step * mag >= x {
            return step * mag;
        }
    }
    10.0 * mag
}

fn y_of(v: f64, range: (f64, f64), area: (u32, u32, u32, u32)) -> i64 {
    let (_, y0, _, y1) = area;
    let frac = (v - range.0) / (range.1 - range.0);
    (y1 as f64 - 1.0 - frac * (y1 - y0 - 1) as f64).round() as i64
}

/// Where one bar is drawn: (x0, y0, x1, y1), x1/y1 exclusive.
pub fn bar_rect(spec: &ChartSpec, w: u32, h: u32, label: usize, series: usize) -> (u32, u32, u32, u32) {
    let area = plot_area(w, h);
    let (x0, _, x1, _) = area;
    let n = spec.labels.len().max(1) as f64;
    let group = (x1 - x0) as f64 / n;
    let inner = group * 0.8;
    let k = spec.series.len().max(1) as f64;
    let bw = (inner / k).max(1.0);
    let left = x0 as f64 + group * label as f64 + group * 0.1 + bw * series as f64;
    let range = value_range(spec);
    let v = spec.series.get(series).and_then(|s| s.values.get(label)).copied().unwrap_or(0.0);
    let base = y_of(0.0, range, area);
    let top = y_of(v, range, area);
    let (ya, yb) = if top <= base { (top, base) } else { (base, top) };
    let right = (left + bw).floor().max(left.floor() + 1.0);
    (left.floor() as u32, ya.max(0) as u32, right as u32, (yb.max(ya + 1)) as u32)
}

// ---------------- drawing ----------------

struct Canvas {
    img: RgbImage,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self { img: RgbImage::from_pixel(w, h, Rgb(BACKGROUND)) }
    }
    fn put(&mut self, x: i64, y: i64, c: [u8; 3]) {
        if x >= 0 && y >= 0 && (x as u32) < self.img.width() && (y as u32) < self.img.height() {
            self.img.put_pixel(x as u32, y as u32, Rgb(c));
        }
    }
    fn rect(&mut self, x0: i64, y0: i64, x1: i64, y1: i64, c: [u8; 3]) {
        for y in y0..y1 {
            for x in x0..x1 {
                self.put(x, y, c);
            }
        }
    }
    fn dot(&mut self, cx: i64, cy: i64, r: i64, c: [u8; 3]) {
        for y in -r..=r {
            for x in -r..=r {
                if x * x + y * y <= r * r {
                    self.put(cx + x, cy + y, c);
                }
            }
        }
    }
    fn line(&mut self, (x0, y0): (i64, i64), (x1, y1): (i64, i64), thick: i64, c: [u8; 3]) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        for i in 0..=steps {
            let x = x0 + (x1 - x0) * i / steps;
            let y = y0 + (y1 - y0) * i / steps;
            self.dot(x, y, thick / 2, c);
        }
    }
    fn text(&mut self, x: i64, y: i64, s: &str, scale: i64, c: [u8; 3]) {
        let mut cx = x;
        for ch in s.chars() {
            let rows = glyph(ch);
            for (ry, bits) in rows.iter().enumerate() {
                for col in 0..5 {
                    if bits & (0x10 >> col) != 0 {
                        self.rect(
                            cx + col * scale,
                            y + ry as i64 * scale,
                            cx + (col + 1) * scale,
                            y + (ry as i64 + 1) * scale,
                            c,
                        );
                    }
                }
            }
            cx += 6 * scale;
        }
    }
}

/// Width in pixels of `s` in the built-in font.
fn text_w(s: &str, scale: i64) -> i64 {
    (s.chars().count() as i64 * 6 - 1).max(0) * scale
}

/// Cut `s` to fit `px` pixels at `scale`, marking a cut with a trailing '.'.
fn fit(s: &str, px: i64, scale: i64) -> String {
    let max = ((px + scale) / (6 * scale)).max(0) as usize;
    let up = s.to_uppercase();
    if up.chars().count() <= max {
        return up;
    }
    if max <= 1 {
        return up.chars().take(max).collect();
    }
    let mut cut: String = up.chars().take(max - 1).collect();
    cut.push('.');
    cut
}

fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x11, 0x0A, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        ' ' => [0; 7],
        '.' => [0, 0, 0, 0, 0, 0x0C, 0x0C],
        ',' => [0, 0, 0, 0, 0x0C, 0x04, 0x08],
        '-' => [0, 0, 0, 0x1F, 0, 0, 0],
        ':' => [0, 0x0C, 0x0C, 0, 0x0C, 0x0C, 0],
        '/' => [0, 0x01, 0x02, 0x04, 0x08, 0x10, 0],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '+' => [0, 0x04, 0x04, 0x1F, 0x04, 0x04, 0],
        '\'' => [0x0C, 0x04, 0x08, 0, 0, 0, 0],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '_' => [0, 0, 0, 0, 0, 0, 0x1F],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0, 0x04],
    }
}

/// Short axis figure: 1500 -> "1.5K", 2000000 -> "2M".
fn short_num(v: f64) -> String {
    let a = v.abs();
    if a >= 1e6 {
        format!("{}M", fmt_num(v / 1e6))
    } else if a >= 1e4 {
        format!("{}K", fmt_num(v / 1e3))
    } else {
        fmt_num(v)
    }
}

/// Draw the chart into an RGB buffer.
pub fn draw(spec: &ChartSpec, w: u32, h: u32) -> Result<RgbImage, String> {
    spec.check()?;
    let (w, h) = (w.clamp(320, 2000), h.clamp(240, 2000));
    let mut cv = Canvas::new(w, h);
    let title = fit(spec.title.trim(), w as i64 - 20, 3);
    if !title.is_empty() {
        cv.text((w as i64 - text_w(&title, 3)) / 2, 14, &title, 3, INK);
    }
    match spec.kind {
        ChartKind::Pie => draw_pie(&mut cv, spec, w, h),
        _ => draw_axes_chart(&mut cv, spec, w, h),
    }
    Ok(cv.img)
}

fn draw_axes_chart(cv: &mut Canvas, spec: &ChartSpec, w: u32, h: u32) {
    let area = plot_area(w, h);
    let (x0, y0, x1, y1) = area;
    let range = value_range(spec);
    // grid and y labels
    for i in 0..=5 {
        let v = range.0 + (range.1 - range.0) * i as f64 / 5.0;
        let y = y_of(v, range, area);
        cv.rect(x0 as i64, y, x1 as i64, y + 1, GRID);
        let s = short_num(v);
        cv.text(x0 as i64 - 8 - text_w(&s, 2), y - 7, &s, 2, INK);
    }
    // the series
    let n = spec.labels.len();
    let group = (x1 - x0) as f64 / n as f64;
    match spec.kind {
        ChartKind::Bar => {
            for (si, _) in spec.series.iter().enumerate() {
                for li in 0..n {
                    let (a, b, c, d) = bar_rect(spec, w, h, li, si);
                    cv.rect(a as i64, b as i64, c as i64, d as i64, PALETTE[si % PALETTE.len()]);
                }
            }
        }
        _ => {
            for (si, s) in spec.series.iter().enumerate() {
                let col = PALETTE[si % PALETTE.len()];
                let pts: Vec<(i64, i64)> = s
                    .values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| ((x0 as f64 + group * (i as f64 + 0.5)).round() as i64, y_of(*v, range, area)))
                    .collect();
                for pair in pts.windows(2) {
                    cv.line(pair[0], pair[1], 4, col);
                }
                for p in &pts {
                    cv.dot(p.0, p.1, 5, col);
                }
            }
        }
    }
    // axes on top
    let base = y_of(0.0, range, area);
    cv.rect(x0 as i64, base, x1 as i64, base + 1, AXIS);
    cv.rect(x0 as i64 - 1, y0 as i64, x0 as i64, y1 as i64, AXIS);
    // x labels: every one that fits
    let scale = if group >= 40.0 { 2 } else { 1 };
    let every = ((6.0 * scale as f64 * 3.0) / group).ceil().max(1.0) as usize;
    for (i, l) in spec.labels.iter().enumerate() {
        if i % every != 0 {
            continue;
        }
        let s = fit(l, (group * every as f64) as i64 - 4, scale);
        let cx = (x0 as f64 + group * (i as f64 + 0.5)) as i64;
        cv.text(cx - text_w(&s, scale) / 2, y1 as i64 + 8, &s, scale, INK);
    }
    legend(cv, spec, w, h);
}

fn legend(cv: &mut Canvas, spec: &ChartSpec, w: u32, h: u32) {
    if spec.series.len() < 2 && spec.series.first().is_none_or(|s| s.name.trim().is_empty()) {
        return;
    }
    let mut x = LEFT as i64;
    let y = h as i64 - 30;
    for (i, s) in spec.series.iter().enumerate() {
        let name = fit(s.name.trim(), 160, 2);
        let need = 22 + text_w(&name, 2) + 18;
        if x + need > w as i64 {
            break;
        }
        cv.rect(x, y, x + 14, y + 14, PALETTE[i % PALETTE.len()]);
        cv.text(x + 20, y, &name, 2, INK);
        x += need;
    }
}

fn draw_pie(cv: &mut Canvas, spec: &ChartSpec, w: u32, h: u32) {
    let values = &spec.series[0].values;
    let total: f64 = values.iter().sum();
    let (_, y0, _, y1) = plot_area(w, h);
    let r = ((y1 - y0) as f64 / 2.0).min(w as f64 * 0.3);
    let cx = (w as f64 * 0.36).max(r + 10.0);
    let cy = (y0 as f64 + y1 as f64) / 2.0;
    // cumulative fractions, clockwise from 12 o'clock
    let mut bounds = Vec::with_capacity(values.len());
    let mut acc = 0.0;
    for v in values {
        acc += v / total;
        bounds.push(acc);
    }
    let ri = r.ceil() as i64;
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let (fx, fy) = (dx as f64, dy as f64);
            if fx * fx + fy * fy > r * r {
                continue;
            }
            let mut ang = fx.atan2(-fy) / std::f64::consts::TAU;
            if ang < 0.0 {
                ang += 1.0;
            }
            let idx = bounds.iter().position(|b| ang < *b).unwrap_or(values.len() - 1);
            cv.put(cx as i64 + dx, cy as i64 + dy, PALETTE[idx % PALETTE.len()]);
        }
    }
    // legend on the right: label and share
    let lx = (cx + r + 30.0) as i64;
    let mut ly = y0 as i64 + 4;
    for (i, (l, v)) in spec.labels.iter().zip(values).enumerate() {
        if ly + 16 > y1 as i64 + BOTTOM as i64 - 10 {
            break;
        }
        let pct = (v / total * 100.0).round() as i64;
        let room = w as i64 - lx - 30 - text_w(&format!(" {pct}%"), 2);
        let s = format!("{} {pct}%", fit(l, room, 2));
        cv.rect(lx, ly, lx + 14, ly + 14, PALETTE[i % PALETTE.len()]);
        cv.text(lx + 20, ly, &s, 2, INK);
        ly += 24;
    }
}

/// Draw the chart and encode it as PNG.
pub fn render_png(spec: &ChartSpec, w: u32, h: u32) -> Result<Vec<u8>, String> {
    let img = draw(spec, w, h)?;
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .map_err(|e| format!("could not encode the chart: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spend() -> ChartSpec {
        ChartSpec {
            title: "Spending by month".into(),
            labels: vec!["Oct".into(), "Nov".into(), "Dec".into()],
            series: vec![Series { name: "spent".into(), values: vec![1200.0, 800.0, 1500.0] }],
            kind: ChartKind::Bar,
        }
    }

    fn decode(png: &[u8]) -> RgbImage {
        image::load_from_memory_with_format(png, ImageFormat::Png).unwrap().to_rgb8()
    }

    #[test]
    fn a_bar_chart_png_has_its_size_series_colour_and_plain_background() {
        let spec = spend();
        let png = render_png(&spec, 800, 500).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let img = decode(&png);
        assert_eq!(img.dimensions(), (800, 500));
        // inside the tallest bar: the series colour
        let (a, b, c, d) = bar_rect(&spec, 800, 500, 2, 0);
        assert!(d - b > 100, "a tall bar: {:?}", (a, b, c, d));
        assert_eq!(img.get_pixel((a + c) / 2, (b + d) / 2).0, PALETTE[0]);
        // bars are in proportion: 1500 is taller than 800
        let (_, b1, _, d1) = bar_rect(&spec, 800, 500, 1, 0);
        assert!(d - b > d1 - b1);
        // the corners and the space above the short bar stay plain
        for (x, y) in [(2, 2), (797, 497), (797, 2), (2, 497)] {
            assert_eq!(img.get_pixel(x, y).0, BACKGROUND, "({x},{y})");
        }
        let (a1, _, c1, _) = bar_rect(&spec, 800, 500, 1, 0);
        assert_eq!(img.get_pixel((a1 + c1) / 2, b1 - 3).0, BACKGROUND);
        // most of the picture is background
        let plain = img.pixels().filter(|p| p.0 == BACKGROUND).count();
        assert!(plain * 2 > (800 * 500) as usize, "{plain}");
    }

    #[test]
    fn two_series_get_two_colours_and_a_line_and_pie_draw() {
        let mut spec = spend();
        spec.series.push(Series { name: "budget".into(), values: vec![1000.0, 1000.0, 1000.0] });
        let img = decode(&render_png(&spec, 800, 500).unwrap());
        let (a, b, c, d) = bar_rect(&spec, 800, 500, 0, 1);
        assert_eq!(img.get_pixel((a + c) / 2, (b + d) / 2).0, PALETTE[1]);
        spec.kind = ChartKind::Line;
        let img = decode(&render_png(&spec, 800, 500).unwrap());
        assert!(img.pixels().any(|p| p.0 == PALETTE[0]) && img.pixels().any(|p| p.0 == PALETTE[1]));
        spec.kind = ChartKind::Pie;
        let img = decode(&render_png(&spec, 800, 500).unwrap());
        for col in &PALETTE[..3] {
            assert!(img.pixels().any(|p| p.0 == *col), "{col:?}");
        }
        assert_eq!(img.get_pixel(2, 2).0, BACKGROUND);
    }

    #[test]
    fn a_bad_shape_is_refused_and_the_caption_says_the_figures() {
        let mut spec = spend();
        spec.series[0].values.pop();
        assert!(render_png(&spec, 800, 500).unwrap_err().contains("2 values for 3 labels"));
        let mut pie = spend();
        pie.kind = ChartKind::Pie;
        pie.series[0].values[0] = -1.0;
        assert!(pie.check().is_err());
        let cap = spend().caption();
        assert!(cap.starts_with("Spending by month (bar chart)"), "{cap}");
        assert!(cap.contains("Oct: 1200") && cap.contains("Dec: 1500"), "{cap}");
        assert_eq!(ChartKind::parse("trend"), Some(ChartKind::Line));
        assert_eq!(ChartKind::parse("radar"), None);
    }
}
