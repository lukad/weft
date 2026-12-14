//! Pictures of the view as SVG or PNG, for bug reports and docs. The
//! waveform goes through the same painter as the screen, onto an SVG
//! surface, and a PNG is that SVG rendered at twice the size.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use gpui_kit::*;

use crate::ui::paint::{self, Frame, RULER_HEIGHT};
use crate::ui::surface::{DrawSurface, Shape, ShapeStyle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Svg,
    Png,
}

impl ImageFormat {
    /// The format a file name asks for, by its extension.
    pub fn of(path: &Path) -> Result<Self, String> {
        let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("svg") => Ok(Self::Svg),
            Some("png") => Ok(Self::Png),
            _ => Err(format!("{} is not an .svg or .png file", path.display())),
        }
    }
}

/// PNG pixels per pixel of the view.
const PNG_SCALE: f32 = 2.0;
/// Most pixels on a side of a PNG, which many viewers cannot open beyond.
const PNG_MAX_SIDE: u32 = 32_767;

/// The columns left of the waveform, as the window shows them.
pub struct Sheet {
    pub names_width: f32,
    pub values_width: f32,
    pub row_height: f32,
    pub signal_count: usize,
    pub rows: Vec<NameRow>,
    pub colors: SheetColors,
    pub ui_font: SharedString,
}

pub struct SheetColors {
    pub background: Hsla,
    pub foreground: Hsla,
    pub muted: Hsla,
    pub border: Hsla,
    pub header: Hsla,
}

/// One row of the names and values columns.
pub struct NameRow {
    /// Top of the row below the ruler.
    pub top: f32,
    pub depth: u8,
    /// Scopes shown before the name, muted.
    pub prefix: Option<String>,
    pub label: String,
    pub color: Hsla,
    pub bold: bool,
    /// A missing signal's name is muted and slanted.
    pub missing: bool,
    /// Set for a group header: whether it is folded.
    pub folded: Option<bool>,
    /// Text at the right of the name, like the format or a group's count.
    pub badge: Option<(String, Hsla)>,
    pub value: Option<(String, Hsla)>,
}

/// Font sizes of the columns, as the window's `text_sm` and `text_xs`.
const NAME_SIZE: f32 = 14.0;
const SMALL_SIZE: f32 = 12.0;
const PAD: f32 = 8.0;
const NAME_PAD: f32 = 8.0;
const INDENT: f32 = 14.0;

