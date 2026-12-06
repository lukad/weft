//! Derived signals: signals Weft computes from the waveform's own, such as
//! the transfers of a valid/ready handshake.
//!
//! A [`DecoderSpec`] names a decoder kind, binds its input ports to signals
//! by path and sets its parameters. Running it gives one [`DerivedSignal`]
//! per output. Rows show an output by its path, `@name.output`, so a view
//! keeps it across reloads as it keeps file signals by theirs.
//!
//! Derived signals hold their changes in memory. Reading them costs what
//! reading a loaded file signal costs, so they draw on the same hot path.

mod handshake;
mod i2c;
pub mod program;
mod spi;
mod uart;

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::filter::FilterSpec;
use crate::model::{Encoding, Hierarchy, ScopeId, SignalId, Time, Timescale, VarId};
use crate::source::{SignalData, Waveform};
use crate::value::{Bits, Logic, Value};

/// What starts the path of a derived signal.
pub const PREFIX: char = '@';

/// The kind of a decoder that is a program, see [`program`].
pub const PROGRAM: &str = "program";

/// The path rows know an output by.
pub fn path(decoder: &str, output: &str) -> String {
    format!("{PREFIX}{decoder}.{output}")
}

/// The decoder and output a derived signal path names, or `None` for the
/// path of a file signal.
pub fn split_path(path: &str) -> Option<(&str, &str)> {
    path.strip_prefix(PREFIX)?.split_once('.')
}

pub fn is_derived_path(path: &str) -> bool {
    path.starts_with(PREFIX)
}

/// Whether `name` can name a decoder: letters, digits, `_` and `-`, so its
/// paths read as one word and globs over them work.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

/// A parameter's value as a view file holds it. A number with a fraction
/// reads as text, so `stop = 1.5` names the choice `1.5` as `stop = 2`
/// names `2`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub enum ParamValue {
    Bool(bool),
    Int(i64),
    Str(String),
}

impl<'de> Deserialize<'de> for ParamValue {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{Error, Unexpected, Visitor};

        struct V;

        impl Visitor<'_> for V {
            type Value = ParamValue;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a number, true or false, or text")
            }

            fn visit_bool<E: Error>(self, b: bool) -> std::result::Result<ParamValue, E> {
                Ok(ParamValue::Bool(b))
            }

            fn visit_i64<E: Error>(self, n: i64) -> std::result::Result<ParamValue, E> {
                Ok(ParamValue::Int(n))
            }

            fn visit_u64<E: Error>(self, n: u64) -> std::result::Result<ParamValue, E> {
                i64::try_from(n)
                    .map(ParamValue::Int)
                    .map_err(|_| E::invalid_value(Unexpected::Unsigned(n), &self))
            }

            fn visit_f64<E: Error>(self, x: f64) -> std::result::Result<ParamValue, E> {
                Ok(ParamValue::Str(x.to_string()))
            }

            fn visit_str<E: Error>(self, s: &str) -> std::result::Result<ParamValue, E> {
                Ok(ParamValue::Str(s.to_string()))
            }
        }

        d.deserialize_any(V)
    }
}

impl ParamValue {
    /// A setting typed as text: a whole number, true or false, or text.
    pub fn parse(text: &str) -> Self {
        if let Ok(n) = text.parse() {
            ParamValue::Int(n)
        } else if let Ok(b) = text.parse() {
            ParamValue::Bool(b)
        } else {
            ParamValue::Str(text.to_string())
        }
    }
}

impl std::fmt::Display for ParamValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParamValue::Bool(b) => b.fmt(f),
            ParamValue::Int(n) => n.fmt(f),
            ParamValue::Str(s) => s.fmt(f),
        }
    }
}

/// A decoder in a view: its kind, the signals on its inputs and its settings.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DecoderSpec {
    /// Unique in the view. Its outputs are at `@name.output`.
    pub name: String,
    /// The [`DecoderKind::key`] of the decoder, or [`PROGRAM`].
    pub kind: String,
    /// The program of a decoder of the kind [`PROGRAM`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<FilterSpec>,
    /// Signal paths by input port.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// Parameter values by name. A parameter left out takes its default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, ParamValue>,
}

impl DecoderSpec {
    pub fn kind(&self) -> Option<&'static dyn DecoderKind> {
        kind(&self.kind)
    }

    pub fn is_program(&self) -> bool {
        self.kind == PROGRAM
    }

    /// The value of a choice parameter, or its default.
    pub fn choice(&self, param: &Param) -> &str {
        let ParamKind::Choice(choices) = param.kind else {
            return "";
        };
        self.params
            .get(param.name)
            .and_then(|v| choice_key(choices, v))
            .or_else(|| choices.first().map(|c| c.key))
            .unwrap_or("")
    }

    /// The value of a number parameter, or its default.
    pub fn number(&self, param: &Param) -> i64 {
        let ParamKind::Number { default, min, max, .. } = param.kind else {
            return 0;
        };
        match self.params.get(param.name) {
            Some(ParamValue::Int(n)) if (min..=max).contains(n) => *n,
            _ => default,
        }
    }
}

/// What an input port takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortKind {
    /// A one bit signal.
    Bit,
    /// A bit vector of any width, one bit included.
    Bits,
}

impl PortKind {
    pub fn accepts(self, encoding: Encoding) -> bool {
        match self {
            PortKind::Bit => encoding == Encoding::Bits(1),
            PortKind::Bits => matches!(encoding, Encoding::Bits(_)),
        }
    }

