//! I2C: start and stop conditions, addresses and data bytes on SCL and SDA.
//!
//! SDA falling while SCL is high starts a transfer, rising while SCL is
//! high stops it. In between, SDA is read on each rising SCL edge, nine
//! bits a byte: eight of data, most significant first, and the ack. The
//! first byte after a start is the address with the read/write bit.
//!
//! The frames row shows `S` or `Sr` for a start, the address with `R` or
//! `W`, the data bytes in hex, `nack` after a byte nobody acked and `P` for
//! the stop. Addresses are 7-bit as datasheets write them, or the whole
//! first byte with the setting `address = 8`. A 10-bit address, whose
//! first byte is `11110xx`, shows as one three digit address over both of
//! its bytes. A byte a start or stop cuts short shows the bits that came.
//!
//! Both lines are open drain, so a released line, which simulations often
//! leave at z, reads as high.
//!
//! Simulations often move both lines at the same time. SCL moves first,
//! then SDA, so a bit is SDA's level once SCL is high, including a change
//! at the edge itself. SDA rising together with SCL is a 1 bit if SCL falls
//! next, and a stop if SCL stays high until SDA moves again or the file
//! ends.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};

use super::{
    Choice, DecoderKind, DecoderSpec, DerivedBuilder, DerivedSignal, Input, OutputDesc, Param, ParamKind, Port,
    PortKind, Timing,
};
use crate::model::{Encoding, Time};
use crate::source::SignalData;
use crate::value::{Logic, Value};

/// Changes between checks for a cancelled run.
const CHECK_EVERY: usize = 1 << 16;

pub struct I2c;

const PORTS: &[Port] = &[
    Port {
        name: "scl",
        title: "SCL",
        kind: PortKind::Bit,
        optional: false,
        hints: &["scl", "i2c_scl", "scl_i", "scl_o", "scl_io"],
    },
    Port {
        name: "sda",
        title: "SDA",
        kind: PortKind::Bit,
        optional: false,
        hints: &["sda", "i2c_sda", "sda_i", "sda_o", "sda_io"],
    },
];

const PARAMS: &[Param] = &[Param {
    name: "address",
    title: "Address",
    kind: ParamKind::Choice(&[
        Choice {
            key: "7",
            title: "7-bit",
        },
        Choice {
            key: "8",
            title: "8-bit with R/W",
        },
    ]),
}];

