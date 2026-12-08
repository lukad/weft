---
title: Value maps
description: Give the values of a bus names and colors with a map file, as GTKWave's translate filter files do.
---

A value map gives names to the values of a bus, like the states of a state machine, and can color them
too. It's a GTKWave translate filter file: one value and its name per line, with `#` starting a comment.
Weft reads two extra settings from comment lines, so GTKWave can still read the same file:

```text title="fsm.txt"
# signals: top.**.state, top.uart.rx_q
# radix: hex
0     IDLE
1     FETCH
0B    LOAD
3f    ?red?ERROR
```

- `# signals:` lists the buses the map is for, by path or glob. They pick up the map as soon as they're
  shown. Any bus row can also pick a map, or none, by hand under :ui[Value Names] in its menu.
- Values are hex unless `# radix:` says `bin`, `oct` or `dec`, and you can separate digits with `_`. A
  value that isn't a number in that radix can give its own with `0x`, `0b`, `0o` or `0d`. In hex, though,
  `0b` and `0d` are plain digits, so `0B` is eleven.
- Weft matches numbers, not text, and the names stay in every format the row can show, binary included.
  To see the number again, choose :menu[Value Names > None] in the row's menu.
- A key can start with `-` for a negative number. It matches the value whose top bit is set and which,
  read as two's complement at the bus's width, is that number. So `-1` means all ones on a bus of any
  width. If a map has keys for both readings of a value, the unsigned one wins.
- `?color?` before a name colors the value. Use a palette color (`green`, `blue`, `cyan`, `yellow`,
  `orange`, `pink`, `purple`, `gray`), `red`, or `#rrggbb`.

## Loading a map

Load a map with :menu[File > Load Value Map...], with :menu[Value Names > Load File...] in a row's menu,
or with [`weft map`](/docs/command-line/#value-names). To unload it, choose :ui[Unload] under
:ui[Value Names] in a row's menu.

Maps are part of the view. Saved views keep them, and so does the view Weft remembers for each file.
When a map file changes, Weft reads it again. Lines it can't use show up in a notification, and
`weft map` prints them and exits with 1.

To give every waveform in a project the same maps, list them in the [project file](/docs/project-file/).
