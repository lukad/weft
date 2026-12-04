//! VCD, FST and GHW through the `wellen` crate. This is the only module that
//! touches wellen types, everything else sees Weft's own model.

use std::borrow::Cow;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Result;
use wellen::viewers;

use crate::model::{
    Direction, Encoding, EnumMap, Hierarchy, HierarchyBuilder, ScopeKind, SignalId, Time, TimeUnit, Timescale, Var,
    VarKind,
};
use crate::source::{Loaded, Progress, SignalBackend, SignalData, WaveFormat};
use crate::value::{Bits, Logic, Value};

/// One of the formats wellen reads. They share a loader, wellen picks the
/// parser from the file contents.
pub struct WellenFormat {
    format: wellen::FileFormat,
    name: &'static str,
}

pub static VCD: WellenFormat = WellenFormat {
    format: wellen::FileFormat::Vcd,
    name: "VCD",
};

pub static FST: WellenFormat = WellenFormat {
    format: wellen::FileFormat::Fst,
    name: "FST",
};

pub static GHW: WellenFormat = WellenFormat {
    format: wellen::FileFormat::Ghw,
    name: "GHW",
};

impl WaveFormat for WellenFormat {
    fn name(&self) -> &'static str {
        self.name
    }

    fn detect(&self, path: &Path) -> bool {
        let Ok(file) = File::open(path) else {
            return false;
        };
        let mut reader = BufReader::new(file);
        viewers::detect_file_format(&mut reader) == self.format
    }

    fn load(&self, path: &Path, progress: &Progress, opened: &dyn Fn()) -> Result<Loaded> {
        let options = wellen::LoadOptions {
            multi_thread: true,
            remove_scopes_with_empty_name: false,
        };
        let header = viewers::read_header_from_file(path, &options)?;
        // The body below reads through the map or the handle the header
        // left open, never by path.
        opened();
        // FST reports no body length because its body is read per signal later.
        progress.total.store(header.body_len.max(1), Ordering::Relaxed);
        let body = viewers::read_body(header.body, &header.hierarchy, Some(progress.done.clone()))?;
        progress.done.store(header.body_len.max(1), Ordering::Relaxed);

        let h = header.hierarchy;
        let hierarchy = convert_hierarchy(&h);
        let timescale = h.timescale().and_then(convert_timescale);
        let time_table: Arc<[Time]> = body.time_table.into();
        Ok(Loaded {
            hierarchy,
            timescale,
            time_table: time_table.clone(),
            date: h.date().to_string(),
            version: h.version().to_string(),
            backend: Box::new(WellenBackend {
                source: body.source,
                hierarchy: h,
                time_table,
            }),
        })
    }

    /// wellen maps a VCD to parse it on several threads. GHW and FST go
    /// through a buffered reader.
    fn maps_file(&self) -> bool {
        self.format == wellen::FileFormat::Vcd
    }

    /// VCD and GHW load into memory. FST keeps the file open and decodes
    /// value blocks whenever signals are requested.
    fn reads_lazily(&self) -> bool {
        self.format == wellen::FileFormat::Fst
    }
}

struct WellenBackend {
    source: wellen::SignalSource,
    hierarchy: wellen::Hierarchy,
    time_table: Arc<[Time]>,
}

impl SignalBackend for WellenBackend {
    fn load(&mut self, signals: &[SignalId]) -> Vec<(SignalId, Arc<dyn SignalData>)> {
        let refs: Vec<wellen::SignalRef> = signals
            .iter()
            .filter_map(|id| wellen::SignalRef::from_index(id.index()))
            .collect();
        self.source
            .load_signals(&refs, &self.hierarchy, true)
            .into_iter()
            .map(|signal| {
                let id = SignalId(signal.signal_ref().index() as u32);
                let data: Arc<dyn SignalData> = Arc::new(WellenSignal {
                    signal,
                    time_table: self.time_table.clone(),
                });
                (id, data)
            })
            .collect()
    }
}

struct WellenSignal {
    signal: wellen::Signal,
    time_table: Arc<[Time]>,
}

impl SignalData for WellenSignal {
    fn change_count(&self) -> usize {
        self.signal.time_indices().len()
    }

    fn time_at(&self, k: usize) -> Time {
        self.time_table[self.signal.time_indices()[k] as usize]
    }

    fn value(&self, k: usize) -> Value<'_> {
        match self.signal.data().get_value_at(k) {
            wellen::SignalValueRef::Event => Value::Event,
            wellen::SignalValueRef::Real(v) => Value::Real(v),
            wellen::SignalValueRef::String(s) => Value::Str(Cow::Borrowed(s)),
            wellen::SignalValueRef::BitVec(bv) => match bv.be_bytes() {
                Some(bytes) => Value::Bits(Bits::from_be_bytes(bv.width(), bytes)),
                None => Value::Bits(Bits::Logic(Cow::Owned(
                    bv.iter_msb_to_lsb().map(|b| Logic::from_char(b.as_ascii())).collect(),
                ))),
            },
        }
    }

    fn change_at(&self, t: Time) -> Option<usize> {
        // Two binary searches over plain slices beat the generic one, which
        // goes through two indirections per probe.
        let ti = self.time_table.partition_point(|&x| x <= t);
        let idx = ti.checked_sub(1)? as u32;
        let k = self.signal.time_indices().partition_point(|&i| i <= idx);
        k.checked_sub(1)
    }
}