impl DecoderKind for I2c {
    fn key(&self) -> &'static str {
        "i2c"
    }

    fn title(&self) -> &'static str {
        "I2C"
    }

    fn summary(&self) -> &'static str {
        "Starts and stops, addresses with read or write, data bytes and missing acks."
    }

    fn ports(&self) -> &'static [Port] {
        PORTS
    }

    fn params(&self) -> &'static [Param] {
        PARAMS
    }

    fn outputs(&self, _spec: &DecoderSpec, _inputs: &BTreeMap<&str, Encoding>) -> Vec<OutputDesc> {
        vec![OutputDesc {
            name: "frames",
            encoding: Encoding::String,
        }]
    }

    fn run(
        &self,
        spec: &DecoderSpec,
        inputs: &BTreeMap<&str, Input>,
        _timing: Timing,
        cancel: &AtomicBool,
    ) -> Result<Vec<DerivedSignal>> {
        let whole_byte = spec.choice(&PARAMS[0]) == "8";
        let scl = inputs["scl"].data;
        let sda = inputs["sda"].data;
        let (mut ks, mut kd) = (0, 0);
        // Line levels before the time being looked at.
        let (mut c, mut d) = (None, None);
        let mut out = Frames::default();
        let mut in_transfer = false;
        let mut address_next = false;
        let mut bits: Vec<Option<bool>> = Vec::with_capacity(9);
        let mut byte_start: Time = 0;
        // Where SCL last rose, where a stop's `P` starts.
        let mut scl_rose: Time = 0;
        // Where SCL last fell.
        let mut scl_fell: Time = 0;
        // The first byte of a 10-bit write address, waiting for the second:
        // its two address bits and where it started.
        let mut ten_bit: Option<(u16, Time)> = None;
        // The last 10-bit address written, which a read after `Sr` names
        // only by its first byte.
        let mut last_ten: Option<u16> = None;
        let mut steps = 0usize;
        loop {
            if steps.is_multiple_of(CHECK_EVERY) && cancel.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            steps += 1;
            let next = |s: &dyn SignalData, k: usize| (k < s.change_count()).then(|| s.time_at(k));
            let t = match (next(scl, ks), next(sda, kd)) {
                (None, None) => break,
                (a, b) => a.into_iter().chain(b).min().expect("one of them is there"),
            };
            let c_now = advance(scl, &mut ks, t).map_or(c, level);
            let d_now = advance(sda, &mut kd, t).map_or(d, level);
            let rose = c == Some(false) && c_now == Some(true);
            // SCL and SDA rising together are a 1 bit with no setup time or
            // a stop with none. A bit is over when SCL falls, while after a
            // stop SCL stays high until SDA moves again, so what comes next
            // tells them apart. With no fall to come, the bus went idle.
            let stop_on_rise = (rose && d == Some(false) && d_now == Some(true))
                .then(|| next_moves(scl, ks, sda, kd))
                .filter(|&(fall, moved)| fall.is_none_or(|f| moved.is_some_and(|m| m < f)));
            if (c == Some(true) && c_now == Some(true) && d != d_now) || stop_on_rise.is_some() {
                let start = d == Some(true) && d_now == Some(false);
                let stop = d == Some(false) && d_now == Some(true);
                if (start || stop) && in_transfer {
                    // What the start or stop cut short. The last SCL rise
                    // is the start's or stop's own, not a data bit, unless
                    // it comes with this stop and read no bit.
                    let own = usize::from(stop_on_rise.is_none());
                    if let Some((high, at)) = ten_bit.take() {
                        out.push(at, format!("{high:x}xx W cut short"));
                    }
                    if bits.len() > own {
                        out.push(byte_start, cut_short(&bits[..bits.len() - own]));
                    }
                }
                if start {
                    out.push(t, if in_transfer { "Sr" } else { "S" }.to_string());
                    in_transfer = true;
                    address_next = true;
                    bits.clear();
                } else if stop {
                    let end = match stop_on_rise {
                        // The stop has no time of its own, so `P` shows as
                        // long as SCL was low before it, until a line moves.
                        Some((fall, moved)) => [fall, moved]
                            .into_iter()
                            .flatten()
                            .fold(t + (t - scl_fell).max(1), Time::min),
                        None => t,
                    };
                    if in_transfer {
                        out.push(if stop_on_rise.is_some() { t } else { scl_rose }, "P".to_string());
                    }
                    out.gap(end);
                    in_transfer = false;
                    bits.clear();
                }
            } else if in_transfer && rose {
                if bits.is_empty() {
                    byte_start = t;
                }
                // SDA while SCL is high, so a change at this very edge
                // counts, as when data has no setup time.
                bits.push(d_now);
                if bits.len() == 9 {
                    let byte = byte_value(&bits);
                    let ack = ack_text(bits[8]);
                    if address_next {
                        address_next = false;
                        match byte {
                            // A 10-bit address: 11110, its top two bits, R/W.
                            Some(b) if b >> 3 == 0b11110 => {
                                let high = u16::from(b >> 1 & 3);
                                if b & 1 == 1 {
                                    let text = match last_ten {
                                        Some(a) if a >> 8 == high => format!("{a:03x} R{ack}"),
                                        _ => format!("{high:x}xx R{ack}"),
                                    };
                                    out.push(byte_start, text);
                                } else if bits[8] == Some(false) {
                                    ten_bit = Some((high, byte_start));
                                } else {
                                    out.push(byte_start, format!("{high:x}xx W{ack}"));
                                }
                            }
                            Some(b) if whole_byte => {
                                out.push(byte_start, format!("{b:02x} {}{ack}", rw(b)));
                            }
                            Some(b) => out.push(byte_start, format!("{:02x} {}{ack}", b >> 1, rw(b))),
                            None => out.push(byte_start, format!("xx{ack}")),
                        }
                    } else if let Some((high, at)) = ten_bit.take() {
                        let text = match byte {
                            Some(low) => {
                                let address = high << 8 | u16::from(low);
                                last_ten = Some(address);
                                format!("{address:03x} W{ack}")
                            }
                            None => format!("{high:x}xx W{ack}"),
                        };
                        out.push(at, text);
                    } else {
                        let text = byte.map_or_else(|| "xx".to_string(), |b| format!("{b:02x}"));
                        out.push(byte_start, format!("{text}{ack}"));
                    }
                    bits.clear();
                }
            }
            if c != Some(true) && c_now == Some(true) {
                scl_rose = t;
            }
            if c == Some(true) && c_now != Some(true) {
                scl_fell = t;
            }
            c = c_now;
            d = d_now;
        }
        Ok(vec![out.builder.finish()])
    }
}

