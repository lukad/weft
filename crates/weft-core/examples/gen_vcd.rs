//! Writes a synthetic VCD for stress testing.
//!
//! cargo run --release -p weft-core --example gen_vcd -- --vars 20000 --changes 50000000 big.vcd
//! Pass `--seed N` for different values with the same shape.
//!
//! `--analog N` adds N sine waves in an `analog` scope: buses of 8, 12 and 16
//! bits (unsigned and signed), 32 bit floats and reals, some of them damped.
//! They sample every time step, so fewer random signals give them more changes:
//! cargo run --release -p weft-core --example gen_vcd -- --vars 100 --changes 2000000 --analog 18 analog.vcd

use std::f64::consts::TAU;
use std::fs::File;
use std::io::{BufWriter, Write};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

struct Sig {
    id: String,
    width: u32,
    period: u64,
    state: u64,
}

/// What an `--analog` signal holds.
#[derive(Clone, Copy)]
enum Kind {
    Unsigned(u32),
    Signed(u32),
    F32,
    Real,
    /// A real sine that rings down over eight cycles and starts over.
    Damped,
}

impl Kind {
    const ALL: [Kind; 9] = [
        Kind::Unsigned(8),
        Kind::Signed(8),
        Kind::Unsigned(12),
        Kind::Signed(12),
        Kind::Unsigned(16),
        Kind::Signed(16),
        Kind::F32,
        Kind::Real,
        Kind::Damped,
    ];
}

/// Time steps per cycle of the `--analog` sines. The short ones are dense
/// when zoomed out.
const WAVE_PERIODS: [u64; 5] = [24, 100, 400, 1600, 6400];

struct Wave {
    id: String,
    kind: Kind,
    period: u64,
    phase: f64,
    /// The bits of the last value written, so repeated samples are skipped.
    last: Option<u64>,
}

impl Wave {
    fn width(&self) -> u32 {
        match self.kind {
            Kind::Unsigned(w) | Kind::Signed(w) => w,
            Kind::F32 => 32,
            Kind::Real | Kind::Damped => 64,
        }
    }

    fn is_real(&self) -> bool {
        matches!(self.kind, Kind::Real | Kind::Damped)
    }

    fn name(&self, index: usize) -> String {
        let (wave, kind) = match self.kind {
            Kind::Unsigned(w) => ("sine", format!("u{w}")),
            Kind::Signed(w) => ("sine", format!("s{w}")),
            Kind::F32 => ("sine", "f32".to_string()),
            Kind::Real => ("sine", "real".to_string()),
            Kind::Damped => ("damped", "real".to_string()),
        };
        format!("{wave}{index}_{kind}_p{}", self.period)
    }

    /// The value at time step `step`: the bus bits, or the bits of a real.
    fn sample(&self, step: u64) -> u64 {
        let angle = |t: u64| TAU * t as f64 / self.period as f64 + self.phase;
        match self.kind {
            Kind::Unsigned(w) => {
                let max = ((1u64 << w) - 1) as f64;
                ((angle(step).sin() + 1.0) / 2.0 * max).round() as u64
            }
            Kind::Signed(w) => {
                let amplitude = ((1u64 << (w - 1)) - 1) as f64;
                (angle(step).sin() * amplitude).round() as i64 as u64 & ((1 << w) - 1)
            }
            Kind::F32 => ((2.5 * angle(step).sin()) as f32).to_bits() as u64,
            Kind::Real => (1.8 * angle(step).sin()).to_bits(),
            Kind::Damped => {
                let ring = self.period * 8;
                let t = step % ring;
                let decay = (-4.0 * t as f64 / ring as f64).exp();
                (5.0 * decay * angle(t).sin()).to_bits()
            }
        }
    }
}

fn ident(mut n: usize) -> String {
    let mut s = String::new();
    loop {
        s.push((b'!' + (n % 94) as u8) as char);
        n /= 94;
        if n == 0 {
            return s;
        }
    }
}

