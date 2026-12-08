---
title: Coming from GTKWave
description: Open GTKWave save files in Weft, and see what carries over from them.
---

Weft opens a GTKWave `.gtkw` save file the same way as its own `.weft` views: with
:menu[File > Open...], by dropping it on the window, or with `weft view.gtkw` in a terminal. Weft loads
the dump file the save file refers to and shows the saved view.

## Finding the dump file

A save file stores the dump file's path from the time it was saved. If you moved both files, say by
copying a project, Weft looks for the dump relative to the save file, like GTKWave does, and then next
to it. It looks for translate filter files and processes the same way. If the dump isn't there either,
the error message has a :ui[Locate Dump File...] button so you can pick it yourself. Weft remembers your
choice and uses it with that save file for as long as the original path is missing.

To use a save file with a different dump, such as a new run converted to FST, pass both:

```sh
weft sim.fst view.gtkw
```

You can also drop both on the window. `weft view other.gtkw` applies a save file to the waveform that's
already open. Signals in the save file that the dump doesn't have show as missing, and a warning lists
them.

## What carries over

- Signals with their aliases and colors, the zoom, the marker and the named markers.
- Formats: hex, decimal, signed, binary, octal, ASCII, real, time and popcount, along with invert,
  reverse, Gray code and fixed point.
- Groups, nested and folded the way you left them. A comment row becomes an empty group header.
- Single bits of a vector, shown as rows below the vector. You can do the same in Weft with
  :menu[Signal > Expand Bits], also in a vector's menu, and remove them again with :ui[Collapse Bits].
  `.weft` views save them too.
- Vectors combined from single bits (`#{...}` lines), which netlist and gate level views use to put
  buses back together. A bit that's missing from the dump shows as `x`, and the warning names it. If the
  dump has none of the bits but does have the vector they came from, as an RTL dump might, Weft shows
  that vector instead, like GTKWave.
- Time shifts on rows, the same ones [Time Shift](/docs/navigate/#time-shifts) sets.
- Analog rows, step or interpolated, at their saved height.
- Translate filter files, which become [value maps](/docs/value-maps/), and translate filter processes,
  which become [value filters](/docs/value-filters/). The processes only run once you
  [trust](/docs/folder-trust/) the save file's folder, the same as programs in a `.weft` view.

## What doesn't carry over

A few things have no counterpart in Weft:

- Transaction filters. Their rows show without them.
- Combined vectors whose bits are shifted by different amounts. Weft shows the bits unshifted.
- Combined vectors whose bits come from a wildcard. Weft leaves them out.

A warning lists the affected signals and stays until you close it. Blank rows are dropped without a
warning.

Weft reads the keys of a translate filter file as hex numbers, while GTKWave matched them against the
row's text. If you used a file on a row that showed decimal, binary or octal, it needs a `# radix:`
line, and Weft's warning tells you which one to add.

Weft never writes `.gtkw` files. :menu[File > Save View] saves a new `.weft` file instead, next to the
save file and with its name unless you choose another.