/// Moves `k` past the changes of `s` at `t` and gives the last of them.
fn advance(s: &dyn SignalData, k: &mut usize, t: Time) -> Option<Logic> {
    let mut last = None;
    while *k < s.change_count() && s.time_at(*k) == t {
        last = Some(s.value(*k).as_logic().unwrap_or(Logic::X));
        *k += 1;
    }
    last
}

/// After SCL and SDA rose together: when SCL next leaves high and when SDA
/// next leaves high, from the changes at `ks` and `kd` on. Each call reads
/// up to the next fall of SCL and of SDA, which the next such rise must come
/// after, so all calls together read each change at most once.
fn next_moves(scl: &dyn SignalData, ks: usize, sda: &dyn SignalData, kd: usize) -> (Option<Time>, Option<Time>) {
    let leaves_high = |s: &dyn SignalData, from: usize| {
        (from..s.change_count())
            .find(|&k| s.value(k).as_logic().and_then(level) != Some(true))
            .map(|k| s.time_at(k))
    };
    (leaves_high(scl, ks), leaves_high(sda, kd))
}

/// The level of an open drain line, where z is released and so high.
fn level(l: Logic) -> Option<bool> {
    match l {
        Logic::Z => Some(true),
        l => l.as_bool(),
    }
}

/// The frames row as it is built: changes never go back in time, and a
/// gap ends what shows.
#[derive(Default)]
struct Frames {
    builder: DerivedBuilder,
    showing: bool,
}

impl Frames {
    /// Shows `text` from `t`, or from the last change when that is later,
    /// as a stop on a clock that never fell.
    fn push(&mut self, t: Time, text: String) {
        let t = self.builder.last_time().map_or(t, |last| t.max(last));
        self.builder.push(t, Value::Str(text.into()));
        self.showing = true;
    }

    fn gap(&mut self, t: Time) {
        if self.showing {
            let t = self.builder.last_time().map_or(t, |last| t.max(last));
            self.builder.push(t, Value::Gap);
            self.showing = false;
        }
    }
}

/// The eight data bits of a byte, `None` when one is unknown.
fn byte_value(bits: &[Option<bool>]) -> Option<u8> {
    bits[..8].iter().try_fold(0u8, |acc, b| b.map(|b| (acc << 1) | b as u8))
}

/// What follows a byte for its ack bit: nothing when it was acked.
fn ack_text(ack: Option<bool>) -> &'static str {
    match ack {
        Some(false) => "",
        Some(true) => " nack",
        None => " ack?",
    }
}

fn rw(address_byte: u8) -> &'static str {
    if address_byte & 1 == 1 { "R" } else { "W" }
}