    /// What the port takes, for a sentence such as "clk needs a one bit signal".
    pub fn describe(self) -> &'static str {
        match self {
            PortKind::Bit => "a one bit signal",
            PortKind::Bits => "a bit vector",
        }
    }
}

#[derive(Debug)]
pub struct Port {
    pub name: &'static str,
    pub title: &'static str,
    pub kind: PortKind,
    pub optional: bool,
    /// Signal names that suggest the port, lowercase, for filling the
    /// inputs in from the selected rows.
    pub hints: &'static [&'static str],
}

#[derive(Debug)]
pub struct Choice {
    pub key: &'static str,
    pub title: &'static str,
}

#[derive(Debug)]
pub struct Param {
    pub name: &'static str,
    pub title: &'static str,
    pub kind: ParamKind,
}

#[derive(Debug)]
pub enum ParamKind {
    /// One of a fixed set of values. The first is the default.
    Choice(&'static [Choice]),
    /// A whole number from `min` to `max`. `unit` follows it in the dialog.
    Number {
        default: i64,
        min: i64,
        max: i64,
        unit: &'static str,
    },
}

impl Param {
    /// Whether `value` is a value this parameter takes, and if not, why.
    fn check(&self, value: &ParamValue) -> Result<()> {
        match self.kind {
            ParamKind::Choice(choices) => {
                if choice_key(choices, value).is_none() {
                    let keys: Vec<&str> = choices.iter().map(|c| c.key).collect();
                    bail!("{} has to be one of {}", self.name, keys.join(", "));
                }
            }
            ParamKind::Number { min, max, .. } => {
                if !matches!(value, ParamValue::Int(n) if (min..=max).contains(n)) {
                    bail!("{} has to be a whole number from {min} to {max}", self.name);
                }
            }
        }
        Ok(())
    }
}

/// The choice `value` names. A number names the choice it is written as,
/// as SPI mode 3 is `3` in TOML and on the command line, not `"3"`.
fn choice_key(choices: &[Choice], value: &ParamValue) -> Option<&'static str> {
    let text = match value {
        ParamValue::Str(s) => s.clone(),
        ParamValue::Int(n) => n.to_string(),
        ParamValue::Bool(_) => return None,
    };
    choices.iter().find(|c| c.key == text).map(|c| c.key)
}

/// What a decoder knows of the file's time while it runs.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// The waveform's last time.
    pub end: Time,
    pub timescale: Timescale,
}

impl Timing {
    /// How many ticks `seconds` last, as a fraction.
    pub fn ticks(&self, seconds: f64) -> f64 {
        let tick = self.timescale.factor as f64 * 10f64.powi(self.timescale.unit.exponent());
        seconds / tick
    }
}

/// One output of a decoder, as rows show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDesc {
    pub name: &'static str,
    pub encoding: Encoding,
}

/// A bound input while a decoder runs.
pub struct Input<'a> {
    pub encoding: Encoding,
    pub data: &'a dyn SignalData,
}

/// A kind of decoder.
pub trait DecoderKind: Sync {
    /// The name view files use, such as `handshake`.
    fn key(&self) -> &'static str;
    fn title(&self) -> &'static str;
    /// One sentence on what it finds.
    fn summary(&self) -> &'static str;
    fn ports(&self) -> &'static [Port];
    fn params(&self) -> &'static [Param];
    /// Checks a binding beyond what each port takes on its own, such as
    /// one of two optional ports being needed. The error is for the user.
    fn check(&self, _inputs: &BTreeMap<&str, Encoding>) -> Result<()> {
        Ok(())
    }
    /// The outputs of `spec` for inputs of these encodings, by port.
    /// Unbound optional ports are missing from `inputs`.
    fn outputs(&self, spec: &DecoderSpec, inputs: &BTreeMap<&str, Encoding>) -> Vec<OutputDesc>;
    /// Finds the outputs' changes, in the order `outputs` gives them. Gives
    /// up with an error once `cancel` is set.
    fn run(
        &self,
        spec: &DecoderSpec,
        inputs: &BTreeMap<&str, Input>,
        timing: Timing,
        cancel: &AtomicBool,
    ) -> Result<Vec<DerivedSignal>>;
}

/// Every decoder kind, in menu order.
pub fn kinds() -> &'static [&'static dyn DecoderKind] {
    &[&handshake::Handshake, &uart::Uart, &spi::Spi, &i2c::I2c]
}

/// The built-in kinds with their inputs and settings, as `weft decode
/// --list` prints them.
pub fn describe_kinds() -> String {
    let mut out = String::new();
    for k in kinds() {
        out.push_str(&format!("{:<11}{}\n", k.key(), k.summary()));
        let ports: Vec<String> = k
            .ports()
            .iter()
            .map(|p| {
                if p.optional {
                    format!("[{}]", p.name)
                } else {
                    p.name.to_string()
                }
            })
            .collect();
        out.push_str(&format!("  {:<15}{}\n", "inputs", ports.join(" ")));
        for param in k.params() {
            let values = match param.kind {
                ParamKind::Choice(choices) => {
                    let keys: Vec<&str> = choices.iter().map(|c| c.key).collect();
                    format!("{}, default {}", keys.join(" | "), keys[0])
                }
                ParamKind::Number {
                    default,
                    min,
                    max,
                    unit,
                } => {
                    let unit = if unit.is_empty() {
                        String::new()
                    } else {
                        format!(" {unit}")
                    };
                    format!("{min} to {max}{unit}, default {default}")
                }
            };
            out.push_str(&format!("  {:<15}{values}\n", format!("-s {}=", param.name)));
        }
    }
    out.push_str(&format!(
        "{:<11}A program of yours: --run PROGRAM -i NAME=PATH... -s NAME=VALUE... -- ARGS\n",
        PROGRAM
    ));
    out.push_str("Inputs in [] are optional.\n");
    out
}

