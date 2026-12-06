//! Decoder programs: decoders written as programs, in any language.
//!
//! Weft runs the program once per decode. It writes the changes of the
//! inputs to the program's stdin and reads the changes of the outputs from
//! its stdout, both as lines of text. Weft writes:
//!
//! ```text
//! weft-decoder 1
//! timescale 1 ns
//! end 100000
//! param baud 115200
//! input clk bits 1 top.clk
//! input data bits 8 top.stream.data
//! changes
//! 0 clk 0
//! 0 data xxxxxxxx
//! 5 clk 1
//! ```
//!
//! Times are ticks of the timescale and never go back. The changes at one
//! time come one after the other, in no set order. A program that samples
//! at a clock edge, as a flip-flop does, reads all changes of a time before
//! it looks at the edge, and samples the values from before that time.
//!
//! A bit vector is its bits, most significant first, as `0`, `1`, `x`, `z`
//! and the other value letters of VCD. A real is a number, a string is the
//! rest of the line, and an event has no value. Inputs are `bits N`,
//! `real`, `string` or `event`. Stdin closes after the last change.
//!
//! The program declares each output before its first change, then writes
//! the changes, each output's in time order:
//!
//! ```text
//! output frame string
//! output byte bits 8
//! 15 frame start
//! 15 byte 0xa1
//! 25 byte 10110010
//! 35 byte
//! ```
//!
//! A bit vector is written in binary or, with `0x`, in hex. A change with
//! no value ends the output's last value, so nothing shows until the next.
//! On an event output it is the event. Blank lines and lines that start
//! with `#` are skipped. A program that exits with an error fails the
//! decode, with the last lines of its stderr as the reason.

use std::collections::VecDeque;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;
use std::process::ChildStdout;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};

use super::{DecoderSpec, DerivedBuilder, DerivedSignal, Input, ParamValue, Timing, is_valid_name};
use crate::filter::{FilterSpec, Process, lock, read_line_within, read_stderr, spawn};
use crate::model::{Encoding, Time};
use crate::value::{Bits, Logic, Value};

/// The first line Weft writes, with the version of the protocol.
const HEADER: &str = "weft-decoder 1";
/// Changes between checks for a cancelled run.
const CHECK_EVERY: usize = 1 << 16;
/// Lines of stderr kept for an error message.
const STDERR_LINES: usize = 3;
/// The widest bit vector output, so a typo cannot take all memory.
const MAX_WIDTH: u32 = 1 << 16;
/// How long the rest of stderr may take once the program ended. A process
/// it left behind may hold stderr open for much longer.
const STDERR_GRACE: Duration = Duration::from_millis(200);
/// The longest line of output read from a decoder program. A wide bus in
/// binary takes a byte per bit, which stays far below this.
const MAX_LINE_BYTES: usize = 1 << 20;

/// One output a program declared, with its changes.
#[derive(Debug)]
pub struct ProgramOutput {
    pub name: String,
    pub encoding: Encoding,
    pub signal: DerivedSignal,
}

/// An input as the program sees it.
pub struct ProgramInput<'a> {
    pub port: &'a str,
    pub path: String,
    pub input: Input<'a>,
}

