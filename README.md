# Weft

A fast, friendly waveform viewer. Weft opens VCD, FST and GHW files, scrolls through thousands of
signals smoothly and remembers your view (signals, formats, markers) for every file. A view can also
be saved as a `.weft` file to keep or share, and GTKWave's `.gtkw` save files open too.

## Install

Downloads for every release are on the [releases page](https://github.com/lukad/weft/releases).

### macOS (Apple silicon)

With Homebrew:

```sh
brew install lukad/tap/weft
```

Or download `Weft-<version>-macos-arm64.dmg`, open it and drag Weft into Applications. The app is
signed and notarized.

### Windows (x64)

- `Weft-<version>-windows-x64-setup.exe` installs Weft for your user (no admin rights needed) and can
  associate `.vcd`, `.fst`, `.ghw` and `.weft` files with it.
- `Weft-<version>-windows-x64-portable.zip` holds a single `weft.exe` that runs without installing.

The builds are not code signed yet, so SmartScreen may warn on first launch. Choose "More info" and
then "Run anyway".

### Linux (x86-64)

- `Weft-<version>-linux-x86_64.AppImage`: make it executable (`chmod +x`) and run it.
- `weft-<version>-linux-x86_64.tar.gz`: the `weft` binary with a desktop file and icons.

Both need glibc 2.36 or newer (Debian 12, Ubuntu 24.04, Fedora 37 and later) and a GPU driver with
Vulkan or OpenGL support.

On Arch Linux, install `weft` (built from source) or `weft-bin` (the prebuilt release) from the AUR:

```sh
paru -S weft-bin
```

## Moving the cursor

The Navigate menu moves the cursor through the waveform. Cmd on macOS is Ctrl on Windows and Linux, and
Alt is Option on macOS.

| Key | Moves to |
| --- | --- |
| Left, Right | the previous or next change of the selected rows (all rows when none is selected) |
| Shift+Left, Shift+Right | the previous or next rising edge of the selected one bit rows |
| Alt+Left, Alt+Right | the previous or next falling edge of the selected one bit rows |
| Cmd+Shift+F | Find Value: the next time the selected row takes a value |
| N, Shift+N | the next or previous time of the value searched for last |
| Cmd+G, Cmd+Shift+G (macOS), F3, Shift+F3 | the same as N and Shift+N, from anywhere in the window |
| Cmd+L (macOS), Ctrl+G | Go to Time |
| [, ] | the previous or next marker |
| Home, End | the start or end of the file |

An edge is where a row's level goes to 1 (rising) or to 0 (falling), from any other level, `x` and `z`
included. An inverted row searches the level it draws. With no one bit row selected, the edge keys look
at every one bit row.

Find Value searches the row you clicked last, and starts with the value it has at the cursor. It reads
the value in the row's format:

- A number in the row's radix: `1f`, `0x1f`, `8'h1f` and `001F` are one value on a hex row. A number
  finds its value even where a name shows instead, on buses of any width.
- Digits with `?` for any digit on hex, binary and octal rows, so `12??` finds `1200` to `12ff`.
- A float as the row shows it, in the bus's own precision, so `0.1` finds the single precision 0.1.
  `NaN` and `inf` work too. Fixed point compares the exact decimal, and a value the row cuts short
  with an ellipsis matches any number that starts with the digits shown.
- A value name from the row's map or filter, an enum name, or text on ASCII and string rows. Names and
  text take `*` for any run of characters and `?` for any one, like `READ_*`. Case does not matter,
  except on ASCII rows.
- `x` for any unknown value and `z` for a high impedance one.

A match is where the row starts to show a value that matches, so a value held for many changes is one
match. A glitch that comes and goes within one time step never shows and is not found. Each event of an
event row is a match of its own. The search runs in the background, the status bar says when one takes
a while, and Escape stops it. On a row with a value filter it waits for the names it needs.

Go to Time takes a time with a unit, like `1.5us` or `1.5µs`, or a tick count, as `weft goto` does. It
also takes `+10ns` and `-10ns` to move from the cursor, and the name of a marker.

Time Shift... in the Signal menu or a row's menu shows the selected rows' values later, like `10ns`, or
earlier, like `-10ns`, to line up a pipeline stage or a delayed copy with its source. The name column
shows the shift next to the name. The edge keys, Find Value, the values at the cursor and `weft get` all
go by the shifted times, and a `.weft` view keeps the shift.

Group Selected Rows is G and Ungroup Shift+G in the waveform area. They used to be Cmd+G and
Cmd+Shift+G, which now find the next and previous value on macOS, while Ctrl+G opens Go to Time on
Windows and Linux.

## Coming from GTKWave

Open a `.gtkw` save file like a `.weft` view: with File > Open, by dropping it on the window, or with
`weft view.gtkw`. Weft opens the dump file it names and shows its view. The save file names that file
by the path it had when it was saved. When the save file has moved along with it, as in a copied
project, Weft finds it relative to the save file, as GTKWave does, or else next to it. The same goes for
translate filter files and processes. When it is not there either, the error has a Locate Dump File...
button to pick it. Weft remembers the file you pick, and opens the save file with it while the one the
save file names is missing. To show another dump with the save file, say a new run converted to FST,
give both: `weft sim.fst view.gtkw`, or drop both on the window. `weft view other.gtkw` applies a save
file to the open waveform. Signals of the save file that the dump lacks show as missing, and a warning
names them.

Weft takes over:

- The signals, their aliases and colors, and the zoom, the marker and the named markers.
- Formats: hex, decimal, signed, binary, octal, ASCII, real, time and popcount, with invert, reverse,
  Gray code and fixed point.
- Groups, nested and folded as they were. A comment row becomes a group header with no rows in it.
- Single bits of a vector, as rows after the vector. Expand Bits in the Signal menu or a vector's menu
  does the same in Weft, and Collapse Bits takes them away again. A `.weft` view keeps them.
- Vectors combined from single bits (`#{...}` lines), as netlist and gate level views use to rebuild
  buses. A bit the dump lacks shows as `x` and the warning names it. When the dump has none of the
  bits but has the vector they came from, as a dump of the RTL might, Weft shows that vector, as
  GTKWave does.
- Time shifts of rows, as [Time Shift](#moving-the-cursor) sets them.
- Analog rows, step or interpolated, with their height.
- Translate filter files as [value maps](#value-names), and translate filter processes as
  [value filters](#value-filters). The processes need the save file's folder to be
  [trusted](#folder-trust), like the programs of a `.weft` view.

A few things have no counterpart. Rows with a transaction filter show without it, a combined vector
whose bits are shifted by different times shows them unshifted, and a vector combined from bits that a
wildcard picks is left out. A warning names those signals and stays
until you close it. Blank rows are left out without one. Weft reads the
keys of a translate filter file as hex, where GTKWave matched them to the row's text. A file used on a
row that showed decimal, binary or octal needs a `# radix:` line, and Weft says which.

Weft never writes `.gtkw` files. Save View saves the view as a new `.weft` file, next to the save file
and by its name unless you pick another.

## Value names

A value map file gives the values of a bus names, such as the states of a state machine, and
optionally colors. It is a GTKWave translate filter file: one value and its name per line, and `#` starts
a comment. Weft reads two more settings from comment lines, so GTKWave still reads the same file:

```text
# signals: top.**.state, top.uart.rx_q
# radix: hex
0     IDLE
1     FETCH
0B    LOAD
3f    ?red?ERROR
```

- `# signals:` names the buses the map applies to, by path or glob. They pick it up when they are
  shown, and any bus row can pick a map or none by hand under Value Names in its menu.
- Values are hex unless `# radix:` says `bin`, `oct` or `dec`, and `_` may separate digits. A value that
  is not a number in that radix can set its own with `0x`, `0b`, `0o` or `0d`. In hex, `0b` and `0d` are
  digits, so `0B` is eleven. Weft compares numbers, not text, so the names stay when the row's format
  changes, binary included. Value Names > None in the row's menu shows the number.
- A key may start with `-` for a negative number. It names the value whose top bit is set and whose two's
  complement at the bus's width is that number, so `-1` is all ones on a bus of any width. A key for the
  value read unsigned wins over a negative one.
- `?color?` before a name colors the value: a palette color (green, blue, cyan, yellow, orange, pink,
  purple, gray), red, or `#rrggbb`.

Load a map with File > Load Value Map..., from a row's menu, or with `weft map`, and unload it from a
row's menu. Maps are part of the view, so saved views and the view Weft remembers for each file keep
them. Weft reads a map again when the file changes. Lines it cannot use show in a notification, and
`weft map` prints them and exits with 1.

### Value filters

A value filter is a program that names values, such as a disassembler for an instruction bus. It works
like a GTKWave translate filter process: Weft starts it once and keeps it running, writes each value it
needs a name for as one line to the program's stdin, and shows the line the program answers. An empty
line leaves the value as a number, and `?color?` works as in a map. A small filter in Python:

```python
#!/usr/bin/env python3
import sys

for line in sys.stdin:
    v = int(line, 16)
    if v & 0x707F == 0x13:  # addi
        imm = (v >> 20) - (0x1000 if v >> 31 else 0)
        print(f"addi x{v >> 7 & 31}, x{v >> 15 & 31}, {imm}", flush=True)
    else:
        print(flush=True)  # no name, the value shows as a number
```

- Values go out in hex unless the filter was started with another radix (`bin`, `oct`, `dec`
  or `signed`, where 8-bit `FD` goes out as `-3`), with GTKWave's digits: uppercase, and one digit for
  each four bits, leading zeros included. The row's own format does not change what the filter reads. A
  process filter from a `.gtkw` file gets the values as its row showed them in GTKWave.
  Values with `x` or `z` bits are not sent.
- Names show once the answers are in, and Weft keeps them, so each value is asked for once. A filter
  has to answer each line right away, so it must flush its output after each answer. Weft sets
  `PYTHONUNBUFFERED` for Python. A filter that stops, or takes over 10 seconds to answer, shows as
  `filter?` on its rows with the reason.
- The filter runs in its program's folder, or for an interpreter like `python3`, in its script's folder.
  `WEFT_WAVEFORM` holds the path of the waveform, to find files a simulation left next to it.
- Weft starts the filter again when the program or the script changes, when the waveform reloads, and
  with Restart under Value Names. Stopping a filter also stops the programs it started.
- Programs are found on the PATH of your login shell, also when Weft was started from the Finder or a
  desktop launcher, so `python3` is the one your terminal runs. Filters run with that PATH too.

File > Load Value Filter... starts a filter for the selected rows, as Value Names in a row's menu does.
It asks for the command, with its arguments: type it, or pick the program with Choose.... A script that
is not executable runs through its interpreter, such as `python3` for `.py`, `node` for `.js` or `pwsh`
for `.ps1`. A program named bare, like `python3`, comes from the PATH as in a shell, never from the
waveform's folder, which may hold files from anyone: write `./name` for a program there. Relative paths
start at the waveform's folder: an argument that names a file there, or starts with `./` or `../` for
a file that is not there yet, goes to the filter as an absolute path. The
dialog also sets the radix of the values the filter reads, the name it shows under, and its signals:
paths or globs of the buses it is for, as a map's `# signals:` line has them. The dialog says how many
of the buses shown match. With no rows selected, the filter needs signals. Edit under Value Names
brings the dialog back to change a loaded filter.

A row uses a filter when it asks for it, by its name under Value Names or with
`weft filter PROGRAM ROWS`, and a bus on Automatic uses it when the filter runs and the bus is among
its signals. Such a bus takes its names from the first of these that has it among its signals: the
view's maps, the view's filters, then the maps and filters of the [project file](#project-file).

Filters are part of the view like maps. A view keeps the program and the files in its arguments
relative to itself when they are near it, so a view kept with its project works on other machines. A
program found on the PATH is kept by its name, as `python3`, and found on the PATH again where the view
opens.

As a view can come from anyone, a filter it brings runs only once you trust the view's folder, see
[Folder trust](#folder-trust). A filter you start yourself goes into the view too, so it follows the same
rule.

### Project file

A `weft.toml` gives every waveform in its folder, and in the folders below it, the same value maps and
filters, with no view to set up first. Kept with the code that writes the waveforms, it gives everyone
who opens one the same names on every simulation run:

```toml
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

- Weft uses the `weft.toml` in the waveform's folder, or else the one in the nearest folder above it.
  On macOS and Linux it skips one that another user owns, as git does with repositories.
- Paths are relative to the project file. A filter's arguments follow the rule of the dialog, from the
  project file's folder: those that start with `./` or `../`, and those that name a file that is there,
  are paths. A program named bare, like `python3`, is found on the PATH.
- A filter starts once a row needs it, and runs only once you trust the project's folder, as one from
  a view does.
- The project's maps and filters show under From weft.toml in Value Names, where a row can pick one by
  hand. Views leave them to the project file, and a row that picked a project filter keeps only its name,
  so it follows edits of the file. That is why two filters need different names: give one a `name` when
  both run the same program.
- The project's decoders are listed under Decoders in the sidebar, below the signals, and at the top of
  the Add Decoder dialog. A view shows one once you add it from there or with `weft decode NAME`. The
  view keeps only its name, so it follows edits of the file, until you change it in the view.
- Weft reads the file again when it changes, and says in a notification what is wrong with it and on
  which line. A project file that appears or goes away counts from the next reload.

### Decoders

A decoder reads bus signals and shows what goes over them as rows of their own: the bytes of a UART,
the words of an SPI transfer, the frames of I2C. Select the bus signals, then choose Signal > Add
Decoder... or Add Decoder... in a row's menu. The dialog picks a kind that fits the selection and fills
in its inputs, by the usual names of such signals. The decoder's rows show in a group of its name,
right under its input signals.

Decoders set up in the [project file](#project-file) are listed under Decoders in the sidebar, below
the signals. Double-click one, or drag it into the rows, to add it. Those the view has show in blue,
and double-clicking one shows it. Those that cannot decode the file, as it lacks one of their signals,
are dimmed, and their tooltip says why. The sidebar's search filters them too.

| Kind | Inputs | Settings | Rows |
| --- | --- | --- | --- |
| `uart` | line | baud, bits, parity, stop (1, 1.5 or 2), idle | data, error |
| `spi` | sclk, and any of mosi, miso, cs | mode (0 to 3), cs_active, order, bits | mosi, miso, error |
| `i2c` | scl, sda | address (7 or 8) | frames: `S`, `Sr`, the address with `R` or `W`, data bytes, `nack`, `P` |
| `handshake` | clk, valid, and optionally ready, data | edge | transfer, stall |

`weft decode --list` prints every kind with its inputs and settings, and the decoders of the project
file for the current folder.

- Clocked decoders sample their inputs just before the edge, as the flip-flop that takes them in does.
- A transfer of `handshake` shows over the clock cycle that ends at its edge, where valid, ready and data
  hold it, so a burst shows one value per beat. Valid or ready at `x` shows the transfer and stall as `x`,
  as a missing reset would.
- An SPI word that chip select cuts short shows the bits that came, with the rest as `x`, and says so on
  the error row. Without chip select, words count from the first clock edge, as logic analyzers do, so
  give it chip select when the design has one.
- I2C addresses are 7-bit as datasheets write them, or the whole first byte with `address = 8`. A 10-bit
  address shows as one three digit address. A byte a start or stop cuts short shows the bits that came.
- A UART line held low through a whole frame is a `break` on the error row, until the line rises.

Decoders are part of the view, so saved views and the view Weft remembers for each file keep them.
Edit Decoder... in the group header's menu changes one, and removing the group removes it. Both are one
undo step.

#### Decoder programs

For a protocol of your own, a decoder can be a program in any language. Weft writes the changes of its
inputs to its stdin and reads the changes of its outputs from its stdout, as lines of text:

```text
weft-decoder 1                    output packet string
timescale 1 ns                    output length bits 8
end 433000                        120000 length 0x03
param sync a5                     120000 packet 01 02 03
input clk bits 1 top.bus.clk      126000 packet
input data bits 8 top.bus.data    126000 length
changes
0 clk 0
0 data xxxxxxxx
5 clk 1
```

On the left is what Weft writes, on the right what a program answers. Times are ticks of the timescale.
The changes at one time come in no set order, so a program that samples at a clock edge reads all of a
time's changes first and uses the values from before it. Each output is declared before its first change,
which can be in binary, or in hex with `0x`. A change with no value ends the output's last value. The
program runs in its own folder, and a program that exits with an error shows the end of its stderr in a
notification and on the group header.

Add one with Program in the Add Decoder dialog, or with `weft decode --run`. Its settings, `name=value`
under Settings in the dialog or `-s name=value`, reach it as `param` lines. Weft runs it again when the
file reloads or the decoder changes.

### Folder trust

Views and project files can name filters and decoder programs, and these can do anything you can. So
Weft runs them only once you trust the folder they came from: the project file's folder, or the view's,
which for a GTKWave save file is the save file's. Until then the window is in restricted mode. Weft shows
what it did not run and asks when the file opens, and the rows they fill stay empty, with a Restricted
button in the status bar to ask again.

- Trust covers the folders below, and Weft remembers it. "Trust all folders in" trusts a parent folder,
  like the one you keep your checkouts in, so nothing in it asks again.
- File > Folder Trust... shows whether the folder is trusted, and takes the trust back. Programs from it
  stop at once.
- Filters and decoder programs you add yourself, from a dialog or the command line, follow the same rule.
  In a folder you do not trust, Weft asks at once, and the command line warns that the program waits.
- Maps and built-in decoders run no programs, so they always work.

## Controlling Weft from other tools

Scripts, Makefiles, editors and test runners can drive a running Weft from the command line:

```sh
weft sim.fst                     # opens in the running window, or starts Weft
weft sim.fst --add top.cpu.pc --range 1us..2us --goto 1.5us --marker 1.2us:fail
weft sim.fst old.gtkw            # shows it with a saved view, .weft or .gtkw
weft add top.cpu.pc 'top.alu.*'  # exact paths, scopes and globs
weft add 'top.**.valid'          # ** crosses scopes
weft add top.cpu --recursive     # a scope as a group, with its nested scopes
weft add '(0)top.cpu.irq[7:0]'   # one bit, counted from the left, so irq[7]
weft remove 'top.alu.*'
weft goto 1.2us                  # times take a unit, or are raw ticks
weft zoom 1us 2us                # or: weft zoom fit
weft marker 3.4us fail
weft reload
weft view layout.weft            # applies a saved view to the open file
weft view old.gtkw               # or a GTKWave save file
weft map fsm.txt                 # loads a value map, see Value names
weft map opcodes.txt top.cpu.op  # and shows these rows with it
weft add top.cpu.state --map fsm.txt
weft sim.fst --map fsm.txt --add 'top.**.state'  # rows the map's # signals: lines name
weft filter ./rv-disasm top.cpu.instr            # starts a value filter for these rows
weft filter python3 'top.**.ir' --name rv -- disasm.py  # a script and its arguments
weft filter ./fsm-names --radix bin top.fsm.state       # writes values to it in binary
weft filter ./rv-disasm --signals 'top.**.instr_q'      # for buses on Automatic, see Value filters
weft add top.cpu.instr --filter ./rv-disasm
weft decode uart -i line=top.uart.tx -s baud=115200   # a built-in decoder, see Decoders
weft decode console                                   # a decoder of weft.toml, by its name
weft decode console --name slow -s baud=500000        # a copy with other settings
weft decode --run ./packets.py -i clk=top.clk -i data=top.bus.data
weft list
weft sim.fst --no-focus          # opens or reloads behind the window you work in
```

Other commands read from the window and print one item per line, or JSON with `--json`, for scripts
and coding agents:

```sh
weft signals                     # every signal path of the open file
weft signals 'top.cpu.*'         # those that paths, scopes or globs name
weft cursor                      # the cursor time, like 1.5us
weft get top.fsm.state           # its value at the cursor, as its row shows it
weft get top.cpu.pc @2us --radix dec  # at another time, in another radix
weft get 'top.alu.*' --json      # several, with their paths
weft get                         # every signal row at the cursor
weft get @uart.rx                # a decoder output, by its row's path
weft rows                        # the rows of the view, a group as NAME/ above its rows
```

`get` of one signal by its path prints the value alone, so `state=$(weft get top.fsm.state)` works.
Several signals, a scope or a glob print a path and a value per line, which `while read path value`
splits. Values come as their rows show them, value names included, and signals without a row in the
default radix. `--radix` prints plain numbers instead: `bin`, `hex`, `oct`, `dec`, `sdec`, `ascii`,
`float`, `time` or `pop`. Before a signal's first change its value is `-`, and `null` in JSON. `add`
says how many signals it added, `--quiet` leaves that out.

With flags after the file, `weft FILE` returns once they apply, even when it had to start Weft, so a
script gets an exit code and goes on while the window stays open. With no window running, `weft FILE`
and plain `weft` start Weft in the background and give the shell its prompt back, like other editors.
`--foreground` runs Weft in the terminal instead, with its log output, until the window closes. `--new`
always starts another window.

Opening a file brings its window to the front, and one that is already shown is reloaded if it
changed, keeping the view. With `--no-focus` the focus stays where it is, also when Weft has to start,
so a Makefile that reopens the waveform after every simulation leaves you in your editor. A script can repeat
its commands after every run: `add` skips signals that are already on screen, a named marker moves
to its new time instead of adding a second one, `map` reads a map that is loaded already again, and
`filter` starts a running filter over. With several windows
open, `weft FILE` goes to the window that shows FILE and other commands go to the window used last.
`-w PID` or `-w FILE` (or `WEFT_WINDOW`) picks one, and `--new` starts another window. A command exits
with 1 when it failed or something did not match, and with 2 when its arguments were wrong or no Weft window
could take it. A time outside the file counts as a mismatch: `goto` and `marker` go to the nearest end of
the file, `zoom` shows the part of the range that is in it, and the command prints a warning and exits with 1.

Under the hood every window listens on a local socket that only your user can open. The sockets are
registered in `~/Library/Caches/weft/instances` on macOS, in `$XDG_RUNTIME_DIR/weft/instances` (or
`~/.cache/weft/instances`) on Linux and in `%LOCALAPPDATA%\weft\instances` on Windows, where they are
named pipes. Each request and each reply is one line of JSON, so any language can talk to it directly:

```text
{"id":1,"cmd":"add","paths":["top.cpu.pc"]}
{"id":1,"ok":true,"count":1}
```

The commands are `open {path, background}`, `add {paths, recursive, all, map, filter}`,
`remove {paths}`, `goto {time}`, `zoom {start, end}`, `zoom_fit`, `marker {time, name}`, `reload`,
`view {path}`, `map {path, rows}`, `filter {filter, rows}`, `decode {decoder}` and `hello`, which
describes the window. The reading commands are `signals {patterns, recursive}`, answered in `signals`
as `[{path, width}]`, `cursor`, answered in `time` as `{ticks, text}`, `get {paths, time, radix}`,
answered in `time` and in `values` as `[{path, value}]`, and `rows`, answered in `rows`. Times are tick
counts or strings like `"1.5us"`. A filter is `{program, args, radix, name, signals}`, where only
`program`, an absolute path, is required.

## Building from source

```sh
cargo run --release -- path/to/file.vcd
```

On Linux, install the development packages for xkbcommon, Wayland, xcb, fontconfig, freetype and
Vulkan first (on Debian and Ubuntu: `pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev
libxcb1-dev libx11-xcb-dev libfontconfig-dev libfreetype-dev libvulkan-dev`).

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org), which
[CHANGELOG.md](CHANGELOG.md) is written from. `cargo xtask install-hooks` sets up git hooks that check the
message and run `cargo xtask precommit` (formatting, clippy and tests) before each commit.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.
