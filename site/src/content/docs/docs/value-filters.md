---
title: Value filters
description: Name the values of a bus with a program, such as a disassembler for an instruction bus.
---

A value filter is a program that names values, like a disassembler for an instruction bus. It works
like a GTKWave translate filter process. Weft starts the program once and keeps it running. For each
value that needs a name, Weft writes one line to the program's stdin and shows the line the program
answers with. An empty answer leaves the value as a number, and `?color?` works as it does in a
[map](/docs/value-maps/). This shell script names the opcodes of an 8-bit bus:

```sh title="opcodes.sh"
#!/bin/sh
while read -r value; do
  case $value in
    00) echo NOP ;;
    01) echo LOAD ;;
    02) echo STORE ;;
    FF) echo '?red?HALT' ;;
    *) echo ;; # no name, the value shows as a number
  esac
done
```

## How a filter runs

- Weft sends values in hex unless the filter was started with another radix: `bin`, `oct`, `dec` or
  `signed`, where 8-bit `FD` goes out as `-3`. The digits are GTKWave's: uppercase, one digit for every
  four bits, leading zeros included. The row's own format doesn't change what the filter reads. A filter
  process from a `.gtkw` file gets the values the way its row showed them in GTKWave. Values with `x` or
  `z` bits are never sent.
- Names appear as the answers come in. Weft remembers them and asks for each value only once. A filter
  has to answer every line right away and flush its output after each answer. For Python, Weft sets
  `PYTHONUNBUFFERED`, which does the flushing. If a filter exits, or takes more than 10 seconds to
  answer, its rows show `filter?` and the reason.
- The filter runs in its program's folder, or, for an interpreter like `python3`, in its script's
  folder. `WEFT_WAVEFORM` holds the path of the waveform, so the filter can find files the simulation
  left next to it.
- Weft restarts the filter when the program or the script changes, when the waveform reloads, and when
  you choose :ui[Restart] and the filter's name under :ui[Value Names]. Stopping a filter also stops any
  programs it started.
- Weft finds programs on your login shell's PATH, even if you started it from the Finder or a desktop
  launcher, so `python3` is the same one your terminal runs. Filters run with that PATH too.

## Starting a filter

:menu[File > Load Value Filter...] starts a filter for the selected rows, and so does
:menu[Value Names > Load Filter...] in a row's menu. The dialog asks for the :ui[Command], arguments
included. Type it in, or pick the program with the :ui[Choose...] button next to the field.

- A script that isn't executable runs through its interpreter, such as `python3` for `.py`, `node` for
  `.js` or `pwsh` for `.ps1`.
- A bare program name like `python3` comes from the PATH, as in a shell. Weft never takes it from the
  waveform's folder, since anyone could have put files there. To run a program from that folder, write
  `./name`.
- Relative paths start at the waveform's folder. If an argument names a file there, or starts with `./`
  or `../` for a file that doesn't exist yet, the filter gets it as an absolute path.

The dialog also has :ui[Values Sent As] for the radix the filter reads, :ui[Name] for the name it shows
up under, and :ui[Signals] for the buses it's for, as paths or globs like in a map's `# signals:` line.
The dialog tells you how many of the buses on screen match. If no rows are selected, you have to fill in
the signals. To change a filter later, choose :ui[Edit] and the filter's name under :ui[Value Names],
which opens the dialog again.

## Which rows use it

A row uses a filter when you pick the filter by name under :ui[Value Names], or with
[`weft filter PROGRAM ROWS`](/docs/command-line/#value-names). A bus set to :ui[Automatic] uses a running
filter when the bus is among the filter's signals. If more than one could apply, the bus takes its names
from the first of these that lists it:

1. the view's maps,
2. the view's filters,
3. the maps and filters of the [project file](/docs/project-file/).

## Filters in views

Like maps, filters are part of the view. A view stores the program, and any files in its
arguments, relative to itself when they're nearby, so a view you keep with its project works on other
machines. A program found on the PATH is stored by name, like `python3`, and looked up on the PATH
again wherever the view opens.

:::caution[Folder trust]
A view can come from anyone. A filter it brings only runs once you trust the view's folder, see
[Folder trust](/docs/folder-trust/). Filters you start yourself are saved in the view as well and follow
the same rule.
:::