/// Draws the view: the names and values columns, then the waveform as
/// `frame` holds it, `wave_width` wide. Text is measured with the window's
/// fonts, so it is cut where the window cuts it.
pub fn svg(sheet: &Sheet, frame: &Frame, wave_width: f32, rows_height: f32, window: &mut Window) -> String {
    let height = RULER_HEIGHT + rows_height;
    let wave_left = sheet.names_width + 1.0 + sheet.values_width + 1.0;
    let width = wave_left + wave_width;
    let ui = font(sheet.ui_font.clone());
    let bold = Font {
        weight: FontWeight::SEMIBOLD,
        ..ui.clone()
    };
    let slanted = Font {
        style: FontStyle::Italic,
        ..ui.clone()
    };
    let fonts = [&ui, &bold, &slanted, &frame.mono];
    let metrics = fonts
        .iter()
        .map(|f| {
            let id = window.text_system().resolve_font(f);
            let size = px(100.);
            let ascent = window.text_system().ascent(id, size).as_f32() / 100.0;
            let descent = window.text_system().descent(id, size).as_f32().abs() / 100.0;
            ((*f).clone(), ascent, descent)
        })
        .collect();
    let mut s = SvgSurface::new(metrics);
    let c = &sheet.colors;
    let measure = |text: &str, f: &Font, size: f32, window: &mut Window| -> f32 {
        let run = TextRun {
            len: text.len(),
            font: f.clone(),
            color: c.foreground,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window
            .text_system()
            .shape_line(text.to_string().into(), px(size), &[run], None);
        shaped.width.as_f32()
    };
    // Cuts text to fit, ending it with an ellipsis.
    let fit = |text: &str, f: &Font, size: f32, room: f32, window: &mut Window| -> Option<String> {
        if room <= 0.0 {
            return None;
        }
        if measure(text, f, size, window) <= room {
            return Some(text.to_string());
        }
        let chars: Vec<char> = text.chars().collect();
        (1..chars.len())
            .rev()
            .map(|n| chars[..n].iter().collect::<String>() + "\u{2026}")
            .find(|cut| measure(cut, f, size, window) <= room)
    };
    let line = |size: f32, middle: f32| point(px(0.), px(middle - size * 1.25 / 2.0));

    s.quad(bounds(0.0, 0.0, width, height), c.background, Corners::default());
    // Column headers, level with the ruler.
    for (x, w, text) in [
        (0.0, sheet.names_width, format!("Signals ({})", sheet.signal_count)),
        (sheet.names_width + 1.0, sheet.values_width, "Value".to_string()),
    ] {
        s.quad(bounds(x, 0.0, w, RULER_HEIGHT), c.header, Corners::default());
        s.quad(bounds(x, RULER_HEIGHT - 1.0, w, 1.0), c.border, Corners::default());
        let at = line(SMALL_SIZE, RULER_HEIGHT / 2.0);
        s.text(&text, point(px(x + PAD), at.y), &bold, px(SMALL_SIZE), c.muted);
    }
    // Column borders.
    for x in [sheet.names_width, sheet.names_width + 1.0 + sheet.values_width] {
        s.quad(bounds(x, 0.0, 1.0, height), c.border, Corners::default());
    }
    let rows_clip = bounds(0.0, RULER_HEIGHT, wave_left, rows_height);
    s.clip(rows_clip, &mut |s| {
        for row in &sheet.rows {
            let top = RULER_HEIGHT + row.top;
            let middle = top + sheet.row_height / 2.0;
            let left = NAME_PAD + row.depth as f32 * INDENT;
            // A faint line for each group the row is in.
            for d in 0..row.depth {
                let x = NAME_PAD + d as f32 * INDENT + 1.0;
                s.quad(bounds(x, top, 1.0, sheet.row_height), c.border, Corners::default());
            }
            let mut right = sheet.names_width - PAD;
            if let Some((badge, color)) = &row.badge {
                let w = measure(badge, &ui, SMALL_SIZE, window);
                right -= w;
                let at = line(SMALL_SIZE, middle);
                s.text(badge, point(px(right), at.y), &ui, px(SMALL_SIZE), *color);
                right -= PAD;
            }
            let name_left = match row.folded {
                Some(folded) => {
                    chevron(s, left + 2.0, middle, folded, row.color);
                    left + 14.0
                }
                None => {
                    let h = (sheet.row_height * 0.55).round();
                    s.quad(bounds(left, middle - h / 2.0, 3.0, h), row.color, Corners::all(px(1.5)));
                    left + 3.0 + PAD
                }
            };
            let (f, color) = match (row.missing, row.bold) {
                (true, _) => (&slanted, c.muted),
                (false, true) => (&bold, c.foreground),
                (false, false) => (&ui, c.foreground),
            };
            let at = line(NAME_SIZE, middle);
            let mut x = name_left;
            if let Some(prefix) = &row.prefix
                && let Some(text) = fit(prefix, f, NAME_SIZE, right - x, window)
            {
                s.text(&text, point(px(x), at.y), f, px(NAME_SIZE), c.muted);
                x += measure(&text, f, NAME_SIZE, window);
            }
            if let Some(text) = fit(&row.label, f, NAME_SIZE, right - x, window) {
                s.text(&text, point(px(x), at.y), f, px(NAME_SIZE), color);
            }
            if let Some((value, color)) = &row.value {
                let x = sheet.names_width + 1.0 + PAD;
                let room = sheet.values_width - 2.0 * PAD;
                if let Some(text) = fit(value, &frame.mono, SMALL_SIZE, room, window) {
                    let at = line(SMALL_SIZE, middle);
                    s.text(&text, point(px(x), at.y), &frame.mono, px(SMALL_SIZE), *color);
                }
            }
        }
    });
    let wave = bounds(wave_left, 0.0, wave_width, height);
    s.clip(wave, &mut |s| paint::paint(frame, wave, s));
    s.finish(width, height)
}

/// The fold mark of a group header, pointing right when folded.
fn chevron(s: &mut dyn DrawSurface, x: f32, middle: f32, folded: bool, color: Hsla) {
    let p = |x: f32, y: f32| point(px(x), px(y));
    let points = if folded {
        [p(x + 2.0, middle - 4.0), p(x + 6.0, middle), p(x + 2.0, middle + 4.0)]
    } else {
        [p(x, middle - 2.0), p(x + 4.0, middle + 2.0), p(x + 8.0, middle - 2.0)]
    };
    let mut shape = Shape::stroke(1.5).round();
    shape.add_polygon(&points, false);
    s.path(&shape, color);
}

fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

/// Renders an SVG at twice its size, with the fonts installed here.
pub fn png(svg: &str) -> Result<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    let mut options = usvg::Options::default();
    let fonts = options.fontdb_mut();
    fonts.load_system_fonts();
    // The window's interface font goes by a name only the OS knows.
    if cfg!(target_os = "macos") {
        fonts.set_sans_serif_family("Helvetica Neue");
    } else if cfg!(windows) {
        fonts.set_sans_serif_family("Segoe UI");
    }
    let tree = usvg::Tree::from_str(svg, &options).context("cannot read the picture")?;
    let size = tree.size();
    let (w, h) = (
        (size.width() * PNG_SCALE).ceil() as u32,
        (size.height() * PNG_SCALE).ceil() as u32,
    );
    if w > PNG_MAX_SIDE || h > PNG_MAX_SIDE {
        bail!("the picture is {w} by {h} pixels, too large for a PNG, so save it as an SVG");
    }
    let mut pixmap = tiny_skia::Pixmap::new(w, h).context("not enough memory for the picture")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(PNG_SCALE, PNG_SCALE),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().context("cannot encode the PNG")
}

