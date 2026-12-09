# Weft

A fast, friendly waveform viewer. Weft opens VCD, FST and GHW files, scrolls through thousands of
signals smoothly and remembers your view (signals, formats, markers) for every file. A view can also
be saved as a `.weft` file to keep or share, and GTKWave's `.gtkw` save files open too.

![Weft showing an SoC test bench: CPU and AXI buses with register names, a UART and an SPI flash read decoded into bytes, and an ADC drawn as an analog trace](assets/screenshot.png)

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
tarball for Linux (x86-64, glibc 2.36 or newer).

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