/// A byte a start or stop cut short: its bits in binary, or with all
/// eight there, the byte without its ack.
fn cut_short(bits: &[Option<bool>]) -> String {
    if bits.len() >= 8 {
        let byte = byte_value(bits).map_or_else(|| "xx".to_string(), |b| format!("{b:02x}"));
        return format!("{byte} cut short, no ack");
    }
    let text: String = bits
        .iter()
        .map(|b| match b {
            Some(true) => '1',
            Some(false) => '0',
            None => 'x',
        })
        .collect();
    format!("{text} cut short, {} of 8 bits", bits.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::ParamValue;
    use crate::derive::testing::{Changes, changes, inputs, spec, timing, wave};

    /// A line as times and levels.
    type Levels = Vec<(Time, char)>;

    enum Ev {
        Start,
        /// A byte and whether it was acked.
        Byte(u8, bool),
        /// Bits clocked out with no ack, a byte cut short.
        Bits(&'static [bool]),
        Stop,
    }

    /// SCL and SDA for a run of events, a bit every ten ticks with SDA
    /// moving while SCL is low.
    fn bus(events: &[Ev]) -> (Levels, Levels) {
        bus_with_setup(events, 3)
    }

    /// As `bus`, with data bits on SDA `setup` ticks before SCL rises.
    fn bus_with_setup(events: &[Ev], setup: Time) -> (Levels, Levels) {
        let (mut scl, mut sda) = (vec![(0, '1')], vec![(0, '1')]);
        let mut t = 10;
        let mut scl_high = true;
        for ev in events {
            match ev {
                Ev::Start => {
                    if !scl_high {
                        sda.push((t + 2, '1'));
                        scl.push((t + 5, '1'));
                        t += 5;
                    }
                    sda.push((t + 3, '0'));
                    scl.push((t + 8, '0'));
                    t += 8;
                    scl_high = false;
                }
                Ev::Byte(b, ack) => {
                    for bit in (0..8).rev().map(|i| b >> i & 1 == 1).chain([!ack]) {
                        sda.push((t + 5 - setup, if bit { '1' } else { '0' }));
                        scl.push((t + 5, '1'));
                        scl.push((t + 10, '0'));
                        t += 10;
                    }
                }
                Ev::Bits(list) => {
                    for &bit in *list {
                        sda.push((t + 5 - setup, if bit { '1' } else { '0' }));
                        scl.push((t + 5, '1'));
                        scl.push((t + 10, '0'));
                        t += 10;
                    }
                }
                Ev::Stop => {
                    sda.push((t + 2, '0'));
                    scl.push((t + 5, '1'));
                    sda.push((t + 8, '1'));
                    t += 8;
                    scl_high = true;
                }
            }
        }
        (scl, sda)
    }

    fn run(scl: &Changes, sda: &Changes) -> Vec<(Time, String)> {
        run_with(scl, sda, &[])
    }

    fn run_with(scl: &Changes, sda: &Changes, params: &[(&str, ParamValue)]) -> Vec<(Time, String)> {
        let out = I2c
            .run(
                &spec("i2c", params),
                &inputs(&[("scl", scl), ("sda", sda)], &[]),
                timing(1000),
                &AtomicBool::new(false),
            )
            .unwrap();
        changes(&out[0])
            .into_iter()
            .map(|(t, v)| match v {
                Value::Str(s) => (t, s.to_string()),
                Value::Gap => (t, String::new()),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    fn frames(list: &[(Time, &str)]) -> Vec<(Time, String)> {
        list.iter().map(|&(t, s)| (t, s.to_string())).collect()
    }

    #[test]
    fn a_write_with_a_missing_ack() {
        let (scl, sda) = bus(&[Ev::Start, Ev::Byte(0xa0, true), Ev::Byte(0x3f, false), Ev::Stop]);
        assert_eq!(
            run(&wave(&scl), &wave(&sda)),
            frames(&[(13, "S"), (23, "50 W"), (113, "3f nack"), (203, "P"), (206, "")])
        );
    }

    #[test]
    fn a_repeated_start_reads_a_new_address() {
        let (scl, sda) = bus(&[
            Ev::Start,
            Ev::Byte(0xa1, true),
            Ev::Start,
            Ev::Byte(0x07, true),
            Ev::Stop,
        ]);
        assert_eq!(
            run(&wave(&scl), &wave(&sda)),
            frames(&[
                (13, "S"),
                (23, "50 R"),
                (116, "Sr"),
                (126, "03 R"),
                (216, "P"),
                (219, "")
            ])
        );
    }

    #[test]
    fn a_released_line_at_z_reads_high() {
        let (scl, sda) = bus(&[Ev::Start, Ev::Byte(0xa0, false), Ev::Stop]);
        let sda: Vec<_> = sda
            .into_iter()
            .map(|(t, c)| (t, if c == '1' { 'z' } else { c }))
            .collect();
        assert_eq!(
            run(&wave(&scl), &wave(&sda)),
            frames(&[(13, "S"), (23, "50 W nack"), (113, "P"), (116, "")])
        );
    }

    #[test]
    fn a_byte_a_stop_cuts_short_shows_the_bits_that_came() {
        let (scl, sda) = bus(&[
            Ev::Start,
            Ev::Byte(0xa0, true),
            Ev::Bits(&[true, false, true]),
            Ev::Stop,
        ]);
        assert_eq!(
            run(&wave(&scl), &wave(&sda)),
            frames(&[
                (13, "S"),
                (23, "50 W"),
                (113, "101 cut short, 3 of 8 bits"),
                (143, "P"),
                (146, "")
            ])
        );
    }

    #[test]
    fn ten_bit_addresses_show_whole_also_when_read_after_a_repeated_start() {
        // Address 0x2b4: 11110 10 0, then b4. The read names it by its
        // first byte alone, 11110 10 1.
        let (scl, sda) = bus(&[
            Ev::Start,
            Ev::Byte(0xf4, true),
            Ev::Byte(0xb4, true),
            Ev::Start,
            Ev::Byte(0xf5, true),
            Ev::Byte(0x42, false),
            Ev::Stop,
        ]);
        assert_eq!(
            run(&wave(&scl), &wave(&sda)),
            frames(&[
                (13, "S"),
                (23, "2b4 W"),
                (206, "Sr"),
                (216, "2b4 R"),
                (306, "42 nack"),
                (396, "P"),
                (399, "")
            ])
        );
    }

    #[test]
    fn data_with_no_setup_time_reads_its_level_at_the_edge() {
        // Each bit lands on SDA as SCL rises. The first, a 1 right after the
        // start, rises with SCL, as a stop with no setup time would.
        let (scl, sda) = bus_with_setup(&[Ev::Start, Ev::Byte(0xa0, true), Ev::Stop], 0);
        assert_eq!(
            run(&wave(&scl), &wave(&sda)),
            frames(&[(13, "S"), (23, "50 W"), (113, "P"), (116, "")])
        );
    }

    #[test]
    fn a_stop_with_no_setup_time_ends_the_transfer() {
        let (mut scl, mut sda) = bus(&[Ev::Start, Ev::Byte(0xa0, true)]);
        // SCL fell at 108 with SDA low from the ack. Both rise at 113 and
        // stay high until a start at 130.
        scl.extend([(113, '1'), (135, '0')]);
        sda.extend([(113, '1'), (130, '0')]);
        // `P` shows as long as SCL was low before it.
        assert_eq!(
            run(&wave(&scl), &wave(&sda)),
            frames(&[(13, "S"), (23, "50 W"), (113, "P"), (118, ""), (130, "S")])
        );
    }

    #[test]
    fn eight_bit_addresses_show_the_whole_first_byte() {
        let (scl, sda) = bus(&[Ev::Start, Ev::Byte(0xa1, true), Ev::Stop]);
        let eight = [("address", ParamValue::Int(8))];
        assert_eq!(
            run_with(&wave(&scl), &wave(&sda), &eight),
            frames(&[(13, "S"), (23, "a1 R"), (113, "P"), (116, "")])
        );
    }
}