/// Writes what the painter draws as SVG elements. Within a layer it keeps
/// GPUI's order, quads under paths under text.
pub struct SvgSurface {
    /// Ascent and descent of each font, as parts of its size.
    metrics: Vec<(Font, f32, f32)>,
    layers: Vec<Layer>,
    clips: Vec<Bounds<Pixels>>,
    clip: Option<usize>,
}

#[derive(Default)]
struct Layer {
    quads: String,
    paths: String,
    text: String,
}

impl SvgSurface {
    pub fn new(metrics: Vec<(Font, f32, f32)>) -> Self {
        Self {
            metrics,
            layers: vec![Layer::default()],
            clips: Vec::new(),
            clip: None,
        }
    }

    pub fn finish(self, width: f32, height: f32) -> String {
        let (w, h) = (n(width), n(height));
        let mut out = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n"
        );
        if !self.clips.is_empty() {
            out.push_str("<defs>\n");
            for (i, b) in self.clips.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "<clipPath id=\"c{i}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/></clipPath>",
                    n(b.left().as_f32()),
                    n(b.top().as_f32()),
                    n(b.size.width.as_f32()),
                    n(b.size.height.as_f32()),
                );
            }
            out.push_str("</defs>\n");
        }
        for layer in &self.layers {
            out.push_str(&layer.quads);
            out.push_str(&layer.paths);
            out.push_str(&layer.text);
        }
        out.push_str("</svg>\n");
        out
    }

    fn current(&mut self) -> &mut Layer {
        self.layers.last_mut().expect("there is always a layer")
    }

    fn clip_attr(&self) -> String {
        self.clip
            .map(|i| format!(" clip-path=\"url(#c{i})\""))
            .unwrap_or_default()
    }

    fn metrics(&self, f: &Font) -> (f32, f32) {
        let same = |m: &&(Font, f32, f32)| m.0 == *f;
        let family = |m: &&(Font, f32, f32)| m.0.family == f.family;
        let found = self
            .metrics
            .iter()
            .find(same)
            .or_else(|| self.metrics.iter().find(family));
        found.map_or((0.8, 0.2), |m| (m.1, m.2))
    }
}

impl DrawSurface for SvgSurface {
    fn scale_factor(&self) -> f32 {
        PNG_SCALE
    }