fn convert_timescale(ts: wellen::Timescale) -> Option<Timescale> {
    use wellen::TimescaleUnit as U;
    let unit = match ts.unit {
        U::ZeptoSeconds => TimeUnit::Zs,
        U::AttoSeconds => TimeUnit::As,
        U::FemtoSeconds => TimeUnit::Fs,
        U::PicoSeconds => TimeUnit::Ps,
        U::NanoSeconds => TimeUnit::Ns,
        U::MicroSeconds => TimeUnit::Us,
        U::MilliSeconds => TimeUnit::Ms,
        U::Seconds => TimeUnit::S,
        U::Unknown => return None,
    };
    Some(Timescale {
        factor: ts.factor,
        unit,
    })
}

fn convert_hierarchy(h: &wellen::Hierarchy) -> Hierarchy {
    let mut b = HierarchyBuilder::new();
    for item in h.items() {
        visit(h, &mut b, item);
    }
    b.finish()
}

fn visit(h: &wellen::Hierarchy, b: &mut HierarchyBuilder, item: wellen::ItemRef) {
    match item {
        wellen::ItemRef::Scope(s) => {
            let scope = &h[s];
            b.push_scope(scope.name(h), scope_kind(scope.scope_type()));
            for child in scope.items(h) {
                visit(h, b, child);
            }
            b.pop_scope();
        }
        wellen::ItemRef::Var(v) => {
            let var = &h[v];
            let kind = var_kind(var.var_type());
            let encoding = match var.signal_encoding(h) {
                _ if kind == VarKind::Event => Encoding::Event,
                wellen::SignalEncoding::BitVector(w) => Encoding::Bits(w),
                wellen::SignalEncoding::Real => Encoding::Real,
                wellen::SignalEncoding::String => Encoding::String,
            };
            let enum_map = var.enum_type(h).map(|(name, literals)| {
                Arc::new(EnumMap {
                    name: name.to_string(),
                    literals: literals
                        .into_iter()
                        .map(|(bits, name)| (bits.to_string(), name.to_string()))
                        .collect(),
                })
            });
            b.add_var(Var {
                name: Arc::from(var.name(h)),
                scope: None,
                kind,
                direction: direction(var.direction()),
                encoding,
                range: var.index().map(|i| (i.msb(), i.lsb())),
                signal: SignalId(var.signal_ref().index() as u32),
                enum_map,
            });
        }
    }
}

fn scope_kind(t: wellen::ScopeType) -> ScopeKind {
    use wellen::ScopeType as S;
    match t {
        S::Module | S::VhdlArchitecture => ScopeKind::Module,
        S::Task | S::VhdlProcedure => ScopeKind::Task,
        S::Function | S::VhdlFunction => ScopeKind::Function,
        S::Begin | S::VhdlBlock | S::VhdlProcess => ScopeKind::Begin,
        S::Fork => ScopeKind::Fork,
        S::Generate | S::VhdlForGenerate | S::VhdlIfGenerate | S::VhdlGenerate => ScopeKind::Generate,
        S::Struct | S::VhdlRecord => ScopeKind::Struct,
        S::Union => ScopeKind::Union,
        S::Class => ScopeKind::Class,
        S::Interface => ScopeKind::Interface,
        S::Package | S::VhdlPackage => ScopeKind::Package,
        S::Program => ScopeKind::Program,
        S::SvArray | S::VhdlArray => ScopeKind::Array,
        _ => ScopeKind::Other,
    }
}

fn var_kind(t: wellen::VarType) -> VarKind {
    use wellen::VarType as V;
    match t {
        V::Wire
        | V::Tri
        | V::TriAnd
        | V::TriOr
        | V::TriReg
        | V::Tri0
        | V::Tri1
        | V::WAnd
        | V::WOr
        | V::Supply0
        | V::Supply1
        | V::Port => VarKind::Wire,
        V::Reg => VarKind::Reg,
        V::Logic | V::StdLogic | V::StdLogicVector | V::StdULogic | V::StdULogicVector => VarKind::Logic,
        V::Bit | V::BitVector | V::Boolean => VarKind::Bit,
        V::Integer | V::Int | V::ShortInt | V::LongInt | V::Byte => VarKind::Integer,
        V::Real | V::RealTime | V::ShortReal => VarKind::Real,
        V::Parameter | V::RealParameter => VarKind::Parameter,
        V::Event | V::EventParameter => VarKind::Event,
        V::String => VarKind::String,
        V::Enum => VarKind::Enum,
        V::Time => VarKind::Time,
        _ => VarKind::Other,
    }
}

fn direction(d: wellen::VarDirection) -> Direction {
    use wellen::VarDirection as D;
    match d {
        D::Unknown | D::Implicit => Direction::Unknown,
        D::Input => Direction::Input,
        D::Output => Direction::Output,
        D::InOut => Direction::InOut,
        _ => Direction::Other,
    }
}