/// Runs `program` over `inputs`. Blocks until it ends, or until `cancel` is
/// set, which stops it. `waveform` goes to it in `WEFT_WAVEFORM`.
pub fn run(
    spec: &DecoderSpec,
    program: &FilterSpec,
    inputs: &[ProgramInput],
    timing: Timing,
    waveform: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<Vec<ProgramOutput>> {
    let (child, stdin, stdout, stderr) = spawn(program, waveform)?;
    let process = Mutex::new(Process::new(child));
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    // Not joined, as a process the program started and left running may
    // hold stderr open long after the program ended.
    let (stderr_read, stderr_ended) = std::sync::mpsc::channel();
    {
        let (tail, log_name) = (tail.clone(), format!("decoder {}", spec.name));
        std::thread::spawn(move || {
            read_stderr(stderr, &log_name, &tail);
            let _ = stderr_read.send(());
        });
    }
    let finished = AtomicBool::new(false);
    let outputs = std::thread::scope(|s| {
        // Stops the program once the run is cancelled.
        s.spawn(|| {
            while !finished.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    lock(&process).kill();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let reader = s.spawn(|| read_outputs(stdout, cancel));
        // A program may stop reading early, which ends the writing too.
        let _ = write_inputs(BufWriter::new(stdin), spec, inputs, timing, cancel);
        let outputs = reader
            .join()
            .unwrap_or_else(|_| Err(anyhow!("its output could not be read")));
        if outputs.is_err() {
            lock(&process).kill();
        }
        finished.store(true, Ordering::Relaxed);
        outputs
    });
    // Waited for also when cancelled, so no process is left over. A program
    // that closed its stdout may still run, until it ends or is cancelled.
    let mut pause = Duration::from_millis(1);
    let status = loop {
        if let Some(status) = lock(&process).try_wait().context("it could not be waited for")? {
            break status;
        }
        if cancel.load(Ordering::Relaxed) {
            lock(&process).kill();
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    };
    if cancel.load(Ordering::Relaxed) {
        bail!("stopped");
    }
    let _ = stderr_ended.recv_timeout(STDERR_GRACE);
    let stderr: Vec<String> = lock(&tail).iter().rev().take(STDERR_LINES).rev().cloned().collect();
    let because = |e: String| match stderr.is_empty() {
        true => e,
        false => format!("{e}: {}", stderr.join(" ")),
    };
    // Weft stops a program whose output is wrong, and then the output says
    // why, not the signal that stopped it.
    let stopped_for_output = outputs.is_err() && status.code().is_none();
    if !status.success() && !stopped_for_output {
        let code = status.code().map_or("a signal".to_string(), |c| c.to_string());
        bail!(because(format!("{} exited with {code}", program.name())));
    }
    let outputs = outputs.map_err(|e| anyhow!(because(format!("{e:#}"))))?;
    if outputs.is_empty() {
        bail!(
            "{} declared no outputs. A decoder program starts with lines such as \"output frame string\"",
            program.name()
        );
    }
    Ok(outputs)
}

/// Writes the header and the inputs' changes, merged in time order.
fn write_inputs(
    mut out: impl Write,
    spec: &DecoderSpec,
    inputs: &[ProgramInput],
    timing: Timing,
    cancel: &AtomicBool,
) -> std::io::Result<()> {
    writeln!(out, "{HEADER}")?;
    writeln!(out, "timescale {}", timing.timescale)?;
    writeln!(out, "end {}", timing.end)?;
    for (name, value) in &spec.params {
        let value = match value {
            ParamValue::Bool(b) => b.to_string(),
            ParamValue::Int(n) => n.to_string(),
            ParamValue::Str(s) => one_line(s),
        };
        writeln!(out, "param {name} {value}")?;
    }
    for i in inputs {
        writeln!(out, "input {} {} {}", i.port, encoding_text(i.input.encoding), i.path)?;
    }
    writeln!(out, "changes")?;
    let mut next = vec![0usize; inputs.len()];
    let mut written = 0usize;
    let mut line = String::new();
    loop {
        // The input whose next change comes first, the first of them on a tie.
        let first = (0..inputs.len())
            .filter(|&i| next[i] < inputs[i].input.data.change_count())
            .min_by_key(|&i| inputs[i].input.data.time_at(next[i]));
        let Some(i) = first else {
            break;
        };
        if written.is_multiple_of(CHECK_EVERY) && cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        written += 1;
        let data = inputs[i].input.data;
        let k = next[i];
        next[i] += 1;
        line.clear();
        use std::fmt::Write as _;
        let _ = write!(line, "{} {}", data.time_at(k), inputs[i].port);
        match data.value(k) {
            Value::Bits(b) => {
                line.push(' ');
                match b {
                    Bits::Word { width, value } => {
                        let _ = write!(line, "{value:0width$b}", width = width as usize);
                    }
                    other => line.extend(other.iter_msb().map(Logic::to_char)),
                }
            }
            Value::Real(v) => {
                let _ = write!(line, " {v}");
            }
            Value::Str(s) => {
                line.push(' ');
                line.push_str(&one_line(&s));
            }
            Value::Event | Value::Gap => {}
        }
        line.push('\n');
        out.write_all(line.as_bytes())?;
    }
    out.flush()
}

/// How a line names an encoding, as in `bits 8`.
fn encoding_text(encoding: Encoding) -> String {
    match encoding {
        Encoding::Bits(w) => format!("bits {w}"),
        Encoding::Real => "real".into(),
        Encoding::String => "string".into(),
        Encoding::Event => "event".into(),
    }
}

/// Text with its line breaks and other control characters as spaces, so
/// it stays on one line.
fn one_line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

struct Building {
    name: String,
    encoding: Encoding,
    out: DerivedBuilder,
    last: Option<Time>,
}

/// Reads the program's output until it closes stdout.
fn read_outputs(stdout: ChildStdout, cancel: &AtomicBool) -> Result<Vec<ProgramOutput>> {
    let mut outputs: Vec<Building> = Vec::new();
    let mut reader = BufReader::new(stdout);
    let mut raw = Vec::new();
    let mut number = 0usize;
    loop {
        raw.clear();
        if read_line_within(&mut reader, &mut raw, MAX_LINE_BYTES).context("its output could not be read")? == 0 {
            break;
        }
        number += 1;
        if number.is_multiple_of(CHECK_EVERY) && cancel.load(Ordering::Relaxed) {
            bail!("stopped");
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end_matches(['\n', '\r']);
        read_line(line, &mut outputs).map_err(|e| anyhow!("line {number} of its output: {e}"))?;
    }
    Ok(outputs
        .into_iter()
        .map(|b| ProgramOutput {
            name: b.name,
            encoding: b.encoding,
            signal: b.out.finish(),
        })
        .collect())
}

fn read_line(line: &str, outputs: &mut Vec<Building>) -> Result<(), String> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(());
    }
    if let Some(rest) = trimmed.strip_prefix("output ") {
        let kind_text = rest.split_whitespace().skip(1).collect::<Vec<_>>().join(" ");
        let mut words = rest.split_whitespace();
        let (Some(name), Some(kind)) = (words.next(), words.next()) else {
            return Err("an output needs a name and a kind, as in \"output frame string\"".into());
        };
        if !is_valid_name(name) {
            return Err(format!(
                "{name} cannot name an output, use letters, digits, _ and - only"
            ));
        }
        let encoding = match (kind, words.next()) {
            ("bits", Some(w)) => match w.parse::<u32>() {
                Ok(w) if (1..=MAX_WIDTH).contains(&w) => Encoding::Bits(w),
                _ => return Err(format!("{w} is no width of bits, Weft takes 1 to {MAX_WIDTH}")),
            },
            ("bits", None) => return Err("bits need a width, as in \"bits 8\"".into()),
            ("string", None) => Encoding::String,
            ("real", None) => Encoding::Real,
            ("event", None) => Encoding::Event,
            _ => {
                return Err(format!(
                    "{kind_text} is no kind of output, use bits N, string, real or event"
                ));
            }
        };
        if outputs.iter().any(|o| o.name == name) {
            return Err(format!("output {name} is declared twice"));
        }
        outputs.push(Building {
            name: name.to_string(),
            encoding,
            out: DerivedBuilder::new(),
            last: None,
        });
        return Ok(());
    }
    let (time, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let time: Time = time
        .parse()
        .map_err(|_| format!("{time} is not a time, nor is this an output line"))?;
    let rest = rest.trim_start();
    let (name, value) = rest.split_once(' ').unwrap_or((rest, ""));
    if name.is_empty() {
        return Err(format!("the change at {time} names no output"));
    }
    let Some(o) = outputs.iter_mut().find(|o| o.name == name) else {
        return Err(format!("no output named {name}, declare it first with an output line"));
    };
    if o.last.is_some_and(|last| time < last) {
        return Err(format!("{name} goes back in time to {time}"));
    }
    o.last = Some(time);
    let value = match o.encoding {
        Encoding::Event => Value::Event,
        _ if value.trim().is_empty() => Value::Gap,
        Encoding::Bits(w) => {
            parse_bits(value.trim(), w).ok_or_else(|| format!("{} is no value of {w} bits", value.trim()))?
        }
        Encoding::Real => Value::Real(
            value
                .trim()
                .parse()
                .map_err(|_| format!("{} is not a number", value.trim()))?,
        ),
        Encoding::String => Value::Str(value.to_string().into()),
    };
    o.out.push(time, value);
    Ok(())
}

/// A bit vector of `width` bits from binary digits, which may include the
/// other value letters, or from hex after `0x`. Fewer digits than bits are
/// padded with zeros.
fn parse_bits(text: &str, width: u32) -> Option<Value<'static>> {
    let bits: Vec<Logic> = if let Some(hex) = text.strip_prefix("0x") {
        let mut bits = Vec::new();
        for c in hex.chars() {
            let digit = c.to_digit(16)?;
            bits.extend(
                (0..4)
                    .rev()
                    .map(|i| if digit >> i & 1 == 1 { Logic::One } else { Logic::Zero }),
            );
        }
        // Leading zeros of the hex digits beyond the width are fine.
        let extra = bits.len().saturating_sub(width as usize);
        if bits[..extra].iter().any(|&b| b != Logic::Zero) {
            return None;
        }
        bits.split_off(extra)
    } else {
        if !text.chars().all(|c| "01xXzZuUwWlLhH-".contains(c)) || text.len() > width as usize {
            return None;
        }
        text.chars().map(Logic::from_char).collect()
    };
    let mut padded = vec![Logic::Zero; width as usize - bits.len()];
    padded.extend(bits);
    Some(super::bits_value(&padded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::testing::{Changes, changes, timing, wave, word};

    fn read(text: &str) -> Result<Vec<Building>, String> {
        let mut outputs = Vec::new();
        for (n, line) in text.lines().enumerate() {
            read_line(line, &mut outputs).map_err(|e| format!("line {}: {e}", n + 1))?;
        }
        Ok(outputs)
    }

    fn finished(outputs: Vec<Building>) -> Vec<(String, Encoding, DerivedSignal)> {
        outputs
            .into_iter()
            .map(|b| (b.name, b.encoding, b.out.finish()))
            .collect()
    }

    #[test]
    fn outputs_are_declared_then_change() {
        let out = finished(
            read(
                "# a comment\n\
                 output frame string\n\
                 output byte bits 8\n\
                 output tick event\n\
                 \n\
                 15 frame start of frame\n\
                 15 byte 0xa1\n\
                 25 byte 10110010\n\
                 30 tick\n\
                 35 byte\n\
                 35 frame\n",
            )
            .unwrap(),
        );
        assert_eq!(out.len(), 3);
        assert_eq!(out[1].1, Encoding::Bits(8));
        assert_eq!(
            changes(&out[0].2),
            vec![(15, Value::Str("start of frame".into())), (35, Value::Gap)]
        );
        assert_eq!(
            changes(&out[1].2),
            vec![(15, word(8, 0xa1)), (25, word(8, 0xb2)), (35, Value::Gap)]
        );
        assert_eq!(changes(&out[2].2), vec![(30, Value::Event)]);
    }

    #[test]
    fn bits_pad_and_keep_unknowns() {
        assert_eq!(parse_bits("101", 8), Some(word(8, 5)));
        assert_eq!(parse_bits("0x0f", 4), Some(word(4, 0xf)));
        assert_eq!(parse_bits("0x1f", 4), None, "too wide");
        assert_eq!(parse_bits("123", 8), None);
        let Some(Value::Bits(Bits::Logic(b))) = parse_bits("1x", 4) else {
            panic!("logic bits");
        };
        assert_eq!(b.as_ref(), [Logic::Zero, Logic::Zero, Logic::One, Logic::X]);
    }

    #[test]
    fn mistakes_name_their_line() {
        let cases = [
            ("output", "is not a time"),
            ("output a", "needs a name and a kind"),
            ("output a.b string", "cannot name an output"),
            ("output a bits", "need a width"),
            ("output a bits 4000000000", "Weft takes 1 to 65536"),
            ("output a word", "no kind of output"),
            ("output a string\noutput a real", "line 2: output a is declared twice"),
            ("5 a 1", "no output named a"),
            ("output a real\n5 a one", "one is not a number"),
            ("output a bits 2\n5 a 111", "111 is no value of 2 bits"),
            ("output a event\n9 a\n5 a", "a goes back in time to 5"),
            ("later a 1", "later is not a time"),
        ];
        for (text, wanted) in cases {
            let e = read(text).err().unwrap_or_default();
            assert!(e.contains(wanted), "{text:?} gave {e:?}");
        }
    }

    #[cfg(unix)]
    fn shell(script: &str) -> FilterSpec {
        let mut spec = FilterSpec::new("/bin/sh");
        spec.args = vec!["-c".into(), script.into()];
        spec
    }

    #[cfg(unix)]
    fn run_shell(script: &str) -> Result<Vec<ProgramOutput>> {
        let clk = wave(&[(0, '0'), (5, '1')]);
        let inputs = [ProgramInput {
            port: "clk",
            path: "top.clk".into(),
            input: Input {
                encoding: Encoding::Bits(1),
                data: &clk,
            },
        }];
        let spec = crate::derive::testing::spec("program", &[]);
        run(&spec, &shell(script), &inputs, timing(5), None, &AtomicBool::new(false))
    }

    #[cfg(unix)]
    #[test]
    fn a_program_reads_its_inputs_and_writes_outputs() {
        // Counts the input's lines and reports the count as an event's time.
        let out = run_shell("n=$(wc -l); echo 'output lines event'; echo \"$n lines\"").unwrap();
        assert_eq!(out[0].name, "lines");
        // Eight lines: the header, timescale, end, one input, `changes`, two changes.
        assert_eq!(changes(&out[0].signal), vec![(7, Value::Event)]);
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_program_says_why() {
        let e = run_shell("cat >/dev/null; echo 'no such file' >&2; exit 3").unwrap_err();
        assert_eq!(e.to_string(), "sh exited with 3: no such file");
        let e = run_shell("cat >/dev/null").unwrap_err();
        assert!(e.to_string().contains("declared no outputs"), "{e}");
        let e = run_shell("cat >/dev/null; echo 'output a real'; echo '1 a b'").unwrap_err();
        assert_eq!(e.to_string(), "line 2 of its output: b is not a number");
        // Still running when Weft stops it.
        let e = run_shell("echo 'output a bits 8'; echo '1 a twelve'; cat >/dev/null; sleep 5").unwrap_err();
        assert_eq!(e.to_string(), "line 2 of its output: twelve is no value of 8 bits");
    }

    #[cfg(unix)]
    #[test]
    fn what_a_program_leaves_running_ends_with_it() {
        let pid_file = std::env::temp_dir().join(format!("weft-program-{}-left", std::process::id()));
        let script = format!(
            "cat >/dev/null; echo 'output a event'; sleep 30 >/dev/null 2>&1 & echo $! > {}",
            pid_file.display()
        );
        run_shell(&script).unwrap();
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        std::fs::remove_file(&pid_file).ok();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        // SAFETY: kill with signal 0 only asks whether the process is there.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(std::time::Instant::now() < deadline, "process {pid} still runs");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_line_without_end_stops_the_decode() {
        let e = run_shell("cat >/dev/null; echo 'output a string'; yes | tr -d '\\n'").unwrap_err();
        assert!(format!("{e:#}").contains("longer than"), "{e:#}");
    }

    #[cfg(unix)]
    #[test]
    fn a_process_left_behind_does_not_hold_up_the_decode() {
        let start = std::time::Instant::now();
        // The sleep keeps stderr open for 5 s after the program ended.
        let out = run_shell("cat >/dev/null; echo 'output a event'; echo '1 a'; (sleep 5 >/dev/null &)").unwrap();
        assert_eq!(out[0].name, "a");
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_program_is_stopped_after_its_output_ends() {
        let cancel = AtomicBool::new(false);
        let start = std::time::Instant::now();
        let result = std::thread::scope(|s| {
            let run = s.spawn(|| {
                let clk = wave(&[(0, '0')]);
                let inputs = [ProgramInput {
                    port: "clk",
                    path: "top.clk".into(),
                    input: Input {
                        encoding: Encoding::Bits(1),
                        data: &clk,
                    },
                }];
                let spec = crate::derive::testing::spec("program", &[]);
                // Closes its stdout and keeps running.
                let script = "cat >/dev/null; echo 'output a event'; exec >&-; sleep 5";
                run(&spec, &shell(script), &inputs, timing(5), None, &cancel)
            });
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::Relaxed);
            run.join().unwrap()
        });
        assert_eq!(result.unwrap_err().to_string(), "stopped");
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    }

    #[test]
    fn inputs_are_written_merged_in_time_order() {
        let clk = wave(&[(0, '0'), (5, '1'), (10, '0')]);
        let data = Changes(vec![(0, word(4, 0xa)), (5, Value::Bits(Bits::from_str_msb("1x01")))]);
        let inputs = [
            ProgramInput {
                port: "clk",
                path: "top.clk".into(),
                input: Input {
                    encoding: Encoding::Bits(1),
                    data: &clk,
                },
            },
            ProgramInput {
                port: "data",
                path: "top.data".into(),
                input: Input {
                    encoding: Encoding::Bits(4),
                    data: &data,
                },
            },
        ];
        let mut spec = crate::derive::testing::spec("program", &[("baud", ParamValue::Int(9600))]);
        spec.name = "p".into();
        let mut out = Vec::new();
        write_inputs(&mut out, &spec, &inputs, timing(10), &AtomicBool::new(false)).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "weft-decoder 1\ntimescale 1 ns\nend 10\nparam baud 9600\n\
             input clk bits 1 top.clk\ninput data bits 4 top.data\nchanges\n\
             0 clk 0\n0 data 1010\n5 clk 1\n5 data 1x01\n10 clk 0\n"
        );
    }
}
