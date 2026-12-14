//! What the waveform painter draws on: the window, or an image file. The
//! painter only needs quads, line paths, text, layers and clipping, so an
//! export draws through the same code as the screen.

use gpui_kit::*;

/// Within one layer, quads go under paths and paths under text, the way GPUI
/// draws them. A later layer goes on top of everything before it.
pub trait DrawSurface {
    /// Device pixels per pixel, for snapping lines to them.
    fn scale_factor(&self) -> f32;
    fn quad(&mut self, bounds: Bounds<Pixels>, color: Hsla, corners: Corners<Pixels>);
    fn path(&mut self, shape: &Shape, color: Hsla);
    /// One line of text with its top left at `origin`.
    fn text(&mut self, text: &str, origin: Point<Pixels>, font: &Font, size: Pixels, color: Hsla);
    fn layer(&mut self, f: &mut dyn FnMut(&mut dyn DrawSurface));
    /// Draws only inside `bounds` while `f` runs.
    fn clip(&mut self, bounds: Bounds<Pixels>, f: &mut dyn FnMut(&mut dyn DrawSurface));
}

/// A path of straight lines, filled or stroked.
#[derive(Clone, Debug)]
pub struct Shape {
    pub style: ShapeStyle,
    /// Each run of points, and whether it closes.
    pub runs: Vec<(Vec<Point<Pixels>>, bool)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeStyle {
    Fill,
    /// `round` joins the lines with round corners.
    Stroke {
        width: f32,
        round: bool,
    },
}

impl Shape {
    pub fn fill() -> Self {
        Self {
            style: ShapeStyle::Fill,
            runs: Vec::new(),
        }
    }

    pub fn stroke(width: f32) -> Self {
        Self {
            style: ShapeStyle::Stroke { width, round: false },
            runs: Vec::new(),
        }
    }

    pub fn round(mut self) -> Self {
        if let ShapeStyle::Stroke { round, .. } = &mut self.style {
            *round = true;
        }
        self
    }

    pub fn add_polygon(&mut self, points: &[Point<Pixels>], closed: bool) {
        self.runs.push((points.to_vec(), closed));
    }

    pub fn move_to(&mut self, to: Point<Pixels>) {
        self.runs.push((vec![to], false));
    }

    pub fn line_to(&mut self, to: Point<Pixels>) {
        match self.runs.last_mut() {
            Some((points, _)) => points.push(to),
            None => self.move_to(to),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.runs.iter().all(|(points, _)| points.len() < 2)
    }
}

/// The window, while an element paints.
pub struct WindowSurface<'a> {
    pub window: &'a mut Window,
    pub cx: &'a mut App,
}

impl DrawSurface for WindowSurface<'_> {
    fn scale_factor(&self) -> f32 {
        self.window.scale_factor()
    }

    fn quad(&mut self, bounds: Bounds<Pixels>, color: Hsla, corners: Corners<Pixels>) {
        self.window.paint_quad(fill(bounds, color).corner_radii(corners));
    }

    fn path(&mut self, shape: &Shape, color: Hsla) {
        if shape.is_empty() {
            return;
        }
        let mut builder = match shape.style {
            ShapeStyle::Fill => PathBuilder::fill(),
            ShapeStyle::Stroke { width, round: false } => PathBuilder::stroke(px(width)),
            ShapeStyle::Stroke { width, round: true } => {
                PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: width,
                    line_join: LineJoin::Round,
                    ..Default::default()
                }))
            }
        };
        for (points, closed) in shape.runs.iter().filter(|(points, _)| points.len() > 1) {
            builder.add_polygon(points, *closed);
        }
        if let Ok(path) = builder.build() {
            self.window.paint_path(path, color);
        }
    }

    fn text(&mut self, text: &str, origin: Point<Pixels>, font: &Font, size: Pixels, color: Hsla) {
        if text.is_empty() {
            return;
        }
        let text = SharedString::from(text.to_string());
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = self.window.text_system().shape_line(text, size, &[run], None);
        line.paint(origin, size * 1.25, TextAlign::Left, None, self.window, self.cx)
            .ok();
    }

    fn layer(&mut self, f: &mut dyn FnMut(&mut dyn DrawSurface)) {
        let cx = &mut *self.cx;
        self.window.paint_layer(|window| f(&mut WindowSurface { window, cx }));
    }

    fn clip(&mut self, bounds: Bounds<Pixels>, f: &mut dyn FnMut(&mut dyn DrawSurface)) {
        let cx = &mut *self.cx;
        self.window.with_content_mask(Some(ContentMask { bounds }), |window| {
            f(&mut WindowSurface { window, cx })
        });
    }
}
