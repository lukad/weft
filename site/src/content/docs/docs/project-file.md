---
title: Project file
description: A weft.toml gives every waveform in its folder the same value maps, filters and decoders.
---

A `weft.toml` file gives every waveform in its folder, and in all the folders below it, the same value
maps, filters and decoders, without setting up a view first. Keep it with the code that produces the
waveforms, and everyone who opens one gets the same names on every simulation run:

```toml title="weft.toml"
[[maps]]
path = "tools/fsm_states.map"
signals = ["top.**.state_q"]      # adds to the map's own # signals: lines

[[filters]]
program = "python3"
args = ["tools/rv-disasm.py", "--elf=./build/fw.elf"]
signals = ["top.cpu.**.instr_q"]
radix = "hex"                     # optional, as is name
name = "rv-disasm"

[[decoders]]                      # see Decoders
name = "console"
kind = "uart"
inputs = { line = "top.uart.tx" }
params = { baud = 1000000 }
```

## Which file applies

Weft uses the `weft.toml` in the waveform's folder, or else the one in the nearest folder above it. On
macOS and Linux it skips a file that another user owns, the way git does with repositories.

When the file changes, Weft reads it again. If something is wrong with it, a notification says what and
on which line. If a project file appears or goes away, Weft picks that up on the next reload.

## Maps and filters

- Paths are relative to the project file. Filter arguments follow the same rule as in the
  [dialog](/docs/value-filters/#starting-a-filter), starting from the project file's folder: arguments
  that start with `./` or `../`, or that name a file that exists there, are paths. A bare program name
  like `python3` is looked up on the PATH.
- A filter starts as soon as a row needs it, but only once you [trust](/docs/folder-trust/) the
  project's folder, the same as a filter from a view.
- The project's maps and filters show up in :ui[Value Names] under the heading :ui[From weft.toml], where
  you can pick one for a row by hand. Views leave them to the project file: a row that picked a project
  filter stores only its name, so it follows any edits to the file. Two
  filters therefore need different names. If both run the same program, give one of them a `name`.

## Decoders

The project's [decoders](/docs/decoders/) are listed under :ui[Decoders] in the sidebar, below the
signals, and under :ui[From weft.toml] at the top of the :ui[Add Decoder] dialog. A decoder shows up in
the view once you add it from there or with [`weft decode NAME`](/docs/command-line/#decoders). The view
stores only its name, so it follows edits to the file until you change the decoder in the view.