pub fn kind(key: &str) -> Option<&'static dyn DecoderKind> {
    kinds().iter().copied().find(|k| k.key() == key)
}

/// A decoder checked against a waveform's hierarchy.
#[derive(Clone, Debug)]
pub struct Bound {
    /// The input ports with their signals and paths, in port order.
    pub inputs: Vec<(String, SignalId, Encoding, String)>,
    /// The outputs. A program's are known only once it ran, and none show
    /// here.
    pub outputs: Vec<OutputDesc>,
}

impl Bound {
    pub fn output(&self, name: &str) -> Option<&OutputDesc> {
        self.outputs.iter().find(|o| o.name == name)
    }
}

/// Checks `spec` against `hierarchy`: a known kind, a valid name, every
/// required input bound to a signal of the file that fits its port, and
/// known parameters with valid values. The error is a sentence for the user.
pub fn bind(spec: &DecoderSpec, hierarchy: &Hierarchy) -> Result<Bound> {
    if !is_valid_name(&spec.name) {
        bail!(
            "\"{}\" cannot name a decoder, use letters, digits, _ and - only",
            spec.name
        );
    }
    if spec.is_program() {
        return bind_program(spec, hierarchy);
    }
    let kind = spec
        .kind()
        .ok_or_else(|| anyhow!("Weft has no decoder of the kind \"{}\"", spec.kind))?;
    let ports = kind.ports();
    if let Some(port) = spec.inputs.keys().find(|p| !ports.iter().any(|q| q.name == *p)) {
        bail!("{} decoders have no input named {port}", kind.title());
    }
    let params = kind.params();
    for (name, value) in &spec.params {
        let Some(param) = params.iter().find(|p| p.name == name) else {
            bail!("{} decoders have no setting named {name}", kind.title());
        };
        param.check(value)?;
    }
    let mut inputs = Vec::new();
    let mut encodings = BTreeMap::new();
    for port in ports {
        let path = spec.inputs.get(port.name).map(|p| p.trim()).filter(|p| !p.is_empty());
        let Some(path) = path else {
            if port.optional {
                continue;
            }
            bail!("the {} input needs a signal", port.title.to_lowercase());
        };
        let var = hierarchy
            .resolve_path(path)
            .ok_or_else(|| anyhow!("{path} is not in the file"))?;
        let var = hierarchy.var(var);
        if !port.kind.accepts(var.encoding) {
            bail!(
                "the {} input needs {}, and {path} is not one",
                port.title.to_lowercase(),
                port.kind.describe()
            );
        }
        inputs.push((port.name.to_string(), var.signal, var.encoding, path.to_string()));
        encodings.insert(port.name, var.encoding);
    }
    kind.check(&encodings)?;
    Ok(Bound {
        inputs,
        outputs: kind.outputs(spec, &encodings),
    })
}

/// Checks a program decoder: a program, and inputs with valid names on
/// signals of the file. Its settings go to it as they are.
fn bind_program(spec: &DecoderSpec, hierarchy: &Hierarchy) -> Result<Bound> {
    if spec.program.is_none() {
        bail!("a program decoder needs a program to run");
    }
    if spec.inputs.is_empty() {
        bail!("a program decoder needs a signal on at least one input");
    }
    let mut inputs = Vec::new();
    for (port, path) in &spec.inputs {
        if !is_valid_name(port) {
            bail!("\"{port}\" cannot name an input, use letters, digits, _ and - only");
        }
        let var = hierarchy
            .resolve_path(path.trim())
            .ok_or_else(|| anyhow!("{} is not in the file", path.trim()))?;
        let var = hierarchy.var(var);
        inputs.push((port.clone(), var.signal, var.encoding, path.trim().to_string()));
    }
    Ok(Bound {
        inputs,
        outputs: Vec::new(),
    })
}

