---
title: Decoder programs
description: Decode a protocol of your own with a program in any language that talks lines of text.
---

For a protocol of your own, a decoder can be a program in any language. Weft writes the changes of its
inputs to the program's stdin and reads the changes of its outputs from its stdout, all as lines of
text:

:::pair
```text title="Weft writes"
weft-decoder 1
timescale 1 ns
end 433000
param sync a5
input clk bits 1 top.bus.clk
input data bits 8 top.bus.data
changes
0 clk 0
0 data xxxxxxxx
5 clk 1
```

```text title="The program answers"
output packet string
output length bits 8
120000 length 0x03
120000 packet 01 02 03
126000 packet
126000 length
```
:::

Times are in ticks of the timescale. Changes at the same time come in no particular order, so a program
that samples on a clock edge should read all the changes at a time first and use the values from
before it.

Declare each output before its first change. Values are binary, or hex with a `0x` prefix. A change
with no value ends the output's last value.

The program runs in its own folder. If it exits with an error, the end of its stderr shows in a
notification and on the group header.

## Adding one

In the :ui[Add Decoder] dialog, pick :ui[Program] as the :ui[Kind] and enter its :ui[Command], or use
[`weft decode --run`](/docs/command-line/#decoders). Its :ui[Settings], written `name=value` in the
dialog or `-s name=value` on the command line, reach the program as `param` lines. Weft runs the
program again when the file reloads or the decoder changes.

A program that comes with a view or a project file only runs once you [trust](/docs/folder-trust/)
its folder.