fn main() -> std::io::Result<()> {
    let mut vars = 2_000usize;
    let mut changes = 5_000_000u64;
    let mut seed = 0u64;
    let mut analog = 0usize;
    let mut out = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--vars" => vars = args.next().and_then(|v| v.parse().ok()).expect("--vars N"),
            "--changes" => changes = args.next().and_then(|v| v.parse().ok()).expect("--changes N"),
            "--seed" => seed = args.next().and_then(|v| v.parse().ok()).expect("--seed N"),
            "--analog" => analog = args.next().and_then(|v| v.parse().ok()).expect("--analog N"),
            "-h" | "--help" => {
                println!("usage: gen_vcd [--vars N] [--changes N] [--seed N] [--analog N] [OUT.vcd]");
                return Ok(());
            }
            flag if flag.starts_with('-') => {
                eprintln!("unknown option {flag}, see --help");
                std::process::exit(2);
            }
            _ => out = Some(a),
        }
    }
    let out = out.unwrap_or_else(|| "stress.vcd".to_string());
    let mut w = BufWriter::with_capacity(1 << 20, File::create(&out)?);
    // The `| 1` keeps the xorshift state away from zero for every seed.
    let mut rng = Rng((0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x2545_f491_4f6c_dd1d)) | 1);

    writeln!(
        w,
        "$date generated $end\n$version weft gen_vcd $end\n$timescale 1ps $end"
    )?;
    let periods = [1u64, 2, 4, 8, 16, 64, 256, 4096];
    let widths = [1u32, 1, 1, 1, 4, 8, 16, 32, 64];
    let mut sigs = Vec::with_capacity(vars);
    let per_block = 64;
    writeln!(w, "$scope module top $end")?;
    writeln!(w, "$var wire 1 {} clk $end", ident(0))?;
    sigs.push(Sig {
        id: ident(0),
        width: 1,
        period: 1,
        state: 0,
    });
    for i in 1..vars {
        if (i - 1) % per_block == 0 {
            if i > 1 {
                writeln!(w, "$upscope $end")?;
            }
            if (i - 1) % (per_block * 16) == 0 {
                if i > 1 {
                    writeln!(w, "$upscope $end")?;
                }
                writeln!(w, "$scope module core{} $end", (i - 1) / (per_block * 16))?;
            }
            writeln!(w, "$scope module block{} $end", ((i - 1) / per_block) % 16)?;
        }
        let width = widths[(rng.next() % widths.len() as u64) as usize];
        let period = periods[(rng.next() % periods.len() as u64) as usize];
        let id = ident(i);
        if width == 1 {
            writeln!(w, "$var wire 1 {id} s{i} $end")?;
        } else {
            writeln!(w, "$var reg {width} {id} r{i} [{}:0] $end", width - 1)?;
        }
        sigs.push(Sig {
            id,
            width,
            period,
            state: 0,
        });
    }
    if vars > 1 {
        writeln!(w, "$upscope $end\n$upscope $end")?;
    }
    let mut waves: Vec<Wave> = (0..analog)
        .map(|i| Wave {
            id: ident(sigs.len() + i),
            kind: Kind::ALL[i % Kind::ALL.len()],
            period: WAVE_PERIODS[i % WAVE_PERIODS.len()],
            phase: i as f64 * 0.7,
            last: None,
        })
        .collect();
    if !waves.is_empty() {
        writeln!(w, "$scope module analog $end")?;
        for (i, wave) in waves.iter().enumerate() {
            let (id, name, width) = (&wave.id, wave.name(i), wave.width());
            if wave.is_real() {
                writeln!(w, "$var real 64 {id} {name} $end")?;
            } else {
                writeln!(w, "$var wire {width} {id} {name} [{}:0] $end", width - 1)?;
            }
        }
        writeln!(w, "$upscope $end")?;
    }
    writeln!(w, "$upscope $end\n$enddefinitions $end")?;

    let rate: f64 = sigs.iter().map(|s| 1.0 / s.period as f64).sum();
    let steps = (changes as f64 / rate).ceil() as u64;
    let mut by_period: Vec<(u64, Vec<usize>)> = periods.iter().map(|&p| (p, Vec::new())).collect();
    for (i, s) in sigs.iter().enumerate() {
        by_period.iter_mut().find(|(p, _)| *p == s.period).unwrap().1.push(i);
    }

    // A generator of its own, so the random signals come out the same with
    // or without `--analog`.
    let mut wave_rng = Rng((0x6a09_e667_f3bc_c908 ^ seed.wrapping_mul(0x2545_f491_4f6c_dd1d)) | 1);
    let mut written = 0u64;
    for step in 0..steps {
        writeln!(w, "#{}", step * 500)?;
        for (p, members) in &by_period {
            if step % p != 0 {
                continue;
            }
            for &i in members {
                let s = &mut sigs[i];
                if s.width == 1 {
                    s.state ^= 1;
                    writeln!(w, "{}{}", s.state, s.id)?;
                } else if rng.next().is_multiple_of(1000) {
                    writeln!(w, "bx {}", s.id)?;
                } else {
                    let mask = if s.width == 64 { u64::MAX } else { (1 << s.width) - 1 };
                    s.state = if i % 2 == 0 {
                        s.state.wrapping_add(1)
                    } else {
                        rng.next()
                    } & mask;
                    writeln!(w, "b{:b} {}", s.state, s.id)?;
                }
                written += 1;
            }
        }
        for wave in &mut waves {
            // A rare x on the buses, to see unknowns in the envelope.
            if !wave.is_real() && wave_rng.next().is_multiple_of(5000) {
                writeln!(w, "bx {}", wave.id)?;
                wave.last = None;
                written += 1;
                continue;
            }
            let v = wave.sample(step);
            if wave.last == Some(v) {
                continue;
            }
            wave.last = Some(v);
            if wave.is_real() {
                writeln!(w, "r{} {}", f64::from_bits(v), wave.id)?;
            } else {
                writeln!(w, "b{v:b} {}", wave.id)?;
            }
            written += 1;
        }
    }
    w.flush()?;
    eprintln!(
        "wrote {out}: {} vars, {written} changes, {steps} time steps",
        sigs.len() + waves.len()
    );
    Ok(())
}
