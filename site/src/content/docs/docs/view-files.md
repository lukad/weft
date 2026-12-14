---
title: View files
description: The fields of a .weft view file, for scripts that read or write one.
---

A `.weft` file is TOML. :menu[File > Save View] and [`weft save`](/docs/command-line/) write one, and
scripts can too. This one opens a failing test with the cursor on the failure:

```toml title="fail.weft"
version = 6
waveform = "build/sim.fst"
cursor = 1200
baseline = 1000

[viewport]
start = 900.0
ticks_per_px = 2.5

[[signals]]
group = "cpu"

[[signals]]
path = "top.cpu.pc[31:0]"
depth = 1
alias = "PC"

[[signals]]
path = "top.cpu.state[1:0]"
depth = 1
map = "fsm.map"

[[signals]]
path = "(0)top.cpu.irq[7:0]"
color = 3

[[markers]]
name = "fail"
time = 1200
```

Every field but `version` can be left out. Times are ticks of the waveform's timescale, so in a 1 ns
file `1200` is 1.2 µs. Paths of files and programs are relative to the view file, or absolute.

Weft reads its own version of the format and older ones, and always writes its own.

## Top level

| Field | Value |
| --- | --- |
| `version` | the format version, currently `6` |
| `waveform` | the waveform, which opens along with the view |
| `cursor` | the cursor's time |
| `baseline` | the baseline's time |
| `maps` | [value map](/docs/value-maps/) files to load, in order |
| `project_decoders` | names of the decoders from [`weft.toml`](/docs/project-file/) that the view shows |
| `[viewport]` | the zoom: `start` is the time at the left edge, `ticks_per_px` how many ticks one pixel spans |
| `[[filters]]` | [value filters](/docs/value-filters/), with the fields of a filter in [`weft.toml`](/docs/project-file/) |
| `[[decoders]]` | [decoders](/docs/decoders/), with `name`, `kind`, `inputs` and `params` as in `weft.toml`. A [decoder program](/docs/decoder-programs/) also has a `program`, with the fields of a filter. |
| `[[signals]]` | the rows, top to bottom |
| `[[markers]]` | markers, each with a `name` and a `time` |

## Rows

A row is a signal with a `path`, or a group header with a `group` name. The rows below a group with a
greater `depth` are inside it.

| Field | Value |
| --- | --- |
| `path` | the signal's full path, like `top.cpu.pc[31:0]` |
| `group` | the group's name, for a group header |
| `collapsed` | `true` for a folded group |
| `depth` | how many groups the row is in, `0` at the top |
| `radix` | `bin`, `hex`, `oct`, `unsigned`, `signed`, `ascii`, `float`, `time` or `popcount` |
| `frac_bits` | fraction bits of a fixed point value, with `unsigned` or `signed` |
| `invert`, `reverse` | `true` to invert or reverse the bits |
| `gray` | `decode` or `encode` Gray code |
| `color` | `0` to `7`: green, blue, cyan, yellow, orange, pink, purple and gray |
| `alias` | the name shown instead of the signal's |
| `height` | the height in rows, `1` to `8` |
| `analog` | draw it as a trace: `{ interpolation = "step" or "linear", scale = "signal" or "visible" }` |
| `map` | a value map file for this row |
| `filter` | a value filter for this row, as an inline table with the fields of a filter |
| `project_filter` | the name of a filter from `weft.toml` for this row |
| `map_off` | `true` to show no value names |
| `shift` | ticks to delay the values by, negative to show them earlier |

Besides plain signals, a `path` can name:

- One bit of a vector, counted from the left. `(0)top.cpu.irq[7:0]` is `irq[7]`.
- Bits combined into a vector, the way Slice Bus writes them:
  `#{top.count[7:4]} (0)top.count[7:0] (1)top.count[7:0] (2)top.count[7:0] (3)top.count[7:0]`.
- A decoder's output. `@console.data` is the output `data` of the decoder named `console`.
