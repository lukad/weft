---
title: Navigation
description: Move through a waveform by changes, edges, values, times and markers, and shift rows in time.
---

The :ui[Navigate] menu moves the cursor through the waveform. On Windows and Linux, press :kbd[Ctrl]
where this page says :kbd[Cmd]. :kbd[Alt] is :kbd[Option] on macOS.

| Keys | Move to |
| --- | --- |
| :kbd[Left], :kbd[Right] | the previous or next change in the selected rows, or in all rows if none are selected |
| :kbd[Shift+Left], :kbd[Shift+Right] | the previous or next rising edge of the selected single-bit rows |
| :kbd[Alt+Left], :kbd[Alt+Right] | the previous or next falling edge of the selected single-bit rows |
| :kbd[Cmd+Shift+F] | [Find Value](#find-value): the next time the selected row has a given value |
| :kbd[N], :kbd[Shift+N] | the next or previous match of the last value you searched for |
| :kbd[Cmd+G], :kbd[Cmd+Shift+G] on macOS, :kbd[F3], :kbd[Shift+F3] elsewhere | the same as :kbd[N] and :kbd[Shift+N], but from anywhere in the window |
| :kbd[Cmd+L] on macOS, :kbd[Ctrl+G] elsewhere | [Go to Time](#go-to-time) |
| :kbd[\[], :kbd[\]] | the previous or next marker |
| :kbd[Home], :kbd[End] | the start or end of the file |

## Edges

A rising edge is where a row's level changes to 1, and a falling edge is where it changes to 0, from
any other level, `x` and `z` included. On an inverted row the edge keys follow the level as it's drawn.
If no single-bit row is selected, the edge keys look at all of them.

## Find Value

:menu[Navigate > Find Value...] searches the row you clicked last. The field starts out with
that row's value at the cursor. Type the value in the row's format:

- A number in the row's radix. On a hex row, `1f`, `0x1f`, `8'h1f` and `001F` are all the same value.
  Numbers match even where the row shows a name instead, on buses of any width.
- Digits with `?` as a wildcard on hex, binary and octal rows. `12??` matches `1200` through `12ff`.
- A float the way the row shows it. Weft compares in the bus's own precision, so `0.1` finds the single
  precision 0.1, and `NaN` and `inf` work too. Fixed point rows compare the exact decimal value. If the
  row cuts a value short with an ellipsis, any number that starts with the digits shown matches.
- A value name from the row's map or filter, an enum name, or text on ASCII and string rows. Use `*` for
  any run of characters and `?` for a single one, as in `READ_*`. Case doesn't matter, except on ASCII
  rows.
- `x` for any unknown value, and `z` for high impedance.

A match is the point where the row starts showing a matching value, so a value that holds through many
changes counts once. A glitch that comes and goes within a single time step never shows on the row, and
the search can't find it either. On an event row, every event is a match of its own.

The search runs in the background. If it takes a while, the status bar says so, and :kbd[Escape]
cancels it. On a row with a value filter, the search waits until the filter has answered with the names
it needs.

## Go to Time

:menu[Navigate > Go to Time...] takes a time with a unit, like `1.5us` or `1.5µs`, or a plain tick
count, the same as [`weft goto`](/docs/command-line/#time-and-markers). You can also type `+10ns` or
`-10ns` to move relative to the cursor, or the name of a marker.

## Time shifts

:menu[Signal > Time Shift...], also in a row's menu, shows the selected rows' values later, say with
`10ns`, or earlier with `-10ns`. Use it to line up a pipeline stage or a delayed copy with its source.
The shift appears next to the row's name. The edge keys, Find Value, the values at the cursor and
`weft get` all use the shifted times, and `.weft` views save the shift.

## Bits and slices

:menu[Signal > Expand Bits], also in a bus's menu, shows each bit of the bus in a row of its own, and
:ui[Collapse Bits] takes them away again. :menu[Signal > Slice Bus...] shows part of a bus in a row of
its own. Give the bits by the bus's own numbering, like `7:4`, or one bit like `5`. `.weft` views save
both.

## Groups

In the waveform area, :kbd[G] groups the selected rows (:menu[Signal > Group Selected Rows]) and
:kbd[Shift+G] ungroups them (:menu[Signal > Ungroup]).
