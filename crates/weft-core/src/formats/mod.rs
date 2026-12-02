//! Registered waveform formats, tried in order.

mod wellen;

use crate::source::WaveFormat;

pub use self::wellen::WellenVcd;

static FORMATS: &[&dyn WaveFormat] = &[&WellenVcd];

pub fn all() -> &'static [&'static dyn WaveFormat] {
    FORMATS
}

/// File extensions the open dialog and drop target accept.
pub const EXTENSIONS: &[&str] = &["vcd"];
