---
title: Command line
description: Drive a running Weft from scripts, Makefiles, editors, test runners and coding agents.
---

The `weft` command lets scripts, Makefiles, editors and test runners control a running Weft. Each
command goes to a Weft window, and `weft FILE` starts Weft if none is running.
[Install](/docs/install/#the-weft-command) says how to get the command for each kind of install.

## Opening files

```sh
weft sim.fst                     # opens in a new window, or starts Weft
weft sim.fst --add top.cpu.pc --zoom 1us..2us --goto 1.5us --marker 1.2us:fail
weft sim.fst --add top.cpu --recursive  # adds the scope with its nested scopes
weft sim.fst old.gtkw            # opens it with a saved view, .weft or .gtkw
weft view layout.weft            # applies a saved view to the open file
weft view old.gtkw               # or a GTKWave save file
weft save                        # saves the view to its .weft file
weft save layout.weft            # or to another file, which becomes the view's file
weft export fail.png             # a picture of every row in the time range on screen, or .svg
weft reload
weft sim.fst --no-focus          # opens or reloads behind the window you're working in
weft                             # opens an empty window
weft list                        # lists the open windows
weft close                       # closes the window
weft quit                        # quits Weft
```

## Rows

```sh
weft add top.cpu.pc 'top.alu.*'  # exact paths, scopes and globs
weft add 'top.**.valid'          # ** crosses scopes
weft add top.cpu --recursive     # a scope as a group, with its nested scopes
weft add '(0)top.cpu.irq[7:0]'   # one bit, counted from the left, so irq[7]
weft remove 'top.alu.*'
weft remove core/cpu/            # a group and its rows, named the way weft rows prints it
```

## Time and markers

```sh
weft goto 1.2us                  # a time with a unit, or a number of ticks
weft zoom 1us 2us                # or: weft zoom fit
weft marker 3.4us fail
weft marker --remove fail        # or: weft marker --clear
weft baseline 1us                # or: weft baseline --clear
```

A time finer than the file's timescale goes to the nearest tick, so `1.2345ns` in a 1 ns file is
`1ns`. A time without a unit counts ticks, so it has to be a whole number: `1.5` is an error.

## Value names

[Value maps](/docs/value-maps/) and [value filters](/docs/value-filters/):

```sh
weft map fsm.txt                 # loads a value map
weft map opcodes.txt top.cpu.op  # and shows these rows with it
weft add top.cpu.state --map fsm.txt
weft sim.fst --map fsm.txt --add 'top.**.state'  # the rows the map's # signals: lines name
weft filter ./rv-disasm top.cpu.instr            # starts a value filter for these rows
weft filter python3 'top.**.ir' --name rv -- disasm.py  # a script and its arguments
weft filter ./fsm-names --radix bin top.fsm.state       # sends it the values in binary
weft filter ./rv-disasm --signals 'top.**.instr_q'      # for buses on Automatic
weft add top.cpu.instr --filter ./rv-disasm
```

## Decoders

[Built-in decoders](/docs/decoders/), decoders from the [project file](/docs/project-file/) and
[decoder programs](/docs/decoder-programs/):

```sh
weft decode uart -i line=top.uart.tx -s baud=115200   # a built-in decoder
weft decode console                                   # a decoder from weft.toml, by name
weft decode console --name slow -s baud=500000        # a copy with other settings
weft decode --run ./packets.py -i clk=top.clk -i data=top.bus.data
weft decode --list                                    # every kind, and the project's decoders
```

## Reading from the window

These commands read from the window and print one item per line, or JSON with `--json`, for scripts
and coding agents:

```sh
weft signals                     # every signal path in the open file
weft signals 'top.cpu.*'         # only those matching paths, scopes or globs
weft cursor                      # the cursor time, like 1.5us
weft get top.fsm.state           # its value at the cursor, as its row shows it
weft get top.cpu.pc @2us --radix dec  # at another time, in another radix
weft get 'top.alu.*' --json      # several, with their paths
weft get                         # every signal row at the cursor
weft get @uart.rx                # a decoder output, by its row's path
weft rows                        # the rows of the view, each group as NAME/ above its rows
```

`get` with a single signal path prints only the value, so `state=$(weft get top.fsm.state)` works.
Several signals, a scope or a glob print a path and a value on each line, so a
`while read path value` loop can split them.

Values come out the way their rows show them, value names included. Signals without a row use the
default radix. `--radix` prints plain numbers instead: `bin`, `hex`, `oct`, `dec`, `sdec`, `ascii`,
`float`, `time` or `pop`. Before a signal's first change its value is `-`, or `null` in JSON.

`add` tells you how many signals it added, unless you pass `--quiet`.

## Starting Weft

When you pass flags after the file, `weft FILE` returns once they've been applied, even if it had to
start Weft first. Your script gets an exit code and carries on while the window stays open. If no
window is running, `weft FILE` and plain `weft` start Weft in the background and give you your shell
prompt back, like other editors do.

- `--foreground` keeps Weft in the terminal instead, with its log output, until it quits. That Weft
  runs on its own, apart from one that's already running.
- `--new` opens the file in a new window, even if a window shows it already.

## Rerunning after a simulation

Opening a file brings its window to the front. If the file is already open and has changed, Weft
reloads it and keeps your view. With `--no-focus` the focus stays where it is, even when Weft has to
start, so a Makefile that reopens the waveform after every simulation leaves you in your editor.

A script can run the same commands after every simulation:

- `add` skips signals that are already shown,
- a named marker moves to its new time instead of showing up twice,
- `map` reads a map that's already loaded again,
- `filter` restarts a filter that's already running.

## Windows

One Weft holds all your windows. `weft FILE` opens the file in a new window, unless a window shows it
already, which then comes to the front, or the window you used last is empty, which then takes it.
Other commands go to the window you used last.

`weft list` names each window `PID-N`, after the process id and the window's number. Pick a window
with `-w PID-N` or `-w FILE`, or with the `WEFT_WINDOW` variable. `-w PID` picks the window of that
process you used last.

## Exit codes

| Code | When |
| --- | --- |
| `0` | the command did what it said |
| `1` | the command failed, or something didn't match |
| `2` | the arguments were wrong |
| `3` | no Weft window could take the command: none is running, `-w` names none, the window is of another version, or a new one didn't start |

A time outside the file counts as a mismatch. `goto` and `marker` go to the nearest end of the file,
`zoom` shows the part of the range that's in the file, and the command prints a warning and exits
with 1.

To talk to Weft without the `weft` command, use [the socket protocol](/docs/socket/).