/// Signals for a decoder's inputs, picked from `selected` by their names,
/// as the rows a user selected before adding a decoder. A port whose hints
/// none of them match takes the first bus left over, if it takes buses. A
/// required port still open, such as a clock nobody selects, takes a signal
/// named exactly like one of its hints from the scope of a picked signal or
/// a scope above it. Paths come back by port.
pub fn guess_inputs(kind: &dyn DecoderKind, selected: &[VarId], h: &Hierarchy) -> BTreeMap<String, String> {
    let name = |v: VarId| h.var(v).name.to_lowercase();
    let named =
        |n: &str, hint: &str| n == hint || n.ends_with(&format!("_{hint}")) || n.starts_with(&format!("{hint}_"));
    let fits = |port: &Port, v: VarId| port.kind.accepts(h.var(v).encoding);
    let mut picked: BTreeMap<&str, VarId> = BTreeMap::new();
    let mut used = HashSet::new();
    for port in kind.ports() {
        let found = port.hints.iter().find_map(|hint| {
            selected
                .iter()
                .copied()
                .find(|&v| !used.contains(&v) && fits(port, v) && named(&name(v), hint))
        });
        if let Some(v) = found {
            used.insert(v);
            picked.insert(port.name, v);
        }
    }
    for port in kind.ports().iter().filter(|p| p.kind == PortKind::Bits) {
        if picked.contains_key(port.name) {
            continue;
        }
        let bus = selected
            .iter()
            .copied()
            .find(|&v| !used.contains(&v) && matches!(h.var(v).encoding, Encoding::Bits(w) if w > 1));
        if let Some(v) = bus {
            used.insert(v);
            picked.insert(port.name, v);
        }
    }
    // Scopes of what was picked, innermost first, then the ones above.
    let mut scopes: Vec<ScopeId> = Vec::new();
    for v in picked.values().chain(selected) {
        let mut scope = h.var(*v).scope;
        while let Some(s) = scope {
            if !scopes.contains(&s) {
                scopes.push(s);
            }
            scope = h.scope(s).parent;
        }
    }
    for port in kind.ports().iter().filter(|p| !p.optional) {
        if picked.contains_key(port.name) {
            continue;
        }
        let found = scopes.iter().find_map(|&s| {
            port.hints.iter().find_map(|hint| {
                h.scope(s)
                    .vars
                    .iter()
                    .copied()
                    .find(|&v| fits(port, v) && name(v) == *hint)
            })
        });
        if let Some(v) = found {
            picked.insert(port.name, v);
        }
    }
    picked
        .into_iter()
        .map(|(port, v)| (port.to_string(), h.var_path(v)))
        .collect()
}

/// One output of a run.
#[derive(Clone, Debug)]
pub struct DerivedOutput {
    pub name: String,
    pub encoding: Encoding,
    pub signal: Arc<DerivedSignal>,
}

/// Runs a decoder over a loaded waveform. Blocks: it loads the inputs and
/// walks their changes, or runs a program over them, so call it off the UI
/// thread. `waveform` is the file, which a program learns. The outputs come
/// back in their order. Gives up with an error once `cancel` is set.
pub fn run(
    spec: &DecoderSpec,
    wave: &Waveform,
    waveform: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<Vec<DerivedOutput>> {
    let bound = bind(spec, &wave.hierarchy)?;
    let ids: Vec<SignalId> = bound.inputs.iter().map(|(_, id, _, _)| *id).collect();
    wave.ensure_loaded(&ids);
    if wave.source_changed() {
        bail!("the file changed while its signals were read");
    }
    let data: Vec<Arc<dyn SignalData>> = ids
        .iter()
        .map(|&id| wave.signal(id).ok_or_else(|| anyhow!("a signal could not be read")))
        .collect::<Result<_>>()?;
    let timing = Timing {
        end: wave.end_time(),
        timescale: wave.timescale(),
    };
    if let Some(program) = &spec.program {
        let inputs: Vec<program::ProgramInput> = bound
            .inputs
            .iter()
            .zip(&data)
            .map(|((port, _, encoding, path), data)| program::ProgramInput {
                port,
                path: path.clone(),
                input: Input {
                    encoding: *encoding,
                    data: data.as_ref(),
                },
            })
            .collect();
        let outputs = program::run(spec, program, &inputs, timing, waveform, cancel)?;
        return Ok(outputs
            .into_iter()
            .map(|o| DerivedOutput {
                name: o.name,
                encoding: o.encoding,
                signal: Arc::new(o.signal),
            })
            .collect());
    }
    let kind = spec.kind().expect("bind checked the kind");
    let inputs: BTreeMap<&str, Input> = bound
        .inputs
        .iter()
        .zip(&data)
        .map(|((port, _, encoding, _), data)| {
            (
                port.as_str(),
                Input {
                    encoding: *encoding,
                    data: data.as_ref(),
                },
            )
        })
        .collect();
    let signals = kind.run(spec, &inputs, timing, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        bail!("stopped");
    }
    debug_assert_eq!(signals.len(), bound.outputs.len());
    Ok(bound
        .outputs
        .iter()
        .zip(signals)
        .map(|(o, s)| DerivedOutput {
            name: o.name.to_string(),
            encoding: o.encoding,
            signal: Arc::new(s),
        })
        .collect())
}

/// A signal a decoder computed. Equal values share one copy, so a value
/// that repeats a million times is stored once.
#[derive(Debug, Default)]
pub struct DerivedSignal {
    times: Vec<Time>,
    values: Vec<u32>,
    table: Vec<Value<'static>>,
}

impl SignalData for DerivedSignal {
    fn change_count(&self) -> usize {
        self.times.len()
    }

    fn time_at(&self, k: usize) -> Time {
        self.times[k]
    }

    fn value(&self, k: usize) -> Value<'_> {
        self.table[self.values[k] as usize].borrowed()
    }

    fn change_at(&self, t: Time) -> Option<usize> {
        self.times.partition_point(|&x| x <= t).checked_sub(1)
    }
}

/// Collects the changes of a [`DerivedSignal`] in time order.
#[derive(Default)]
pub struct DerivedBuilder {
    signal: DerivedSignal,
    /// The table entry of each value by the value's hash. Only the table
    /// holds values, so a value costs the index a few bytes, however wide.
    index: HashMap<u64, u32>,
    /// Entries whose hash an earlier, different value took in `index`.
    collided: HashMap<u64, Vec<u32>>,
}

