//! The valid/ready handshake: a transfer happens on each clock edge where
//! valid and ready are both high, as in AXI streams and most on-chip buses.
//!
//! Inputs are sampled just before the edge, as the receiving flip flop sees
//! them. A transfer shows over the clock cycle that ends at its edge, where
//! valid, ready and data hold it, so a burst of back to back transfers
//! shows as one value per beat, under the beats of the bus. Without a data
//! input, each transfer is an event at its edge. With a ready input,
//! `stall` is high on the cycles where valid waits for ready.
//!
//! Valid or ready at x or z makes it unknown whether a transfer happened,
//! as after a missing reset. The transfer then shows as x, and so does
//! stall, so the bug is in plain sight. Without a data input there is no
//! x to show, and such a cycle has no event.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};

use super::{
    Choice, DecoderKind, DecoderSpec, DerivedBuilder, DerivedSignal, Input, OutputDesc, Param, ParamKind, Port,
    PortKind, Sampler, Timing,
};
use crate::model::Encoding;
use crate::value::{Bits, Logic, Value};

/// Edges between checks for a cancelled run.
const CHECK_EVERY: usize = 1 << 16;

pub struct Handshake;

const PORTS: &[Port] = &[
    Port {
        name: "clk",
        title: "Clock",
        kind: PortKind::Bit,
        optional: false,
        hints: &["clk", "clock", "aclk", "clk_i"],
    },
    Port {
        name: "valid",
        title: "Valid",
        kind: PortKind::Bit,
        optional: false,
        hints: &["valid", "vld", "tvalid", "valid_i", "valid_o", "req"],
    },
    Port {
        name: "ready",
        title: "Ready",
        kind: PortKind::Bit,
        optional: true,
        hints: &["ready", "rdy", "tready", "ready_i", "ready_o", "ack", "gnt"],
    },
    Port {
        name: "data",
        title: "Data",
        kind: PortKind::Bits,
        optional: true,
        hints: &["data", "tdata", "payload", "data_i", "data_o", "wdata", "rdata"],
    },
];

const PARAMS: &[Param] = &[Param {
    name: "edge",
    title: "Clock Edge",
    kind: ParamKind::Choice(&[
        Choice {
            key: "rising",
            title: "Rising",
        },
        Choice {
            key: "falling",
            title: "Falling",
        },
    ]),
}];

impl DecoderKind for Handshake {
    fn key(&self) -> &'static str {
        "handshake"
    }

    fn title(&self) -> &'static str {
        "Valid/Ready Handshake"
    }

    fn summary(&self) -> &'static str {
        "A transfer on each clock edge where valid and ready are high."
    }

    fn ports(&self) -> &'static [Port] {
        PORTS
    }

    fn params(&self) -> &'static [Param] {
        PARAMS
    }

    fn outputs(&self, _spec: &DecoderSpec, inputs: &BTreeMap<&str, Encoding>) -> Vec<OutputDesc> {
        let mut outputs = vec![OutputDesc {
            name: "transfer",
            encoding: inputs.get("data").copied().unwrap_or(Encoding::Event),
        }];
        if inputs.contains_key("ready") {
            outputs.push(OutputDesc {
                name: "stall",
                encoding: Encoding::Bits(1),
            });
        }
        outputs
    }

    fn run(
        &self,
        spec: &DecoderSpec,
        inputs: &BTreeMap<&str, Input>,
        _timing: Timing,
        cancel: &AtomicBool,
    ) -> Result<Vec<DerivedSignal>> {
        let rising = spec.choice(&PARAMS[0]) == "rising";
        let clk = inputs["clk"].data;
        let mut valid = Sampler::new(inputs["valid"].data);
        let mut ready = inputs.get("ready").map(|i| Sampler::new(i.data));
        let data = inputs.get("data");
        let mut data_sampler = data.map(|i| Sampler::new(i.data));
        let unknown_data = data.map(|i| match i.encoding {
            Encoding::Bits(w) => Value::Bits(Bits::Logic(vec![Logic::X; w as usize].into())),
            _ => Value::Gap,
        });

        let mut transfer = DerivedBuilder::new();
        let mut stall = DerivedBuilder::new();
        // Whether the last transfer still shows, so the next idle edge ends it.
        let mut showing = false;
        // The stall level on show, None for x.
        let mut stalled: Option<Option<bool>> = None;
        let mut level: Option<bool> = None;
        // Where the cycle that ends at the next edge starts.
        let mut cycle_start = None;
        for k in 0..clk.change_count() {
            if k.is_multiple_of(CHECK_EVERY) && cancel.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            let next = clk.value(k).as_logic().and_then(Logic::as_bool);
            // Only a change from the other known level is an edge. The first
            // value is where the trace starts, and a clock that leaves x or z
            // for the edge's level, as before a reset, makes no transfer.
            let edge = next == Some(rising) && level == Some(!rising);
            level = next;
            if !edge {
                continue;
            }
            let t = clk.time_at(k);
            // The first cycle starts where the clock last changed.
            let start = cycle_start.unwrap_or_else(|| clk.time_at(k - 1));
            cycle_start = Some(t);
            // None for x or z.
            let v = valid.level_before(t).as_bool();
            let r = match ready.as_mut() {
                Some(s) => s.level_before(t).as_bool(),
                None => Some(true),
            };
            match and(v, r) {
                Some(true) => match &mut data_sampler {
                    Some(sampler) => {
                        let value = sampler.before(t);
                        let value = match value {
                            Some(v) if !v.is_gap() => v,
                            _ => unknown_data.clone().unwrap_or(Value::Gap),
                        };
                        transfer.push(start, value);
                        showing = true;
                    }
                    None => transfer.push(t, Value::Event),
                },
                None if unknown_data.is_some() => {
                    transfer.push(start, unknown_data.clone().unwrap_or(Value::Gap));
                    showing = true;
                }
                _ if showing => {
                    transfer.push(start, Value::Gap);
                    showing = false;
                }
                _ => {}
            }
            if ready.is_some() {
                let s = and(v, r.map(|r| !r));
                if stalled != Some(s) {
                    let value = match s {
                        Some(s) => Value::Bits(Bits::Word {
                            width: 1,
                            value: s as u128,
                        }),
                        None => Value::Bits(Bits::Logic(vec![Logic::X].into())),
                    };
                    stall.push(start, value);
                    stalled = Some(s);
                }
            }
        }
        // After the last edge nothing is known.
        if let Some(last) = cycle_start {
            if showing {
                transfer.push(last, Value::Gap);
            }
            if stalled.is_some() {
                stall.push(last, Value::Gap);
            }
        }
        let mut outputs = vec![transfer.finish()];
        if ready.is_some() {
            outputs.push(stall.finish());
        }
        Ok(outputs)
    }
}

