//! Registered waveform formats, tried in order.

mod wellen;

use crate::source::WaveFormat;

static FORMATS: &[&dyn WaveFormat] = &[&wellen::VCD, &wellen::FST, &wellen::GHW];

pub fn all() -> &'static [&'static dyn WaveFormat] {
    FORMATS
}

/// File extensions the open dialog and drop target accept.
pub const EXTENSIONS: &[&str] = &["vcd", "fst", "ghw"];
