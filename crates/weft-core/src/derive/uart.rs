//! UART: asynchronous serial frames on one line, without a clock.
//!
//! A frame starts where the line falls from idle. Bits are read in the
//! middle of each bit time, which the baud rate sets: the start bit, the
//! data bits least significant first, an optional parity bit and the stop
//! bits. The next frame may start from the middle of the last stop bit, so
//! a sender running a little fast still decodes. A line held low through a
//! whole frame, stop bits too, is a break, shown on the error row until the
//! line rises. A frame the end of the file cuts short shows with `x` for
//! the bits it lacks, and the error row says so.
//!
//! A line at z is released, and the pull that keeps an undriven line idle
//! sets its level, so z reads as idle: high, or low on an inverted line.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};

use super::{
    Choice, DecoderKind, DecoderSpec, DerivedBuilder, DerivedSignal, Input, OutputDesc, Param, ParamKind, Port,
    PortKind, Sampler, Timing, bits_value,
};
use crate::model::{Encoding, Time};
use crate::value::{Logic, Value};

/// Changes between checks for a cancelled run.
const CHECK_EVERY: usize = 1 << 16;

pub struct Uart;

const PORTS: &[Port] = &[Port {
    name: "line",
    title: "Line",
    kind: PortKind::Bit,
    optional: false,
    hints: &["rx", "tx", "rxd", "txd", "uart", "serial", "sin", "sout"],
}];

const BAUD: Param = Param {
    name: "baud",
    title: "Baud Rate",
    kind: ParamKind::Number {
        default: 115_200,
        min: 1,
        max: 1_000_000_000,
        unit: "baud",
    },
};

const BITS: Param = Param {
    name: "bits",
    title: "Data Bits",
    kind: ParamKind::Number {
        default: 8,
        min: 5,
        max: 9,
        unit: "bits",
    },
};

const PARITY: Param = Param {
    name: "parity",
    title: "Parity",
    kind: ParamKind::Choice(&[
        Choice {
            key: "none",
            title: "None",
        },
        Choice {
            key: "even",
            title: "Even",
        },
        Choice {
            key: "odd",
            title: "Odd",
        },
    ]),
};

const STOP: Param = Param {
    name: "stop",
    title: "Stop Bits",
    kind: ParamKind::Choice(&[
        Choice { key: "1", title: "1" },
        Choice {
            key: "1.5",
            title: "1.5",
        },
        Choice { key: "2", title: "2" },
    ]),
};

const IDLE: Param = Param {
    name: "idle",
    title: "Idle Level",
    kind: ParamKind::Choice(&[
        Choice {
            key: "high",
            title: "High",
        },
        Choice {
            key: "low",
            title: "Low (Inverted)",
        },
    ]),
};

const PARAMS: &[Param] = &[BAUD, BITS, PARITY, STOP, IDLE];

