//! Writes a synthetic VCD for stress testing.
//!
//! cargo run --release -p weft-core --example gen_vcd -- --vars 20000 --changes 50000000 big.vcd
//! Pass `--seed N` for different values with the same shape.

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
    let mut out = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--vars" => vars = args.next().and_then(|v| v.parse().ok()).expect("--vars N"),
            "--changes" => changes = args.next().and_then(|v| v.parse().ok()).expect("--changes N"),
            "--seed" => seed = args.next().and_then(|v| v.parse().ok()).expect("--seed N"),
            "-h" | "--help" => {
                println!("usage: gen_vcd [--vars N] [--changes N] [--seed N] [OUT.vcd]");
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
    writeln!(w, "$upscope $end\n$enddefinitions $end")?;

    let rate: f64 = sigs.iter().map(|s| 1.0 / s.period as f64).sum();
    let steps = (changes as f64 / rate).ceil() as u64;
    let mut by_period: Vec<(u64, Vec<usize>)> = periods.iter().map(|&p| (p, Vec::new())).collect();
    for (i, s) in sigs.iter().enumerate() {
        by_period.iter_mut().find(|(p, _)| *p == s.period).unwrap().1.push(i);
    }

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
    }
    w.flush()?;
    eprintln!(
        "wrote {out}: {} vars, {written} changes, {steps} time steps",
        sigs.len()
    );
    Ok(())
}
