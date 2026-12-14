//! Format independent waveform data model, loaders and queries for Weft.
//!
//! Nothing in this crate depends on the UI, so it builds and tests quickly.

pub mod analog;
pub mod bit;
pub mod control;
pub mod derive;
pub mod filter;
pub mod find;
pub mod format;
pub mod formats;
pub mod gtkw;
pub mod mapping;
pub mod model;
pub mod project;
pub mod query;
pub mod search;
pub mod source;
pub mod timefmt;
pub mod value;
pub mod view_file;
pub mod viewport;

pub use analog::{Analog, Envelope, Interpolation, Scale};
pub use derive::{DecoderSpec, DerivedSignal};
pub use filter::{Filter, FilterRadix, FilterSpec};
pub use format::{Format, FormatContext, Gray, ValueNames};
pub use mapping::{Label, MapColor, ValueMap};
pub use model::{Encoding, Hierarchy, ScopeId, SignalId, Time, Timescale, Var, VarId};
pub use project::{Project, ProjectMap};
pub use source::{OpenOptions, Progress, SignalData, Waveform, wave_stem};
pub use value::{Radix, Value};
pub use viewport::{Span, Viewport};