impl DecoderKind for Uart {
    fn key(&self) -> &'static str {
        "uart"
    }

    fn title(&self) -> &'static str {
        "UART"
    }

    fn summary(&self) -> &'static str {
        "Serial frames on one line at a set baud rate, with parity and framing errors."
    }

    fn ports(&self) -> &'static [Port] {
        PORTS
    }

    fn params(&self) -> &'static [Param] {
        PARAMS
    }

    fn outputs(&self, spec: &DecoderSpec, _inputs: &BTreeMap<&str, Encoding>) -> Vec<OutputDesc> {
        vec![
            OutputDesc {
                name: "data",
                encoding: Encoding::Bits(spec.number(&BITS) as u32),
            },
            OutputDesc {
                name: "error",
                encoding: Encoding::String,
            },
        ]
    }

    fn run(
        &self,
        spec: &DecoderSpec,
        inputs: &BTreeMap<&str, Input>,
        timing: Timing,
        cancel: &AtomicBool,
    ) -> Result<Vec<DerivedSignal>> {
        let baud = spec.number(&BAUD);
        let width = spec.number(&BITS) as usize;
        let parity = spec.choice(&PARITY);
        let stop_bits = spec.choice(&STOP);
        let stop_halves = match stop_bits {
            "1.5" => 3,
            "2" => 4,
            _ => 2,
        };
        let inverted = spec.choice(&IDLE) == "low";
        let bit = timing.ticks(1.0 / baud as f64);
        if bit < 2.0 {
            bail!(
                "at {baud} baud a bit is shorter than two time steps of the file, which are {}",
                timing.timescale
            );
        }
        let parity_bits = usize::from(parity != "none");
        let first_stop = 1 + width + parity_bits;
        // Where the stop bits are read, in bit times from the frame's start:
        // the middle of each whole one, and with 1.5, of the half bit last.
        let stop_points: Vec<f64> = (0..stop_halves / 2)
            .map(|s| (first_stop + s) as f64 + 0.5)
            .chain((stop_halves % 2 == 1).then(|| (first_stop + stop_halves / 2) as f64 + 0.25))
            .collect();
        let last_point = stop_points[stop_points.len() - 1];
        let total = first_stop as f64 + stop_halves as f64 / 2.0;
        // Levels with idle as 1. A line at z is released, and a pull holds
        // it at idle, as the weak levels of a pull read already.
        let level = |l: Logic| match l {
            Logic::Z => Logic::One,
            l if inverted => invert(l),
            l => l,
        };

        let line = inputs["line"].data;
        let mut sampler = Sampler::new(line);
        let mut data = DerivedBuilder::new();
        let mut errors = DerivedBuilder::new();
        // Where the frame on show ends, and the error on show.
        let mut data_end: Option<Time> = None;
        let mut error_end: Option<Time> = None;
        // The earliest time the next start bit may begin.
        let mut ready = 0.0;
        let mut prev = Logic::X;
        for k in 0..line.change_count() {
            if k.is_multiple_of(CHECK_EVERY) && cancel.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            let now = level(line.value(k).as_logic().unwrap_or(Logic::X));
            let was = std::mem::replace(&mut prev, now);
            let t = line.time_at(k);
            let falls = was.as_bool() == Some(true) && now.as_bool() == Some(false);
            if !falls || (t as f64) < ready {
                continue;
            }
            let start = t as f64;
            let at = |bits: f64| (start + bits * bit).round() as Time;
            // Whether the file reaches `point` of the frame, in bit times.
            let has = |point: f64| at(point) <= timing.end;
            if !has(0.5) {
                // The file ends before the start bit can be told from a
                // glitch.
                break;
            }
            // The level at `point`, x past the end of the file.
            let mut sample = |point: f64| match at(point) {
                m if m > timing.end => Logic::X,
                m => level(sampler.level_before(m + 1)),
            };
            // The level in the middle of bit `i` of the frame.
            let mut bit_at = |i: usize| sample(i as f64 + 0.5);
            if bit_at(0).as_bool() != Some(false) {
                // A glitch, not a start bit.
                continue;
            }
            let mut bits: Vec<Logic> = (1..=width).map(&mut bit_at).collect();
            let parity_bit = (parity_bits == 1).then(|| bit_at(1 + width));
            // The stop bits the file has.
            let stops = stop_points.iter().copied().take_while(|&p| has(p));
            let stopped = stops.clone().all(|p| sample(p).as_bool() == Some(true));
            // What the file cuts short, if the frame ends after it does.
            let cut = (!has(last_point)).then(|| {
                let got = (1..=width).take_while(|&i| has(i as f64 + 0.5)).count();
                let got_stops = stops.clone().count();
                if got < width {
                    format!("cut short, {got} of {width} bits")
                } else if parity_bits == 1 && !has((1 + width) as f64 + 0.5) {
                    "cut short, no parity bit".to_string()
                } else if got_stops == 0 {
                    "cut short, no stop bit".to_string()
                } else {
                    format!("cut short, {got_stops} of {stop_bits} stop bits")
                }
            });
            // A break: the line held low for longer than a frame, which
            // senders use to reset or wake the other side. It lasts until
            // the line rises again.
            let low = |b: &Logic| b.as_bool() == Some(false);
            if cut.is_none() && !stopped && bits.iter().chain(&parity_bit).all(low) {
                let rise = (k + 1..line.change_count())
                    .find(|&j| level(line.value(j).as_logic().unwrap_or(Logic::X)).as_bool() == Some(true))
                    .map_or(timing.end, |j| line.time_at(j));
                if let Some(last) = data_end.take() {
                    data.push(last.min(t), Value::Gap);
                }
                if let Some(last) = error_end.take() {
                    errors.push(last.min(t), Value::Gap);
                }
                errors.push(t, Value::Str("break".into()));
                error_end = Some(rise);
                ready = rise as f64;
                continue;
            }
            let mut problems = Vec::new();
            if let Some(p) = parity_bit {
                let known: Option<Vec<bool>> = bits.iter().chain([&p]).map(|b| b.as_bool()).collect();
                if let Some(known) = known {
                    let even = known.iter().filter(|&&b| b).count() % 2 == 0;
                    if even != (parity == "even") {
                        problems.push("parity");
                    }
                }
            }
            if !stopped {
                problems.push("framing");
            }
            bits.reverse();
            // A frame the file cuts short ends with the file.
            let end = if cut.is_some() { timing.end } else { at(total) };
            if let Some(last) = data_end.take() {
                data.push(last.min(t), Value::Gap);
            }
            data.push(t, bits_value(&bits));
            data_end = Some(end);
            if let Some(last) = error_end.take() {
                errors.push(last.min(t), Value::Gap);
            }
            let mut texts: Vec<String> = Vec::new();
            if !problems.is_empty() {
                texts.push(format!("{} error", problems.join(" and ")));
            }
            texts.extend(cut);
            if !texts.is_empty() {
                errors.push(t, Value::Str(texts.join(", ").into()));
                error_end = Some(end);
            }
            ready = start + last_point * bit;
        }
        if let Some(last) = data_end {
            data.push(last, Value::Gap);
        }
        if let Some(last) = error_end {
            errors.push(last, Value::Gap);
        }
        Ok(vec![data.finish(), errors.finish()])
    }
}

