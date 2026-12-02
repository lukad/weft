//! Decides what a scroll gesture does on the wave canvas. The choice is made
//! on the first movement and kept until the gesture ends, momentum included,
//! so a shift-swipe keeps panning after shift is released and a slightly
//! diagonal swipe does not wobble between panning and scrolling rows.

use std::time::{Duration, Instant};

use gpui_kit::{Modifiers, TouchPhase};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollMode {
    /// Zoom around the mouse by the vertical delta.
    Zoom,
    /// Pan the time axis, by the vertical delta when `vertical` is set
    /// (shift with a trackpad) and the horizontal one otherwise.
    Pan { vertical: bool },
    /// Scroll the rows by the vertical delta.
    Rows,
}

/// A gap longer than this starts a new gesture, for devices that report no
/// phases. Momentum events come every frame, well inside it.
const GESTURE_GAP: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct ScrollGesture {
    locked: Option<(ScrollMode, Instant)>,
}

impl ScrollGesture {
    /// The mode for one scroll event, or `None` when it carries no movement.
    /// Wheel notches (`precise` false) are decided one by one.
    pub fn mode(
        &mut self,
        phase: TouchPhase,
        precise: bool,
        modifiers: Modifiers,
        (dx, dy): (f32, f32),
        now: Instant,
    ) -> Option<ScrollMode> {
        let stale = self
            .locked
            .is_some_and(|(_, last)| now.duration_since(last) > GESTURE_GAP);
        if phase == TouchPhase::Started || !precise || stale {
            self.locked = None;
        }
        if dx == 0.0 && dy == 0.0 {
            return None;
        }
        let mode = match self.locked {
            Some((mode, _)) => mode,
            None => choose(modifiers, dx, dy),
        };
        if precise {
            self.locked = Some((mode, now));
        }
        Some(mode)
    }
}

fn choose(m: Modifiers, dx: f32, dy: f32) -> ScrollMode {
    if m.platform || m.control {
        ScrollMode::Zoom
    } else if m.shift {
        // A mouse wheel with shift arrives as horizontal already, a trackpad
        // swipe with shift stays vertical.
        ScrollMode::Pan {
            vertical: dy.abs() > dx.abs(),
        }
    } else if dx.abs() > dy.abs() {
        ScrollMode::Pan { vertical: false }
    } else {
        ScrollMode::Rows
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*` together with a gpui glob: that would shadow `#[test]`.
    use super::{ScrollGesture, ScrollMode};
    use gpui_kit::{Modifiers, TouchPhase};
    use std::time::{Duration, Instant};

    fn shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..Default::default()
        }
    }

    #[test]
    fn shift_swipe_keeps_panning() {
        let mut g = ScrollGesture::default();
        let t = Instant::now();
        let pan = Some(ScrollMode::Pan { vertical: true });
        assert_eq!(g.mode(TouchPhase::Started, true, shift(), (0.0, 0.0), t), None);
        assert_eq!(g.mode(TouchPhase::Moved, true, shift(), (0.0, 8.0), t), pan);
        // Sideways noise and a released shift during momentum still pan.
        assert_eq!(g.mode(TouchPhase::Moved, true, shift(), (0.4, 6.0), t), pan);
        assert_eq!(g.mode(TouchPhase::Ended, true, shift(), (0.0, 3.0), t), pan);
        assert_eq!(
            g.mode(TouchPhase::Moved, true, Modifiers::default(), (0.0, 2.0), t),
            pan
        );
        // The next gesture decides again.
        let next = t + Duration::from_millis(400);
        assert_eq!(
            g.mode(TouchPhase::Started, true, Modifiers::default(), (0.0, 5.0), next),
            Some(ScrollMode::Rows)
        );
    }

    #[test]
    fn diagonal_swipes_stay_on_their_first_axis() {
        let mut g = ScrollGesture::default();
        let t = Instant::now();
        let none = Modifiers::default();
        assert_eq!(
            g.mode(TouchPhase::Started, true, none, (6.0, 1.0), t),
            Some(ScrollMode::Pan { vertical: false })
        );
        assert_eq!(
            g.mode(TouchPhase::Moved, true, none, (2.0, 5.0), t),
            Some(ScrollMode::Pan { vertical: false })
        );
    }

    #[test]
    fn wheel_notches_and_pauses_decide_afresh() {
        let mut g = ScrollGesture::default();
        let t = Instant::now();
        let none = Modifiers::default();
        assert_eq!(
            g.mode(TouchPhase::Moved, false, shift(), (3.0, 0.0), t),
            Some(ScrollMode::Pan { vertical: false })
        );
        assert_eq!(
            g.mode(TouchPhase::Moved, false, none, (0.0, 3.0), t),
            Some(ScrollMode::Rows)
        );
        // A precise device without phases: a pause ends the gesture.
        assert_eq!(
            g.mode(TouchPhase::Moved, true, shift(), (0.0, 4.0), t),
            Some(ScrollMode::Pan { vertical: true })
        );
        let later = t + Duration::from_millis(300);
        assert_eq!(
            g.mode(TouchPhase::Moved, true, none, (0.0, 4.0), later),
            Some(ScrollMode::Rows)
        );
    }
}
