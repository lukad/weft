//! SPI: words shifted on a clock while chip select is active.
//!
//! The mode sets the sampling edge: rising for modes 0 and 3, falling for
//! 1 and 2. Data is read just before that edge. A word shows from its first
//! bit to the start of the next word, or until chip select lets go. A
//! change of chip select starts a new transfer. A word cut short there, or
//! by the end of the file, shows with `x` for the bits it lacks, and the
//! `error` output says so. Without chip select every edge counts.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};

use super::{
    Choice, DecoderKind, DecoderSpec, DerivedBuilder, DerivedSignal, Input, OutputDesc, Param, ParamKind, Port,
    PortKind, Sampler, Timing, bits_value,
};
use crate::model::{Encoding, Time};
use crate::query::change_at_from;
use crate::value::{Logic, Value};

/// The output that tells of words cut short.
const ERROR: &str = "error";

/// Clock changes between checks for a cancelled run.
const CHECK_EVERY: usize = 1 << 16;

pub struct Spi;

/// The ports that carry data, which become the outputs of the same names.
const DATA_PORTS: [&str; 2] = ["mosi", "miso"];

const PORTS: &[Port] = &[
    Port {
        name: "sclk",
        title: "Clock",
        kind: PortKind::Bit,
        optional: false,
        hints: &["sclk", "sck", "spi_clk", "spi_sck", "clk"],
    },
    Port {
        name: "mosi",
        title: "MOSI",
        kind: PortKind::Bit,
        optional: true,
        hints: &["mosi", "copi", "sdo", "dout", "si"],
    },
    Port {
        name: "miso",
        title: "MISO",
        kind: PortKind::Bit,
        optional: true,
        hints: &["miso", "cipo", "sdi", "din", "so"],
    },
    Port {
        name: "cs",
        title: "Chip Select",
        kind: PortKind::Bit,
        optional: true,
        hints: &["cs", "cs_n", "csn", "ncs", "cs_b", "ss", "ss_n", "nss", "csb"],
    },
];

const MODE: Param = Param {
    name: "mode",
    title: "Mode (CPOL, CPHA)",
    kind: ParamKind::Choice(&[
        Choice {
            key: "0",
            title: "0 (0, 0)",
        },
        Choice {
            key: "1",
            title: "1 (0, 1)",
        },
        Choice {
            key: "2",
            title: "2 (1, 0)",
        },
        Choice {
            key: "3",
            title: "3 (1, 1)",
        },
    ]),
};

const CS_ACTIVE: Param = Param {
    name: "cs_active",
    title: "Chip Select Active",
    kind: ParamKind::Choice(&[
        Choice {
            key: "low",
            title: "Low",
        },
        Choice {
            key: "high",
            title: "High",
        },
    ]),
};

const ORDER: Param = Param {
    name: "order",
    title: "Bit Order",
    kind: ParamKind::Choice(&[
        Choice {
            key: "msb",
            title: "MSB First",
        },
        Choice {
            key: "lsb",
            title: "LSB First",
        },
    ]),
};

const BITS: Param = Param {
    name: "bits",
    title: "Word Size",
    kind: ParamKind::Number {
        default: 8,
        min: 1,
        max: 128,
        unit: "bits",
    },
};

const PARAMS: &[Param] = &[MODE, CS_ACTIVE, ORDER, BITS];