/// The level of an inverted line.
fn invert(l: Logic) -> Logic {
    match l {
        Logic::Zero => Logic::One,
        Logic::One => Logic::Zero,
        Logic::L => Logic::H,
        Logic::H => Logic::L,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::ParamValue;
    use crate::derive::testing::{Changes, changes, inputs, levels, spec, timing, wave, word};
    use crate::source::SignalData;

    /// 100 Mbaud, ten ticks a bit in a file of nanoseconds.
    const BAUD_10NS: i64 = 100_000_000;

    fn run(line: &Changes, params: &[(&str, ParamValue)]) -> Result<Vec<DerivedSignal>> {
        let mut params = params.to_vec();
        if !params.iter().any(|(k, _)| *k == "baud") {
            params.push(("baud", ParamValue::Int(BAUD_10NS)));
        }
        let end = line.time_at(line.change_count() - 1);
        Uart.run(
            &spec("uart", &params),
            &inputs(&[("line", line)], &[]),
            timing(end),
            &AtomicBool::new(false),
        )
    }

    /// A line from levels, one per bit time of ten ticks.
    fn line(bits: &[&str]) -> Changes {
        levels(&bits.concat(), 10)
    }

    #[test]
    fn frames_decode_back_to_back() {
        // 0x41 and 0x0f, least significant bit first, the second right
        // after the first's stop bit.
        let l = line(&["11", "0", "10000010", "1", "0", "11110000", "1", "11"]);
        let out = run(&l, &[]).unwrap();
        assert_eq!(
            changes(&out[0]),
            vec![(20, word(8, 0x41)), (120, word(8, 0x0f)), (220, Value::Gap)]
        );
        assert!(changes(&out[1]).is_empty(), "no errors");
    }

    #[test]
    fn parity_and_framing_errors_show() {
        // Seven bits of 0x41 have two ones, so even parity wants a 0.
        let l = line(&["11", "0", "1000001", "1", "1", "111"]);
        let out = run(
            &l,
            &[("bits", ParamValue::Int(7)), ("parity", ParamValue::Str("even".into()))],
        )
        .unwrap();
        assert_eq!(changes(&out[0]), vec![(20, word(7, 0x41)), (120, Value::Gap)]);
        assert_eq!(
            changes(&out[1]),
            vec![(20, Value::Str("parity error".into())), (120, Value::Gap)]
        );
        // Odd parity takes the 1.
        let out = run(
            &l,
            &[("bits", ParamValue::Int(7)), ("parity", ParamValue::Str("odd".into()))],
        )
        .unwrap();
        assert!(changes(&out[1]).is_empty());

        let low_stop = line(&["11", "0", "10000010", "0", "1111"]);
        let out = run(&low_stop, &[]).unwrap();
        assert_eq!(
            changes(&out[1]),
            vec![(20, Value::Str("framing error".into())), (120, Value::Gap)]
        );
    }

    #[test]
    fn a_line_held_low_is_one_break_until_it_rises() {
        // Low for three frames' time, then a 0x55.
        let l = line(&["11", &"0".repeat(30), "11", "0", "10101010", "1", "11"]);
        let out = run(&l, &[]).unwrap();
        assert_eq!(changes(&out[0]), vec![(340, word(8, 0x55)), (440, Value::Gap)]);
        assert_eq!(
            changes(&out[1]),
            vec![(20, Value::Str("break".into())), (320, Value::Gap)]
        );
    }

    #[test]
    fn an_inverted_line_idles_low() {
        let l = line(&["00", "1", "01111101", "0", "00"]);
        let out = run(&l, &[("idle", ParamValue::Str("low".into()))]).unwrap();
        assert_eq!(changes(&out[0]), vec![(20, word(8, 0x41)), (120, Value::Gap)]);
    }

    #[test]
    fn one_and_a_half_stop_bits_read_the_half_bit_too() {
        // Twenty ticks a bit, so the levels below are half bits.
        let slow = |bits: &str| bits.chars().flat_map(|c| [c, c]).collect::<String>();
        let params = [
            ("baud", ParamValue::Int(50_000_000)),
            ("stop", ParamValue::Str("1.5".into())),
        ];
        // 0x41, a stop bit and a half, then 0x0f right after.
        let l = [
            slow("10"),
            slow("10000010"),
            slow("1") + "1",
            slow("0"),
            slow("11110000"),
            slow("1") + "1",
            slow("11"),
        ]
        .concat();
        let out = run(&levels(&l, 10), &params).unwrap();
        assert_eq!(
            changes(&out[0]),
            vec![(20, word(8, 0x41)), (230, word(8, 0x0f)), (440, Value::Gap)]
        );
        assert!(changes(&out[1]).is_empty(), "no errors");
        // A start bit right after one stop bit lands on the half bit.
        let l = [slow("10"), slow("10000010"), slow("1"), slow("0"), slow("1111")].concat();
        let out = run(&levels(&l, 10), &params).unwrap();
        assert_eq!(changes(&out[1])[0], (20, Value::Str("framing error".into())));
    }

    #[test]
    fn a_released_line_reads_as_idle() {
        // 0x41 on a line that only drives low, with a pull-up for the rest.
        // The first fall is from z.
        for one in ['z', 'h'] {
            let bits = ["zz", "0", "10000010", "1", "11"]
                .concat()
                .replace('1', &one.to_string());
            let out = run(&levels(&bits, 10), &[]).unwrap();
            assert_eq!(
                changes(&out[0]),
                vec![(20, word(8, 0x41)), (120, Value::Gap)],
                "1 as {one}"
            );
        }
        // An inverted line idles low, so z there reads as low.
        let bits = ["zz", "1", "01111101", "0", "00"].concat().replace('0', "z");
        let out = run(&levels(&bits, 10), &[("idle", ParamValue::Str("low".into()))]).unwrap();
        assert_eq!(changes(&out[0]), vec![(20, word(8, 0x41)), (120, Value::Gap)]);
    }

    #[test]
    fn a_glitch_is_no_start_bit_and_unknown_bits_show_as_x() {
        let glitch = wave(&[(0, '1'), (20, '0'), (23, '1'), (200, '1')]);
        assert!(changes(&run(&glitch, &[]).unwrap()[0]).is_empty());

        let l = line(&["11", "0", "1x000010", "1", "11"]);
        let out = run(&l, &[]).unwrap();
        let (t, v) = &changes(&out[0])[0];
        assert_eq!(*t, 20);
        assert!(
            matches!(v, Value::Bits(crate::value::Bits::Logic(b)) if b[6] == Logic::X),
            "{v:?}"
        );
    }

    #[test]
    fn a_frame_the_file_cuts_short_shows_what_came_and_says_so() {
        // Three bits of 0x05 read at 35, 45 and 55, then the file ends at 58.
        let l = wave(&[(0, '1'), (20, '0'), (30, '1'), (40, '0'), (50, '1'), (58, '1')]);
        let out = run(&l, &[]).unwrap();
        let partial = Value::Bits(crate::value::Bits::from_str_msb("xxxxx101"));
        assert_eq!(changes(&out[0]), vec![(20, partial), (58, Value::Gap)]);
        assert_eq!(
            changes(&out[1]),
            vec![(20, Value::Str("cut short, 3 of 8 bits".into())), (58, Value::Gap)]
        );

        // Every data bit, but the file ends before the stop bit's middle.
        let l = line(&["11", "0", "10000010", "1"]);
        let out = run(&l, &[]).unwrap();
        assert_eq!(changes(&out[0]), vec![(20, word(8, 0x41)), (110, Value::Gap)]);
        assert_eq!(
            changes(&out[1]),
            vec![(20, Value::Str("cut short, no stop bit".into())), (110, Value::Gap)]
        );
    }

    #[test]
    fn a_baud_rate_too_fast_for_the_file_says_so() {
        let l = line(&["1", "0", "1"]);
        let e = run(&l, &[("baud", ParamValue::Int(1_000_000_000))]).unwrap_err();
        assert!(
            e.to_string()
                .contains("shorter than two time steps of the file, which are 1 ns")
        );
    }
}
