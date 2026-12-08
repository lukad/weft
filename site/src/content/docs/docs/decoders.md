---
title: Decoders
description: Show the bytes of a UART, the words of an SPI transfer and the frames of I2C as rows of their own.
---

A decoder reads the signals of a bus and shows what goes over it as rows of their own: the bytes of a
UART, the words of an SPI transfer, the frames of I2C. Select the bus signals, then choose
:menu[Signal > Add Decoder...], or :ui[Add Decoder...] in a row's menu. The dialog picks a :ui[Kind]
that fits your selection and fills in its :ui[Inputs] from the usual names of such signals. The
decoder's rows appear in a group named after it, right below its input signals.

Decoders from the [project file](/docs/project-file/) are listed under :ui[Decoders] in the sidebar,
below the signals. Double-click one, or drag it into the rows, to add it. The ones already in the view
show in blue, and double-clicking one selects it and scrolls to it. A decoder that can't decode the
file, because the file lacks one of its signals, is dimmed, and its tooltip says why. The sidebar's
search filters decoders too.

## Kinds

| Kind | Inputs | Settings | Rows |
| --- | --- | --- | --- |
| `uart` | `line` | `baud`, `bits`, `parity`, `stop` (1, 1.5 or 2), `idle` | `data`, `error` |
| `spi` | `sclk`, and any of `mosi`, `miso`, `cs` | `mode` (0 to 3), `cs_active`, `order`, `bits` | `mosi`, `miso`, `error` |
| `i2c` | `scl`, `sda` | `address` (7 or 8) | `frames`: `S`, `Sr`, the address with `R` or `W`, data bytes, `nack`, `P` |
| `handshake` | `clk`, `valid`, and optionally `ready`, `data` | `edge` | `transfer`, `stall` |

`weft decode --list` prints every kind with its inputs and settings, plus the decoders in the project
file for the current folder.

## How they decode

- Clocked decoders sample their inputs just before the clock edge, like the flip-flop that takes them
  in.
- A `handshake` transfer is drawn across the clock cycle that ends at its edge, while valid, ready and
  data hold it, so a burst shows one value per beat. If valid or ready is `x`, say because a reset is
  missing, the transfer and stall rows show `x` too.
- If chip select cuts an SPI word short, the decoder shows the bits that arrived, fills in the rest as
  `x` and says so on the error row. Without chip select, words count from the first clock edge, the way
  logic analyzers do it, so connect chip select if the design has one.
- I2C addresses are 7-bit, the way datasheets write them, or the whole first byte if you set
  `address = 8`. A 10-bit address shows as a single three-digit address. A byte that a start or stop cuts
  short shows the bits that arrived.
- A UART line held low for a whole frame shows as `break` on the error row until the line goes high
  again.

## Decoders in views

Decoders are part of the view. Saved views keep them, and so does the view Weft remembers for each
file. To change a decoder, choose :ui[Edit Decoder...] in its group header's menu. Removing the group
removes the decoder. Either one can be undone in a single step.

For a protocol of your own, write a [decoder program](/docs/decoder-programs/).