impl DecoderKind for Spi {
    fn key(&self) -> &'static str {
        "spi"
    }

    fn title(&self) -> &'static str {
        "SPI"
    }

    fn summary(&self) -> &'static str {
        "Words on MOSI and MISO, read on the clock edge the mode sets."
    }

    fn ports(&self) -> &'static [Port] {
        PORTS
    }

    fn params(&self) -> &'static [Param] {
        PARAMS
    }

    fn check(&self, inputs: &BTreeMap<&str, Encoding>) -> Result<()> {
        if !DATA_PORTS.iter().any(|p| inputs.contains_key(p)) {
            bail!("SPI decoders need a signal on MOSI, MISO or both");
        }
        Ok(())
    }

    fn outputs(&self, spec: &DecoderSpec, inputs: &BTreeMap<&str, Encoding>) -> Vec<OutputDesc> {
        let encoding = Encoding::Bits(spec.number(&BITS) as u32);
        DATA_PORTS
            .iter()
            .filter(|p| inputs.contains_key(*p))
            .map(|&name| OutputDesc { name, encoding })
            .chain([OutputDesc {
                name: ERROR,
                encoding: Encoding::String,
            }])
            .collect()
    }

    fn run(
        &self,
        spec: &DecoderSpec,
        inputs: &BTreeMap<&str, Input>,
        _timing: Timing,
        cancel: &AtomicBool,
    ) -> Result<Vec<DerivedSignal>> {
        let mode = spec.choice(&MODE);
        let rising = mode == "0" || mode == "3";
        let active = spec.choice(&CS_ACTIVE) == "high";
        let lsb_first = spec.choice(&ORDER) == "lsb";
        let width = spec.number(&BITS) as usize;
        let sclk = inputs["sclk"].data;
        let cs = inputs.get("cs").map(|i| i.data);
        let mut cs_sampler = cs.map(Sampler::new);
        let mut lanes: Vec<Lane> = DATA_PORTS
            .iter()
            .filter_map(|p| inputs.get(p))
            .map(|i| Lane {
                sampler: Sampler::new(i.data),
                bits: Vec::with_capacity(width),
                out: DerivedBuilder::new(),
            })
            .collect();
        let mut errors = DerivedBuilder::new();

        // The start of the word being read, and whether a word shows.
        let mut word_start: Option<Time> = None;
        let mut showing = false;
        // The last chip select change before the last edge, to see it change.
        let mut cs_k: Option<usize> = None;
        let mut last_edge: Option<Time> = None;
        let mut prev_edge: Option<Time> = None;
        let mut level: Option<bool> = None;
        for k in 0..sclk.change_count() {
            if k.is_multiple_of(CHECK_EVERY) && cancel.load(Ordering::Relaxed) {
                bail!("stopped");
            }
            let next = sclk.value(k).as_logic().and_then(Logic::as_bool);
            // Only a change from the other known level is an edge. A clock
            // that leaves x or z for the sampling level reads no bit.
            let edge = next == Some(rising) && level == Some(!rising);
            level = next;
            if !edge {
                continue;
            }
            let t = sclk.time_at(k);
            if let (Some(cs), Some(sampler)) = (cs, cs_sampler.as_mut()) {
                let k_now = (t > 0 && cs.change_count() > 0 && cs.time_at(0) < t)
                    .then(|| change_at_from(cs, t - 1, cs_k.unwrap_or(0)));
                if k_now != cs_k {
                    // Chip select changed since the last edge: a new transfer.
                    let released = cs_k.map_or(t, |k| cs.time_at(k + 1));
                    if let Some(start) = word_start.filter(|_| !lanes[0].bits.is_empty()) {
                        cut_short(&mut lanes, &mut errors, start, released, width, lsb_first);
                        showing = false;
                    } else if showing {
                        for lane in &mut lanes {
                            lane.out.push(released, Value::Gap);
                        }
                        showing = false;
                    }
                    word_start = None;
                    for lane in &mut lanes {
                        lane.bits.clear();
                    }
                    cs_k = k_now;
                }
                if sampler.level_before(t).as_bool() != Some(active) {
                    continue;
                }
            }
            prev_edge = last_edge;
            last_edge = Some(t);
            let start = *word_start.get_or_insert(t);
            for lane in &mut lanes {
                let bit = lane.sampler.level_before(t);
                lane.bits.push(bit);
            }
            if lanes[0].bits.len() == width {
                for lane in &mut lanes {
                    if lsb_first {
                        lane.bits.reverse();
                    }
                    lane.out.push(start, bits_value(&lane.bits));
                    lane.bits.clear();
                }
                showing = true;
                word_start = None;
            }
        }
        // Chip select letting go after the last edge ends the last word,
        // else one bit time past the last edge.
        let released = cs.zip(last_edge).and_then(|(cs, last)| {
            let k = cs_k.map_or(0, |k| k + 1);
            (k < cs.change_count() && cs.time_at(k) > last).then(|| cs.time_at(k))
        });
        let end = released
            .or_else(|| last_edge.zip(prev_edge).map(|(last, prev)| last + (last - prev)))
            .or(last_edge.map(|last| last + 1));
        if let Some(start) = word_start.filter(|_| !lanes[0].bits.is_empty()) {
            cut_short(
                &mut lanes,
                &mut errors,
                start,
                end.unwrap_or(start + 1),
                width,
                lsb_first,
            );
        } else if showing && let Some(end) = end {
            for lane in &mut lanes {
                lane.out.push(end, Value::Gap);
            }
        }
        let mut outputs: Vec<DerivedSignal> = lanes.into_iter().map(|l| l.out.finish()).collect();
        outputs.push(errors.finish());
        Ok(outputs)
    }
}

