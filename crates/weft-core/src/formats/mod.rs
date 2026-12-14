//! Registered waveform formats, tried in order.

mod wellen;

use crate::source::WaveFormat;

static FORMATS: &[&dyn WaveFormat] = &[&wellen::VCD, &wellen::FST, &wellen::GHW];

pub fn all() -> &'static [&'static dyn WaveFormat] {
    FORMATS
}

/// Extensions of waveform files, to find the one a GTKWave save file was
/// made from.
pub const EXTENSIONS: &[&str] = &["vcd", "fst", "ghw", "vcd.gz"];