/// A hash of `value` that values [`same`] calls equal share.
fn hash(value: &Value) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    match value {
        Value::Bits(Bits::Word { width, value }) => (0u8, width, value).hash(&mut h),
        Value::Bits(Bits::Packed { width, bytes }) => (1u8, width, bytes).hash(&mut h),
        Value::Bits(Bits::Logic(bits)) => (2u8, bits).hash(&mut h),
        Value::Real(v) => (3u8, v.to_bits()).hash(&mut h),
        Value::Str(s) => (4u8, s).hash(&mut h),
        Value::Event => 5u8.hash(&mut h),
        Value::Gap => 6u8.hash(&mut h),
    }
    h.finish()
}

/// Whether two values can share a table entry: equal, and reals equal to
/// the bit, so 0 and -0 keep their own.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Real(x), Value::Real(y)) => x.to_bits() == y.to_bits(),
        _ => a == b,
    }
}

impl DerivedBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a change at `t`, which must not be before the last one. A
    /// change at the time of the last one takes its place.
    pub fn push(&mut self, t: Time, value: Value) {
        let s = &mut self.signal;
        if let Some(&last) = s.times.last() {
            debug_assert!(t >= last, "changes come in time order");
            if t == last {
                s.times.pop();
                s.values.pop();
            }
        }
        let ix = self.intern(hash(&value), value);
        let s = &mut self.signal;
        s.times.push(t);
        s.values.push(ix);
    }

    /// The table entry of `value`, whose hash is `h`, added if it is new.
    fn intern(&mut self, h: u64, value: Value) -> u32 {
        let table = &mut self.signal.table;
        let next = table.len() as u32;
        match self.index.entry(h) {
            Entry::Vacant(e) => {
                e.insert(next);
            }
            Entry::Occupied(e) => {
                let first = *e.get();
                if same(&table[first as usize], &value) {
                    return first;
                }
                let more = self.collided.entry(h).or_default();
                if let Some(&ix) = more.iter().find(|&&ix| same(&table[ix as usize], &value)) {
                    return ix;
                }
                more.push(next);
            }
        }
        table.push(value.into_owned());
        next
    }

    /// Bytes the index takes beyond the table, about.
    #[cfg(test)]
    fn index_bytes(&self) -> usize {
        let entry = std::mem::size_of::<(u64, u32)>() + 1;
        let lists: usize = self.collided.values().map(|v| v.capacity() * 4).sum();
        self.index.capacity() * entry + self.collided.capacity() * (entry + 24) + lists
    }

    pub fn len(&self) -> usize {
        self.signal.times.len()
    }

    /// The time of the last change, before which no change can go.
    pub fn last_time(&self) -> Option<Time> {
        self.signal.times.last().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.signal.times.is_empty()
    }

    pub fn finish(mut self) -> DerivedSignal {
        self.signal.times.shrink_to_fit();
        self.signal.values.shrink_to_fit();
        self.signal
    }
}

/// Reads a signal's values just before a run of rising times, as a flip
/// flop samples its inputs at a clock edge: a change at the edge's own time
/// comes too late for it. Searches forward from the last answer, so a walk
/// over the whole signal costs about one pass.
pub struct Sampler<'a> {
    signal: &'a dyn SignalData,
    k: usize,
}

impl<'a> Sampler<'a> {
    pub fn new(signal: &'a dyn SignalData) -> Self {
        Self { signal, k: 0 }
    }

    /// The value in effect just before `t`, if there is one. `t` must not
    /// go back from one call to the next.
    pub fn before(&mut self, t: Time) -> Option<Value<'a>> {
        if t == 0 || self.signal.change_count() == 0 {
            return None;
        }
        let k = crate::query::change_at_from(self.signal, t - 1, self.k);
        if self.signal.time_at(k) >= t {
            return None;
        }
        self.k = k;
        Some(self.signal.value(k))
    }

    /// The one bit value just before `t`, x when there is none.
    pub fn level_before(&mut self, t: Time) -> Logic {
        self.before(t).and_then(|v| v.as_logic()).unwrap_or(Logic::X)
    }
}

/// A bit vector from bits read most significant first. Known bits make a
/// word. Any unknown bit keeps them all as logic levels, so it shows as x.
pub fn bits_value(bits: &[Logic]) -> Value<'static> {
    let known: Option<Vec<bool>> = bits.iter().map(|b| b.as_bool()).collect();
    match known {
        Some(known) if known.len() <= 128 => Value::Bits(Bits::Word {
            width: known.len() as u32,
            value: known.iter().fold(0u128, |acc, &b| (acc << 1) | b as u128),
        }),
        _ => Value::Bits(Bits::Logic(bits.to_vec().into())),
    }
}