/// Both high, with x for unknown: known low wins over unknown.
fn and(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::ParamValue;
    use crate::derive::testing::{Changes, bit, changes, levels, timing};
    use crate::source::SignalData;

    fn word(v: u128) -> Value<'static> {
        crate::derive::testing::word(8, v)
    }

    /// A clock with edges every 5 ticks: low at 0, high at 5, low at 10...
    fn clock(cycles: usize) -> Changes {
        levels(&"01".repeat(cycles), 5)
    }

    fn run(
        clk: &Changes,
        valid: &Changes,
        ready: Option<&Changes>,
        data: Option<&Changes>,
        edge: &str,
    ) -> Vec<DerivedSignal> {
        let mut inputs = BTreeMap::new();
        let one = |d| Input {
            encoding: Encoding::Bits(1),
            data: d,
        };
        inputs.insert("clk", one(clk));
        inputs.insert("valid", one(valid));
        if let Some(r) = ready {
            inputs.insert("ready", one(r));
        }
        if let Some(d) = data {
            inputs.insert(
                "data",
                Input {
                    encoding: Encoding::Bits(8),
                    data: d,
                },
            );
        }
        let mut spec = DecoderSpec {
            name: "hs".into(),
            kind: "handshake".into(),
            program: None,
            inputs: BTreeMap::new(),
            params: BTreeMap::new(),
        };
        spec.params.insert("edge".into(), ParamValue::Str(edge.into()));
        Handshake
            .run(&spec, &inputs, timing(100), &AtomicBool::new(false))
            .unwrap()
    }

    #[test]
    fn transfers_carry_the_data_sampled_before_the_edge() {
        // Rising edges at 5, 15, 25, 35 and 45.
        let clk = clock(5);
        // Valid from 3 to 23, ready from 13. Data changes at the edges, as a
        // register driven by the same clock does.
        let valid = Changes(vec![(0, bit('0')), (3, bit('1')), (23, bit('0'))]);
        let ready = Changes(vec![(0, bit('0')), (13, bit('1'))]);
        let data = Changes(vec![(0, word(1)), (15, word(2)), (25, word(3))]);
        let out = run(&clk, &valid, Some(&ready), Some(&data), "rising");
        assert_eq!(out.len(), 2);
        // Edge 5: valid, not ready, a stall. Edge 15: both, data 1, as the 2
        // comes with the edge. Edge 25: valid fell at 23, so idle. Each
        // shows over the cycle that ends at its edge, the first one from
        // where the clock last changed.
        assert_eq!(changes(&out[0]), vec![(5, word(1)), (15, Value::Gap)]);
        let level = |b: bool| {
            Value::Bits(Bits::Word {
                width: 1,
                value: b as u128,
            })
        };
        // After the last edge at 45, nothing is known.
        assert_eq!(
            changes(&out[1]),
            vec![(0, level(true)), (5, level(false)), (45, Value::Gap)]
        );
    }

    #[test]
    fn back_to_back_transfers_are_one_change_each() {
        let clk = clock(4);
        let valid = levels("1", 1);
        let data = Changes(vec![(0, word(7))]);
        let out = run(&clk, &valid, None, Some(&data), "rising");
        assert_eq!(out.len(), 1, "no stall output without ready");
        // The same value on every beat still makes a change per beat.
        assert_eq!(
            changes(&out[0]),
            vec![
                (0, word(7)),
                (5, word(7)),
                (15, word(7)),
                (25, word(7)),
                (35, Value::Gap)
            ]
        );
    }

    #[test]
    fn without_data_each_transfer_is_an_event_and_x_has_none() {
        let clk = clock(3);
        // x at the first edge, high at the second, low at the third.
        let valid = Changes(vec![(0, bit('x')), (10, bit('1')), (20, bit('0'))]);
        let out = run(&clk, &valid, None, None, "rising");
        assert_eq!(changes(&out[0]), vec![(15, Value::Event)]);
    }

    #[test]
    fn falling_edges_and_unknown_data() {
        // Falling edges at 10, 20 and 30.
        let clk = clock(4);
        let valid = levels("1", 1);
        let data = Changes(vec![(12, word(9))]);
        let out = run(&clk, &valid, None, Some(&data), "falling");
        let x = Value::Bits(Bits::Logic(vec![Logic::X; 8].into()));
        assert_eq!(
            changes(&out[0]),
            vec![(5, x), (10, word(9)), (20, word(9)), (30, Value::Gap)]
        );
    }

    #[test]
    fn a_repeated_clock_level_is_no_edge() {
        let clk = Changes(vec![(0, bit('0')), (5, bit('1')), (7, bit('1')), (10, bit('0'))]);
        let valid = levels("1", 1);
        let out = run(&clk, &valid, None, None, "rising");
        assert_eq!(changes(&out[0]), vec![(5, Value::Event)]);
    }

    #[test]
    fn a_clock_leaving_x_is_no_edge() {
        // x until 3, then high: the first rising edge is the one at 15.
        let clk = Changes(vec![
            (0, bit('x')),
            (3, bit('1')),
            (10, bit('0')),
            (15, bit('1')),
            (20, bit('0')),
        ]);
        // Valid is x until the reset lets go at 5, which would show an x
        // transfer at 3 were that an edge.
        let valid = Changes(vec![(0, bit('x')), (5, bit('1'))]);
        let data = Changes(vec![(0, word(7))]);
        let out = run(&clk, &valid, None, Some(&data), "rising");
        assert_eq!(changes(&out[0]), vec![(10, word(7)), (15, Value::Gap)]);
    }

    #[test]
    fn a_cancelled_run_stops() {
        let clk = clock(2);
        let valid = levels("1", 1);
        let mut inputs = BTreeMap::new();
        for (port, data) in [("clk", &clk), ("valid", &valid)] {
            inputs.insert(
                port,
                Input {
                    encoding: Encoding::Bits(1),
                    data: data as &dyn SignalData,
                },
            );
        }
        let spec = DecoderSpec {
            name: "hs".into(),
            kind: "handshake".into(),
            program: None,
            inputs: BTreeMap::new(),
            params: BTreeMap::new(),
        };
        assert!(
            Handshake
                .run(&spec, &inputs, timing(100), &AtomicBool::new(true))
                .is_err()
        );
    }

    #[test]
    fn x_on_valid_or_ready_shows_the_transfer_and_stall_as_x() {
        // Rising edges at 5, 15, 25 and 35.
        let clk = clock(4);
        // Valid is x until 10, as before a reset. Ready is x from 20 to 30.
        let valid = Changes(vec![(0, bit('x')), (10, bit('1'))]);
        let ready = Changes(vec![(0, bit('1')), (20, bit('x')), (30, bit('0'))]);
        let data = Changes(vec![(0, word(1))]);
        let out = run(&clk, &valid, Some(&ready), Some(&data), "rising");
        let x = Value::Bits(Bits::Logic(vec![Logic::X; 8].into()));
        // Edge 5: valid x. Edge 15: a transfer. Edge 25: ready x. Edge 35:
        // ready low, a stall.
        assert_eq!(
            changes(&out[0]),
            vec![(0, x.clone()), (5, word(1)), (15, x), (25, Value::Gap)]
        );
        let level = |b: bool| {
            Value::Bits(Bits::Word {
                width: 1,
                value: b as u128,
            })
        };
        // With ready high there is no stall, whatever valid is.
        let x1 = Value::Bits(Bits::Logic(vec![Logic::X].into()));
        assert_eq!(
            changes(&out[1]),
            vec![(0, level(false)), (15, x1), (25, level(true)), (35, Value::Gap)]
        );
    }
}