    fn quad(&mut self, b: Bounds<Pixels>, color: Hsla, corners: Corners<Pixels>) {
        let (x, y, w, h) = (
            b.left().as_f32(),
            b.top().as_f32(),
            b.size.width.as_f32(),
            b.size.height.as_f32(),
        );
        if w <= 0.0 || h <= 0.0 || color.a <= 0.0 {
            return;
        }
        let fill = paint_attr("fill", color);
        let clip = self.clip_attr();
        let r = [
            corners.top_left,
            corners.top_right,
            corners.bottom_right,
            corners.bottom_left,
        ]
        .map(|r| r.as_f32().min(w / 2.0).min(h / 2.0));
        let element = if r.iter().all(|&c| c == r[0]) {
            let rx = if r[0] > 0.0 {
                format!(" rx=\"{}\"", n(r[0]))
            } else {
                String::new()
            };
            format!(
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"{rx}{fill}{clip}/>\n",
                n(x),
                n(y),
                n(w),
                n(h)
            )
        } else {
            let [tl, tr, br, bl] = r;
            let (x1, y1) = (x + w, y + h);
            format!(
                "<path d=\"M{} {}H{}Q{} {} {} {}V{}Q{} {} {} {}H{}Q{} {} {} {}V{}Q{} {} {} {}Z\"{fill}{clip}/>\n",
                n(x + tl),
                n(y),
                n(x1 - tr),
                n(x1),
                n(y),
                n(x1),
                n(y + tr),
                n(y1 - br),
                n(x1),
                n(y1),
                n(x1 - br),
                n(y1),
                n(x + bl),
                n(x),
                n(y1),
                n(x),
                n(y1 - bl),
                n(y + tl),
                n(x),
                n(y),
                n(x + tl),
                n(y),
            )
        };
        self.current().quads.push_str(&element);
    }

    fn path(&mut self, shape: &Shape, color: Hsla) {
        if shape.is_empty() || color.a <= 0.0 {
            return;
        }
        let mut d = String::new();
        for (points, closed) in shape.runs.iter().filter(|(points, _)| points.len() > 1) {
            for (i, p) in points.iter().enumerate() {
                let _ = write!(
                    d,
                    "{}{} {}",
                    if i == 0 { 'M' } else { 'L' },
                    n(p.x.as_f32()),
                    n(p.y.as_f32())
                );
            }
            if *closed {
                d.push('Z');
            }
        }
        let style = match shape.style {
            ShapeStyle::Fill => format!("{} fill-rule=\"evenodd\"", paint_attr("fill", color)),
            ShapeStyle::Stroke { width, round } => format!(
                " fill=\"none\"{} stroke-width=\"{}\"{}",
                paint_attr("stroke", color),
                n(width),
                if round { " stroke-linejoin=\"round\"" } else { "" }
            ),
        };
        let clip = self.clip_attr();
        let element = format!("<path d=\"{d}\"{style}{clip}/>\n");
        self.current().paths.push_str(&element);
    }

    fn text(&mut self, text: &str, origin: Point<Pixels>, f: &Font, size: Pixels, color: Hsla) {
        if text.is_empty() || color.a <= 0.0 {
            return;
        }
        let size = size.as_f32();
        // GPUI centers the font's height in a line 1.25 times its size.
        let (ascent, descent) = self.metrics(f);
        let baseline = origin.y.as_f32() + (size * 1.25 - (ascent + descent) * size) / 2.0 + ascent * size;
        let weight = if f.weight == FontWeight::NORMAL {
            String::new()
        } else {
            format!(" font-weight=\"{}\"", f.weight.0.round())
        };
        let style = if f.style == FontStyle::Italic {
            " font-style=\"italic\""
        } else {
            ""
        };
        let element = format!(
            "<text x=\"{}\" y=\"{}\" font-family=\"{}\" font-size=\"{}\"{weight}{style}{}{} xml:space=\"preserve\">{}</text>\n",
            n(origin.x.as_f32()),
            n(baseline),
            families(&f.family),
            n(size),
            paint_attr("fill", color),
            self.clip_attr(),
            escape(text),
        );
        self.current().text.push_str(&element);
    }

    fn layer(&mut self, f: &mut dyn FnMut(&mut dyn DrawSurface)) {
        self.layers.push(Layer::default());
        f(self);
        // What comes after goes on top of the layer.
        self.layers.push(Layer::default());
    }

    fn clip(&mut self, b: Bounds<Pixels>, f: &mut dyn FnMut(&mut dyn DrawSurface)) {
        let b = match self.clip {
            Some(outer) => self.clips[outer].intersect(&b),
            None => b,
        };
        let previous = self.clip;
        self.clips.push(b);
        self.clip = Some(self.clips.len() - 1);
        f(self);
        self.clip = previous;
    }
}