/// Signals and timing for decoder tests.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::model::TimeUnit;

    /// A signal from its changes.
    pub struct Changes(pub Vec<(Time, Value<'static>)>);

    impl SignalData for Changes {
        fn change_count(&self) -> usize {
            self.0.len()
        }
        fn time_at(&self, k: usize) -> Time {
            self.0[k].0
        }
        fn value(&self, k: usize) -> Value<'_> {
            self.0[k].1.borrowed()
        }
    }

    /// A one bit value from `0`, `1`, `x` and the like.
    pub fn bit(c: char) -> Value<'static> {
        Value::Bits(Bits::from_str_msb(&c.to_string()))
    }

    /// A one bit signal from levels, one per `step` ticks from 0.
    pub fn levels(levels: &str, step: Time) -> Changes {
        Changes(
            levels
                .chars()
                .enumerate()
                .map(|(i, c)| (i as Time * step, bit(c)))
                .collect(),
        )
    }

    /// A one bit signal that changes to each level at its time.
    pub fn wave(changes: &[(Time, char)]) -> Changes {
        Changes(changes.iter().map(|&(t, c)| (t, bit(c))).collect())
    }

    /// Timing of a file in nanoseconds that ends at `end`.
    pub fn timing(end: Time) -> Timing {
        Timing {
            end,
            timescale: Timescale {
                factor: 1,
                unit: TimeUnit::Ns,
            },
        }
    }

    pub fn word(width: u32, value: u128) -> Value<'static> {
        Value::Bits(Bits::Word { width, value })
    }

    /// The changes of a derived signal, to compare in tests.
    pub fn changes(s: &DerivedSignal) -> Vec<(Time, Value<'_>)> {
        (0..s.change_count()).map(|k| (s.time_at(k), s.value(k))).collect()
    }

    /// One bit inputs by port, and bit vectors where `widths` says.
    pub fn inputs<'a>(signals: &[(&'a str, &'a Changes)], widths: &[(&str, u32)]) -> BTreeMap<&'a str, Input<'a>> {
        signals
            .iter()
            .map(|&(port, data)| {
                let width = widths.iter().find(|(p, _)| *p == port).map_or(1, |(_, w)| *w);
                (
                    port,
                    Input {
                        encoding: Encoding::Bits(width),
                        data,
                    },
                )
            })
            .collect()
    }

    /// A spec of `kind` with these settings.
    pub fn spec(kind: &str, params: &[(&str, ParamValue)]) -> DecoderSpec {
        DecoderSpec {
            name: "d".into(),
            kind: kind.into(),
            program: None,
            inputs: BTreeMap::new(),
            params: params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{HierarchyBuilder, ScopeKind, Var, VarKind};

    #[test]
    fn paths_name_a_decoder_and_an_output() {
        assert_eq!(path("axi_aw", "transfer"), "@axi_aw.transfer");
        assert_eq!(split_path("@axi_aw.transfer"), Some(("axi_aw", "transfer")));
        assert_eq!(split_path("top.cpu.pc"), None);
        assert_eq!(split_path("@nodot"), None);
        assert!(is_derived_path("@a.b"));
        assert!(!is_derived_path("top.a"));
        assert!(is_valid_name("hs_1-a"));
        assert!(!is_valid_name("a.b"));
        assert!(!is_valid_name("a b"));
        assert!(!is_valid_name(""));
    }

    #[test]
    fn a_number_names_the_choice_it_is_written_as() {
        let choices = &[Choice { key: "1", title: "1" }, Choice { key: "2", title: "2" }];
        let param = Param {
            name: "stop",
            title: "Stop Bits",
            kind: ParamKind::Choice(choices),
        };
        let mut spec = testing::spec("uart", &[("stop", ParamValue::Int(2))]);
        assert!(param.check(&ParamValue::Int(2)).is_ok());
        assert_eq!(spec.choice(&param), "2");
        assert!(param.check(&ParamValue::Int(3)).is_err());
        spec.params.insert("stop".into(), ParamValue::Bool(true));
        assert!(param.check(&ParamValue::Bool(true)).is_err());
        assert_eq!(spec.choice(&param), "1", "the first is the default");
    }

    #[test]
    fn equal_values_share_a_copy_and_a_change_at_the_same_time_wins() {
        let mut b = DerivedBuilder::new();
        let word = |v| Value::Bits(Bits::Word { width: 8, value: v });
        b.push(0, Value::Gap);
        b.push(5, word(3));
        b.push(10, word(3));
        b.push(10, word(4));
        b.push(20, Value::Gap);
        let s = b.finish();
        assert_eq!(s.change_count(), 4);
        assert_eq!(s.table.len(), 3, "gap, 3 and 4");
        assert_eq!(s.value(2), word(4));
        assert_eq!(s.value_at(12), Some(word(4)));
        assert_eq!(s.value_at(25), Some(Value::Gap));
        assert_eq!(s.change_at(4), Some(0));
        let logic = Value::Bits(Bits::from_str_msb("1x"));
        let mut b = DerivedBuilder::new();
        b.push(0, logic.clone());
        b.push(1, logic.clone());
        assert_eq!(b.finish().table.len(), 1);
    }

    #[test]
    fn wide_and_unknown_values_share_a_copy_and_the_index_stays_small() {
        let wide = |n: u32| {
            let mut bytes = vec![0xa5; 64];
            bytes[60..].copy_from_slice(&n.to_be_bytes());
            Value::Bits(Bits::Packed {
                width: 512,
                bytes: bytes.into(),
            })
        };
        let unknown = |n: u32| {
            let mut bits = vec![Logic::Z; 512];
            bits[0] = Logic::X;
            bits[480..].iter_mut().enumerate().for_each(|(i, b)| {
                *b = if n >> (31 - i) & 1 == 1 {
                    Logic::One
                } else {
                    Logic::Zero
                };
            });
            Value::Bits(Bits::Logic(bits.into()))
        };
        let real = |v: f64| Value::Real(v);
        let mut b = DerivedBuilder::new();
        let list = [
            wide(1),
            unknown(1),
            wide(2),
            wide(1),
            unknown(1),
            real(0.0),
            real(-0.0),
            wide(2),
        ];
        for (t, v) in list.iter().enumerate() {
            b.push(t as Time, v.clone());
        }
        let s = b.finish();
        assert_eq!(s.table.len(), 5, "wide 1 and 2, unknown 1, 0 and -0");
        for (k, v) in list.iter().enumerate() {
            assert!(same(&s.value(k), v), "{k}");
        }

        // Every 512 bit beat unique: the index takes less than the values.
        let mut b = DerivedBuilder::new();
        for n in 0..1000 {
            b.push(Time::from(2 * n), wide(n));
            b.push(Time::from(2 * n + 1), unknown(n));
        }
        assert!(b.index_bytes() < 2000 * 64, "{} bytes", b.index_bytes());
        let s = b.finish();
        assert_eq!(s.table.len(), 2000);
        assert_eq!(s.value(1998), wide(999));
        assert_eq!(s.value(1999), unknown(999));
    }

    #[test]
    fn values_with_the_same_hash_keep_their_own_entries() {
        let (a, c) = (
            Value::Bits(Bits::from_str_msb("0x")),
            Value::Bits(Bits::from_str_msb("x0")),
        );
        let mut b = DerivedBuilder::new();
        assert_eq!(b.intern(7, a.clone()), 0);
        assert_eq!(b.intern(7, c.clone()), 1);
        assert_eq!(b.intern(7, Value::Gap), 2);
        assert_eq!(b.intern(7, c.clone()), 1);
        assert_eq!(b.intern(7, a.clone()), 0);
        assert_eq!(b.intern(7, Value::Gap), 2);
        assert_eq!(b.signal.table, [a, c, Value::Gap]);
    }

    struct Changes(Vec<(Time, Value<'static>)>);

    impl SignalData for Changes {
        fn change_count(&self) -> usize {
            self.0.len()
        }
        fn time_at(&self, k: usize) -> Time {
            self.0[k].0
        }
        fn value(&self, k: usize) -> Value<'_> {
            self.0[k].1.borrowed()
        }
    }

    fn bit(b: bool) -> Value<'static> {
        Value::Bits(Bits::Word {
            width: 1,
            value: b as u128,
        })
    }

    #[test]
    fn a_sampler_reads_the_value_before_the_time() {
        let s = Changes(vec![(0, bit(false)), (10, bit(true)), (20, bit(false))]);
        let mut sampler = Sampler::new(&s);
        assert_eq!(sampler.before(0), None, "nothing comes before the start");
        assert_eq!(
            sampler.level_before(10),
            Logic::Zero,
            "the change at 10 is too late for 10"
        );
        assert_eq!(sampler.level_before(11), Logic::One);
        assert_eq!(sampler.level_before(20), Logic::One);
        assert_eq!(sampler.level_before(21), Logic::Zero);
        let late = Changes(vec![(5, bit(true))]);
        assert_eq!(Sampler::new(&late).before(5), None);
    }

    #[test]
    fn inputs_are_guessed_from_names_and_the_clock_from_the_scope() {
        let mut b = HierarchyBuilder::new();
        let add = |b: &mut HierarchyBuilder, name: &str, width: u32| {
            b.add_var(Var {
                name: name.into(),
                scope: None,
                kind: VarKind::Wire,
                direction: crate::model::Direction::Unknown,
                encoding: Encoding::Bits(width),
                range: (width > 1).then_some((width as i64 - 1, 0)),
                signal: SignalId(0),
                enum_map: None,
            })
        };
        b.push_scope("top", ScopeKind::Module);
        add(&mut b, "clk", 1);
        b.push_scope("dma", ScopeKind::Module);
        let valid = add(&mut b, "m_axis_tvalid", 1);
        let ready = add(&mut b, "m_axis_tready", 1);
        let data = add(&mut b, "m_axis_tdata", 32);
        let other = add(&mut b, "count", 8);
        b.pop_scope();
        b.pop_scope();
        let h = b.finish();
        let kind = &handshake::Handshake;
        let guess = guess_inputs(kind, &[data, ready, valid], &h);
        assert_eq!(guess.get("valid").map(String::as_str), Some("top.dma.m_axis_tvalid"));
        assert_eq!(guess.get("ready").map(String::as_str), Some("top.dma.m_axis_tready"));
        assert_eq!(
            guess.get("data").map(String::as_str),
            Some("top.dma.m_axis_tdata[31:0]")
        );
        assert_eq!(
            guess.get("clk").map(String::as_str),
            Some("top.clk"),
            "found above the selection"
        );
        // A bus without a telling name still lands on data. Nothing names a valid.
        let guess = guess_inputs(kind, &[other], &h);
        assert_eq!(guess.get("data").map(String::as_str), Some("top.dma.count[7:0]"));
        assert_eq!(guess.get("valid"), None);
        assert_eq!(guess.get("clk").map(String::as_str), Some("top.clk"));
    }

    fn hierarchy() -> Hierarchy {
        let mut b = HierarchyBuilder::new();
        b.push_scope("top", ScopeKind::Module);
        for (i, (name, width)) in [("clk", 1), ("valid", 1), ("ready", 1), ("data", 8)]
            .into_iter()
            .enumerate()
        {
            b.add_var(Var {
                name: name.into(),
                scope: None,
                kind: VarKind::Wire,
                direction: crate::model::Direction::Unknown,
                encoding: Encoding::Bits(width),
                range: (width > 1).then_some((width as i64 - 1, 0)),
                signal: SignalId(i as u32),
                enum_map: None,
            });
        }
        b.pop_scope();
        b.finish()
    }

    fn spec(inputs: &[(&str, &str)]) -> DecoderSpec {
        DecoderSpec {
            name: "hs".into(),
            kind: "handshake".into(),
            program: None,
            inputs: inputs.iter().map(|(p, s)| (p.to_string(), s.to_string())).collect(),
            params: BTreeMap::new(),
        }
    }

    fn error(spec: &DecoderSpec) -> String {
        bind(spec, &hierarchy()).unwrap_err().to_string()
    }

    #[test]
    fn binding_checks_kind_name_inputs_and_settings() {
        let h = hierarchy();
        let ok = spec(&[("clk", "top.clk"), ("valid", "top.valid"), ("data", "top.data[7:0]")]);
        let bound = bind(&ok, &h).unwrap();
        assert_eq!(bound.inputs.len(), 3);
        assert_eq!(
            bound.output("transfer").map(|o| o.encoding),
            Some(Encoding::Bits(8)),
            "a transfer carries the data"
        );
        assert!(bound.output("stall").is_none(), "no stalls without a ready");

        let mut unknown = ok.clone();
        unknown.kind = "uart9".into();
        assert!(error(&unknown).contains("no decoder of the kind"));
        let mut bad_name = ok.clone();
        bad_name.name = "a.b".into();
        assert!(error(&bad_name).contains("cannot name a decoder"));
        assert!(error(&spec(&[("clk", "top.clk")])).contains("valid input needs a signal"));
        assert!(error(&spec(&[("clk", "top.nope"), ("valid", "top.valid")])).contains("top.nope is not in the file"));
        assert!(error(&spec(&[("clk", "top.data[7:0]"), ("valid", "top.valid")])).contains("needs a one bit signal"));
        assert!(
            error(&spec(&[
                ("clk", "top.clk"),
                ("valid", "top.valid"),
                ("strobe", "top.ready")
            ]))
            .contains("no input named strobe")
        );
        let mut bad_edge = ok.clone();
        bad_edge.params.insert("edge".into(), ParamValue::Str("both".into()));
        assert!(error(&bad_edge).contains("edge has to be one of rising, falling"));
        let mut unknown_param = ok;
        unknown_param.params.insert("baud".into(), ParamValue::Int(9600));
        assert!(error(&unknown_param).contains("no setting named baud"));

        let mut uart = spec(&[("line", "top.valid")]);
        uart.kind = "uart".into();
        assert!(bind(&uart, &h).is_ok());
        uart.params.insert("baud".into(), ParamValue::Int(0));
        assert!(error(&uart).contains("baud has to be a whole number from 1 to 1000000000"));
        uart.params.insert("baud".into(), ParamValue::Str("fast".into()));
        assert!(error(&uart).contains("baud has to be a whole number"));

        let mut spi = spec(&[("sclk", "top.clk")]);
        spi.kind = "spi".into();
        assert!(error(&spi).contains("SPI decoders need a signal on MOSI, MISO or both"));
    }

    #[test]
    fn program_decoders_take_any_inputs_and_settings() {
        let h = hierarchy();
        let mut p = spec(&[("bus", "top.data[7:0]"), ("strobe", "top.valid")]);
        p.kind = PROGRAM.into();
        assert!(error(&p).contains("needs a program to run"));
        p.program = Some(FilterSpec::new("/usr/bin/python3"));
        p.params.insert("anything".into(), ParamValue::Bool(true));
        let bound = bind(&p, &h).unwrap();
        let ports: Vec<&str> = bound.inputs.iter().map(|(port, ..)| port.as_str()).collect();
        assert_eq!(ports, ["bus", "strobe"]);
        assert!(bound.outputs.is_empty(), "known once it ran");
        p.inputs.insert("a.b".into(), "top.clk".into());
        assert!(error(&p).contains("cannot name an input"));
        p.inputs.clear();
        assert!(error(&p).contains("at least one input"));
    }

    #[test]
    fn specs_read_and_write_as_toml() {
        let mut s = spec(&[("clk", "top.clk"), ("valid", "top.valid")]);
        s.params.insert("edge".into(), ParamValue::Str("falling".into()));
        let text = toml::to_string(&s).unwrap();
        let back: DecoderSpec = toml::from_str(&text).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.choice(&handshake::Handshake.params()[0]), "falling");
    }

    #[test]
    fn a_number_with_a_fraction_names_a_choice_too() {
        let text = "name = \"u\"\nkind = \"uart\"\nparams = { stop = 1.5, baud = 9600, idle = \"low\" }\n";
        let s: DecoderSpec = toml::from_str(text).unwrap();
        assert_eq!(s.params["stop"], ParamValue::Str("1.5".into()));
        assert_eq!(s.params["baud"], ParamValue::Int(9600));
        let stop = kind("uart")
            .unwrap()
            .params()
            .iter()
            .find(|p| p.name == "stop")
            .unwrap();
        assert_eq!(s.choice(stop), "1.5");
        let two: DecoderSpec = toml::from_str("name = \"u\"\nkind = \"uart\"\nparams = { stop = 2.0 }\n").unwrap();
        assert_eq!(two.choice(stop), "2");
        let json: DecoderSpec =
            serde_json::from_str(r#"{"name": "u", "kind": "uart", "params": {"stop": 1.5}}"#).unwrap();
        assert_eq!(json.choice(stop), "1.5");
    }
}
