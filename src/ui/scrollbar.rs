//! The wave canvas scrollbars: one for the rows on the right edge and one for
//! time along the bottom. They overlay the canvas and only show when there is
//! something to scroll. The math here works on one axis at a time, in canvas
//! pixels along the track and in the content's own unit (pixels for rows,
//! ticks for time).

/// Thickness of the strip that takes clicks for a bar.
pub const BAR_SIZE: f32 = 12.0;
/// Shortest thumb, so a huge content still leaves something to grab.
const MIN_THUMB: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollAxis {
    Rows,
    Time,
}

/// How much content there is, how much of it shows and where the visible
/// part starts, all in the content's unit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Extent {
    pub content: f64,
    pub visible: f64,
    pub offset: f64,
}

impl Extent {
    fn max_offset(&self) -> f64 {
        (self.content - self.visible).max(0.0)
    }

    fn overflows(&self) -> bool {
        self.content > 0.0 && self.max_offset() > self.content * 1e-9
    }
}

/// One bar laid out along its track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// Where the track starts along the axis and how long it is, relative
    /// to the canvas.
    pub track_start: f32,
    pub track_len: f32,
    extent: Extent,
}

impl Bar {
    fn new(track_start: f32, track_len: f32, extent: Extent) -> Option<Self> {
        (extent.overflows() && track_len >= MIN_THUMB).then_some(Bar {
            track_start,
            track_len,
            extent,
        })
    }

    fn thumb_len(&self) -> f32 {
        let len = (self.track_len as f64 * self.extent.visible / self.extent.content) as f32;
        len.max(MIN_THUMB).min(self.track_len)
    }

    /// The thumb's start along the axis and its length.
    pub fn thumb(&self) -> (f32, f32) {
        let len = self.thumb_len();
        let frac = (self.extent.offset / self.extent.max_offset()).clamp(0.0, 1.0);
        (self.track_start + (self.track_len - len) * frac as f32, len)
    }

    /// The content offset that puts the thumb's start at `thumb_start`.
    pub fn offset_at(&self, thumb_start: f32) -> f64 {
        let room = (self.track_len - self.thumb_len()) as f64;
        if room <= 0.0 {
            return 0.0;
        }
        let frac = ((thumb_start - self.track_start) as f64 / room).clamp(0.0, 1.0);
        frac * self.extent.max_offset()
    }

    /// Where along the thumb a press at `pos` holds it. A press on the track
    /// beside the thumb holds it in the middle, so the thumb jumps there.
    pub fn grab(&self, pos: f32) -> f32 {
        let (start, len) = self.thumb();
        if (start..=start + len).contains(&pos) {
            pos - start
        } else {
            len / 2.0
        }
    }
}

/// Both bars for a canvas of `width` by `height` whose rows start at
/// `rows_top`. When both show, the rows bar stops above the time bar.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scrollbars {
    pub rows: Option<Bar>,
    pub time: Option<Bar>,
}

impl Scrollbars {
    pub fn new(width: f32, height: f32, rows_top: f32, rows: Extent, time: Extent) -> Self {
        let has_rows = rows.overflows();
        let time = Bar::new(0.0, width - if has_rows { BAR_SIZE } else { 0.0 }, time);
        let bottom = height - if time.is_some() { BAR_SIZE } else { 0.0 };
        let rows = Bar::new(rows_top, bottom - rows_top, rows);
        Scrollbars { rows, time }
    }

    /// The bar whose strip holds the canvas point `(x, y)`.
    pub fn hit(&self, x: f32, y: f32, width: f32, height: f32) -> Option<(ScrollAxis, Bar)> {
        let along = |bar: &Bar, p: f32| p >= bar.track_start && p <= bar.track_start + bar.track_len;
        if let Some(bar) = self.rows.filter(|b| x >= width - BAR_SIZE && along(b, y)) {
            return Some((ScrollAxis::Rows, bar));
        }
        self.time
            .filter(|b| y >= height - BAR_SIZE && along(b, x))
            .map(|bar| (ScrollAxis::Time, bar))
    }

    pub fn get(&self, axis: ScrollAxis) -> Option<Bar> {
        match axis {
            ScrollAxis::Rows => self.rows,
            ScrollAxis::Time => self.time,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BAR_SIZE, Extent, ScrollAxis, Scrollbars};

    fn extent(content: f64, visible: f64, offset: f64) -> Extent {
        Extent {
            content,
            visible,
            offset,
        }
    }

    #[test]
    fn bars_show_only_when_content_overflows() {
        let fits = extent(100.0, 100.0, 0.0);
        let bars = Scrollbars::new(400.0, 300.0, 28.0, fits, fits);
        assert_eq!(bars, Scrollbars::default());

        let bars = Scrollbars::new(400.0, 300.0, 28.0, extent(1000.0, 272.0, 0.0), fits);
        assert!(bars.time.is_none());
        let rows = bars.rows.unwrap();
        assert_eq!((rows.track_start, rows.track_len), (28.0, 272.0));

        // With both, the rows bar stops above the time bar and the time bar
        // stops short of the rows bar.
        let bars = Scrollbars::new(400.0, 300.0, 28.0, extent(1000.0, 272.0, 0.0), extent(10.0, 1.0, 0.0));
        assert_eq!(bars.rows.unwrap().track_len, 272.0 - BAR_SIZE);
        assert_eq!(bars.time.unwrap().track_len, 400.0 - BAR_SIZE);
    }

    #[test]
    fn thumb_follows_the_offset_and_back() {
        let bars = Scrollbars::new(400.0, 300.0, 0.0, extent(1.0, 1.0, 0.0), extent(1000.0, 250.0, 375.0));
        let bar = bars.time.unwrap();
        let (start, len) = bar.thumb();
        assert_eq!(len, 100.0);
        assert_eq!(start, 150.0);
        assert_eq!(bar.offset_at(start), 375.0);
        // Dragging past either end stops at the ends.
        assert_eq!(bar.offset_at(-50.0), 0.0);
        assert_eq!(bar.offset_at(1000.0), 750.0);
    }

    #[test]
    fn long_content_keeps_a_grabbable_thumb() {
        // A picosecond view of a second-long trace.
        let time = extent(1e12, 800.0, 5e11);
        let bars = Scrollbars::new(800.0, 300.0, 28.0, extent(1.0, 1.0, 0.0), time);
        let bar = bars.time.unwrap();
        let (start, len) = bar.thumb();
        assert_eq!(len, 24.0);
        // Back within the time one track pixel stands for.
        let per_px = 1e12 / (800.0 - 24.0);
        assert!((bar.offset_at(start) - 5e11).abs() < per_px);
    }

    #[test]
    fn presses_hit_the_strip_and_grab_the_thumb() {
        let bars = Scrollbars::new(400.0, 300.0, 0.0, extent(1200.0, 300.0, 0.0), extent(10.0, 1.0, 0.0));
        assert_eq!(bars.hit(395.0, 50.0, 400.0, 300.0).map(|h| h.0), Some(ScrollAxis::Rows));
        assert_eq!(
            bars.hit(100.0, 295.0, 400.0, 300.0).map(|h| h.0),
            Some(ScrollAxis::Time)
        );
        assert_eq!(bars.hit(100.0, 100.0, 400.0, 300.0), None);
        // The corner belongs to neither track.
        assert_eq!(bars.hit(395.0, 295.0, 400.0, 300.0), None);

        let bar = bars.rows.unwrap();
        let (start, len) = bar.thumb();
        assert_eq!(bar.grab(start + 5.0), 5.0);
        assert_eq!(bar.grab(start + len + 40.0), len / 2.0);
    }
}
