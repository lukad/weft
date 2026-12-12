//! Theme mode handling and the waveform palette derived from it.

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{App, Hsla, Window, WindowAppearance, hsla};

use weft_core::MapColor;

use crate::settings::ThemePreference;

pub fn apply(pref: ThemePreference, window: &mut Window, cx: &mut App) {
    match pref {
        ThemePreference::System => Theme::sync_system_appearance(Some(window), cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
    }
}

/// What the appearance button sets: the other look, or Match System when the
/// other look is the system's. One click away from the system look sticks, and
/// the click back follows the system again, so trying the other look never
/// leaves the setting pinned by accident.
pub fn toggled(dark: bool, system: WindowAppearance) -> ThemePreference {
    let system_dark = matches!(system, WindowAppearance::Dark | WindowAppearance::VibrantDark);
    if !dark == system_dark {
        ThemePreference::System
    } else if dark {
        ThemePreference::Light
    } else {
        ThemePreference::Dark
    }
}

pub use weft_core::mapping::SIGNAL_COLOR_NAMES;

/// Hues of the signal palette, in degrees.
const SIGNAL_HUES: [f32; 8] = [142.0, 212.0, 186.0, 48.0, 26.0, 330.0, 268.0, 0.0];

#[derive(Clone, Copy, Debug)]
pub struct WaveColors {
    pub bg: Hsla,
    pub ruler_bg: Hsla,
    pub border: Hsla,
    pub grid: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub row_selected: Hsla,
    pub row_hover: Hsla,
    pub x: Hsla,
    pub z: Hsla,
    pub cursor: Hsla,
    pub cursor_text: Hsla,
    pub baseline: Hsla,
    pub marker: Hsla,
    pub zoom_region: Hsla,
    signals: [Hsla; 8],
    pub dark: bool,
}

impl WaveColors {
    pub fn new(cx: &App) -> Self {
        let t = cx.theme();
        let dark = t.mode.is_dark();
        let signal = |i: usize| {
            let hue = SIGNAL_HUES[i] / 360.0;
            if i == 7 {
                // Gray follows the foreground.
                return if dark {
                    hsla(0.0, 0.0, 0.78, 1.0)
                } else {
                    hsla(0.0, 0.0, 0.35, 1.0)
                };
            }
            if dark {
                hsla(hue, 0.72, 0.62, 1.0)
            } else {
                hsla(hue, 0.78, 0.36, 1.0)
            }
        };
        let signals = std::array::from_fn(signal);
        Self {
            bg: t.background,
            ruler_bg: t.title_bar,
            border: t.border,
            grid: t.border.opacity(if dark { 0.55 } else { 0.7 }),
            text: t.foreground,
            muted: t.muted_foreground,
            row_selected: hsla(212.0 / 360.0, 0.9, 0.55, if dark { 0.28 } else { 0.16 }),
            row_hover: t.foreground.opacity(if dark { 0.06 } else { 0.04 }),
            x: if dark {
                hsla(0.0, 0.85, 0.62, 1.0)
            } else {
                hsla(0.0, 0.75, 0.48, 1.0)
            },
            z: if dark {
                hsla(38.0 / 360.0, 0.95, 0.58, 1.0)
            } else {
                hsla(32.0 / 360.0, 0.95, 0.42, 1.0)
            },
            cursor: if dark {
                hsla(48.0 / 360.0, 1.0, 0.6, 1.0)
            } else {
                hsla(220.0 / 360.0, 0.9, 0.5, 1.0)
            },
            cursor_text: if dark {
                hsla(0.0, 0.0, 0.08, 1.0)
            } else {
                hsla(0.0, 0.0, 1.0, 1.0)
            },
            baseline: if dark {
                hsla(195.0 / 360.0, 0.9, 0.65, 1.0)
            } else {
                hsla(195.0 / 360.0, 0.9, 0.38, 1.0)
            },
            marker: if dark {
                hsla(280.0 / 360.0, 0.75, 0.72, 1.0)
            } else {
                hsla(280.0 / 360.0, 0.6, 0.45, 1.0)
            },
            zoom_region: t.foreground.opacity(0.08),
            signals,
            dark,
        }
    }

    pub fn signal(&self, index: u8) -> Hsla {
        self.signals[index as usize % self.signals.len()]
    }

    /// The shade of a value map color in this theme. Palette colors and red
    /// follow the theme, `#rrggbb` is taken as written.
    pub fn map_color(&self, color: MapColor) -> Hsla {
        match color {
            MapColor::Signal(i) => self.signal(i),
            MapColor::Red if self.dark => hsla(0.0, 0.72, 0.62, 1.0),
            MapColor::Red => hsla(0.0, 0.78, 0.40, 1.0),
            MapColor::Rgb(r, g, b) => gpui_kit::rgb(u32::from_be_bytes([0, r, g, b])).into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_back_to_the_system_look_follows_the_system() {
        use ThemePreference::*;
        assert_eq!(toggled(true, WindowAppearance::Dark), Light);
        assert_eq!(toggled(false, WindowAppearance::Dark), System);
        assert_eq!(toggled(false, WindowAppearance::VibrantLight), Dark);
        assert_eq!(toggled(true, WindowAppearance::Light), System);
    }
}