/// Shows the word being read, which ends at `end` with too few bits, with
/// `x` for the bits it lacks, and says so on `errors`.
fn cut_short(lanes: &mut [Lane], errors: &mut DerivedBuilder, start: Time, end: Time, width: usize, lsb_first: bool) {
    let got = lanes[0].bits.len();
    for lane in lanes.iter_mut() {
        let mut bits = std::mem::take(&mut lane.bits);
        // The bits read are the word's first: its top ones, or with the
        // least significant first, its bottom ones.
        bits.resize(width, Logic::X);
        if lsb_first {
            bits.reverse();
        }
        lane.out.push(start, bits_value(&bits));
        lane.out.push(end, Value::Gap);
        lane.bits = Vec::with_capacity(width);
    }
    errors.push(start, Value::Str(format!("cut short, {got} of {width} bits").into()));
    errors.push(end, Value::Gap);
}

/// One data line being read.
struct Lane<'a> {
    sampler: Sampler<'a>,
    bits: Vec<Logic>,
    out: DerivedBuilder,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::ParamValue;
    use crate::derive::testing::{Changes, changes, inputs, levels, spec, timing, wave, word};
    use crate::value::Bits;

    fn run(signals: &[(&str, &Changes)], params: &[(&str, ParamValue)]) -> Vec<DerivedSignal> {
        Spi.run(
            &spec("spi", params),
            &inputs(signals, &[]),
            timing(200),
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    /// A clock low at 0 that rises at 5, 15, 25 and so on.
    fn clock(cycles: usize) -> Changes {
        levels(&"01".repeat(cycles), 5)
    }

    #[test]
    fn a_word_shows_until_chip_select_lets_go() {
        let clk = clock(10);
        let mosi = levels("1010010111", 10);
        let miso = levels("0011110000", 10);
        let cs = wave(&[(0, '1'), (2, '0'), (83, '1')]);
        let out = run(&[("sclk", &clk), ("mosi", &mosi), ("miso", &miso), ("cs", &cs)], &[]);
        assert_eq!(changes(&out[0]), vec![(5, word(8, 0xa5)), (83, Value::Gap)]);
        assert_eq!(changes(&out[1]), vec![(5, word(8, 0x3c)), (83, Value::Gap)]);
    }

    #[test]
    fn words_follow_each_other_without_chip_select() {
        let clk = clock(8);
        let mosi = levels("00011000", 10);
        let out = run(
            &[("sclk", &clk), ("mosi", &mosi)],
            &[("bits", ParamValue::Int(4)), ("order", ParamValue::Str("lsb".into()))],
        );
        // The last word ends a clock period after its last edge.
        assert_eq!(
            changes(&out[0]),
            vec![(5, word(4, 0x8)), (45, word(4, 0x1)), (85, Value::Gap)]
        );
    }

    #[test]
    fn mode_one_reads_on_falling_edges() {
        let clk = clock(9);
        // Data changes on the rising edges, at 5, 15 and so on.
        let mosi = Changes(
            "11000011"
                .chars()
                .enumerate()
                .map(|(i, c)| (5 + 10 * i as Time, crate::derive::testing::bit(c)))
                .collect(),
        );
        let out = run(
            &[("sclk", &clk), ("mosi", &mosi)],
            &[("mode", ParamValue::Str("1".into()))],
        );
        assert_eq!(changes(&out[0]), vec![(10, word(8, 0xc3)), (90, Value::Gap)]);
    }

    #[test]
    fn a_clock_leaving_x_for_its_idle_level_reads_no_bit() {
        // Mode 1 idles low and reads on falling edges. The clock is x until
        // 3, as before a reset, then idles low until the first rise at 5.
        let mut clk = clock(9);
        clk.0[0].1 = crate::derive::testing::bit('x');
        clk.0.insert(1, (3, crate::derive::testing::bit('0')));
        let mosi = Changes(
            "11000011"
                .chars()
                .enumerate()
                .map(|(i, c)| (5 + 10 * i as Time, crate::derive::testing::bit(c)))
                .collect(),
        );
        let out = run(
            &[("sclk", &clk), ("mosi", &mosi)],
            &[("mode", ParamValue::Str("1".into()))],
        );
        assert_eq!(changes(&out[0]), vec![(10, word(8, 0xc3)), (90, Value::Gap)]);
    }

    #[test]
    fn a_word_cut_short_shows_what_came_and_says_so() {
        let clk = clock(12);
        let mosi = levels("111010101010", 10);
        let cs = wave(&[(0, '1'), (2, '0'), (33, '1'), (42, '0')]);
        let out = run(&[("sclk", &clk), ("mosi", &mosi), ("cs", &cs)], &[]);
        // Three bits, then chip select lets go at 33.
        let x = |c: char| crate::derive::testing::bit(c).as_logic().unwrap();
        let partial = Value::Bits(Bits::Logic("111xxxxx".chars().map(x).collect::<Vec<_>>().into()));
        assert_eq!(
            changes(&out[0]),
            vec![(5, partial), (33, Value::Gap), (45, word(8, 0xaa)), (125, Value::Gap)]
        );
        assert_eq!(
            changes(&out[1]),
            vec![(5, Value::Str("cut short, 3 of 8 bits".into())), (33, Value::Gap)]
        );
    }

    #[test]
    fn a_word_the_file_cuts_short_fills_its_low_bits_last() {
        // Three bits, least significant first, then the file ends.
        let clk = clock(3);
        let mosi = levels("101", 10);
        let out = run(
            &[("sclk", &clk), ("mosi", &mosi)],
            &[("order", ParamValue::Str("lsb".into())), ("bits", ParamValue::Int(4))],
        );
        let x = |c: char| crate::derive::testing::bit(c).as_logic().unwrap();
        let partial = Value::Bits(Bits::Logic("x101".chars().map(x).collect::<Vec<_>>().into()));
        // One bit time past the last edge at 25.
        assert_eq!(changes(&out[0]), vec![(5, partial), (35, Value::Gap)]);
        assert_eq!(changes(&out[1])[0], (5, Value::Str("cut short, 3 of 4 bits".into())));
    }

    #[test]
    fn spi_needs_a_data_line() {
        assert!(Spi.check(&BTreeMap::from([("sclk", Encoding::Bits(1))])).is_err());
        let both = BTreeMap::from([("mosi", Encoding::Bits(1)), ("miso", Encoding::Bits(1))]);
        let names: Vec<_> = Spi.outputs(&spec("spi", &[]), &both).iter().map(|o| o.name).collect();
        assert_eq!(names, ["mosi", "miso", "error"]);
    }
}