/// The families to ask for in place of a font, ending in a generic one. A
/// name starting with a dot, like `.SystemUIFont`, is the OS's own.
fn families(family: &str) -> String {
    let generic = if is_mono(family) {
        "monospace"
    } else {
        "system-ui, -apple-system, 'Segoe UI', sans-serif"
    };
    if family.starts_with('.') {
        return generic.to_string();
    }
    format!("'{}', {generic}", escape(&family.replace('\'', "")))
}

fn is_mono(family: &str) -> bool {
    let f = family.to_ascii_lowercase();
    ["mono", "menlo", "monaco", "consolas", "courier"]
        .iter()
        .any(|m| f.contains(m))
}

/// A fill or stroke color, with its opacity when it has one.
fn paint_attr(name: &str, color: Hsla) -> String {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut out = format!(" {name}=\"#{:02x}{:02x}{:02x}\"", byte(c.r), byte(c.g), byte(c.b));
    if c.a < 1.0 {
        let _ = write!(out, " {name}-opacity=\"{}\"", n(c.a));
    }
    out
}

/// A number with at most two decimals and no trailing zeros.
fn n(v: f32) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Corners, FontWeight, font, hsla, point, px};

    use super::{DrawSurface, ImageFormat, Shape, SvgSurface, bounds, families, n, png};

    #[test]
    fn the_extension_picks_the_format() {
        assert_eq!(ImageFormat::of("a/v.SVG".as_ref()), Ok(ImageFormat::Svg));
        assert_eq!(ImageFormat::of("v.png".as_ref()), Ok(ImageFormat::Png));
        assert_eq!(
            ImageFormat::of("v.jpg".as_ref()),
            Err("v.jpg is not an .svg or .png file".to_string())
        );
    }

    #[test]
    fn numbers_and_fonts_read_cleanly() {
        assert_eq!([n(1.0), n(1.5), n(0.126), n(-0.001)], ["1", "1.5", "0.13", "0"]);
        assert_eq!(
            families(".SystemUIFont"),
            "system-ui, -apple-system, 'Segoe UI', sans-serif"
        );
        assert_eq!(families("Menlo"), "'Menlo', monospace");
    }

    #[test]
    fn layers_keep_quads_under_paths_under_text() {
        let mono = font("Menlo");
        let mut s = SvgSurface::new(vec![(mono.clone(), 0.75, 0.25)]);
        let red = hsla(0.0, 1.0, 0.5, 1.0);
        s.text("a<b", point(px(1.), px(2.)), &mono, px(10.), red);
        let mut line = Shape::stroke(1.0);
        line.move_to(point(px(0.), px(0.)));
        line.line_to(point(px(4.), px(4.)));
        s.path(&line, red.opacity(0.5));
        s.quad(bounds(0.0, 0.0, 4.0, 4.0), red, Corners::all(px(1.)));
        s.layer(&mut |s| {
            s.clip(bounds(0.0, 0.0, 2.0, 2.0), &mut |s| {
                s.quad(bounds(0.0, 0.0, 9.0, 9.0), red, Corners::default())
            })
        });
        let bold = gpui_kit::Font {
            weight: FontWeight::SEMIBOLD,
            ..mono.clone()
        };
        s.text("b", point(px(0.), px(0.)), &bold, px(10.), red);
        let svg = s.finish(10.0, 10.0);
        let at = |needle: &str| svg.find(needle).unwrap_or_else(|| panic!("no {needle} in {svg}"));
        assert!(at("<rect x=\"0\" y=\"0\" width=\"4\" height=\"4\" rx=\"1\"") < at("<path d=\"M0 0L4 4\""));
        assert!(at("<path d=\"M0 0L4 4\"") < at(">a&lt;b</text>"));
        assert!(
            at(">a&lt;b</text>") < at("clip-path=\"url(#c0)\""),
            "the layer comes later"
        );
        assert!(at("clip-path=\"url(#c0)\"") < at("font-weight=\"600\""));
        assert!(svg.contains("stroke-opacity=\"0.5\""));
        // Baseline: 2 + (12.5 - 10) / 2 + 7.5.
        assert!(svg.contains("<text x=\"1\" y=\"10.75\""), "{svg}");
        let png = png(&svg).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
