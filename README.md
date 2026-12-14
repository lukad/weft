# Weft

A fast, friendly waveform viewer. Weft opens VCD (gzipped too), FST and GHW files, scrolls through
thousands of signals smoothly and remembers your view (signals, formats, markers) for every file. A view
can also be saved as a `.weft` file to keep or share, and GTKWave's `.gtkw` save files open too.

![Weft showing an SoC test bench: CPU and AXI buses with register names, a UART and an SPI flash read decoded into bytes, and an ADC drawn as an analog trace](assets/screenshot.png)

## Features

- A 720 MB VCD with 20,000 signals and 50 million changes opens in about 350 ms on an M5 Pro MacBook Pro.
  The `gen_vcd` example writes the same file:
  `cargo run --release -p weft-core --example gen_vcd -- --vars 20000 --changes 50000000 big.vcd`.
- Built-in decoders for UART, SPI, I2C and valid/ready handshakes. Decoder programs in any language add
  your own protocols.
- Bus values can be shown by name from map files, filter programs, or the enums in FST and GHW files.
  GTKWave translate filter processes work unchanged.
- Each row has its own format: hex, decimal, signed, ASCII and more, or an analog trace.
- Jump to the next change, a rising or falling edge, a value or a time. Named markers and a baseline for
  measuring.
- Every file reopens with its signals, groups, formats and markers, even after a new simulation run.
- The `weft` command controls the running app from a Makefile, an editor or a test runner, through a
  documented socket protocol.
- No telemetry. Weft only goes online to check for updates, which can be disabled.

## Compared to GTKWave and Surfer

[GTKWave](https://gtkwave.github.io/gtkwave/) has more features than Weft, such as Tcl scripting and many
more formats. Weft opens `.gtkw` save files and runs translate filters, so existing setups carry over.

[Surfer](https://surfer-project.org) is also written in Rust and reads files through the same library,
[wellen](https://github.com/ekiwi/wellen). Surfer runs in the browser and in VS Code and has its own
translators and remote protocol. Weft is desktop only and focuses on protocol decoders, value names,
GTKWave compatibility and shell control.

## Documentation

The documentation is at [weft.fnord.tech/docs](https://weft.fnord.tech/docs/):

- [Install](https://weft.fnord.tech/docs/install/) on macOS, Windows and Linux
- [Coming from GTKWave](https://weft.fnord.tech/docs/gtkwave/)
- [Navigation](https://weft.fnord.tech/docs/navigate/): changes, edges, values, times and markers
- [Value maps](https://weft.fnord.tech/docs/value-maps/), [value filters](https://weft.fnord.tech/docs/value-filters/)
  and the [project file](https://weft.fnord.tech/docs/project-file/)
- [Decoders](https://weft.fnord.tech/docs/decoders/) and [decoder programs](https://weft.fnord.tech/docs/decoder-programs/)
- [The command line](https://weft.fnord.tech/docs/command-line/) and [the socket protocol](https://weft.fnord.tech/docs/socket/)

## Install

Downloads for every release are on the [releases page](https://github.com/lukad/weft/releases): a DMG
for macOS (Apple silicon), an installer and a portable zip for Windows (x64), and an AppImage and a
tarball for Linux (x86-64, glibc 2.36 or newer). Windows builds are not code signed yet, so
SmartScreen shows a warning on first launch.

```sh
brew install lukad/tap/weft      # macOS
paru -S weft-bin                 # Arch Linux, or weft to build from source
```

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
