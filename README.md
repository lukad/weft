# Weft

A fast, friendly waveform viewer. Weft opens VCD, FST and GHW files, scrolls through thousands of
signals smoothly and remembers your view (signals, formats, markers) for every file. A view can also
be saved as a `.weft` file to keep or share.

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

Both need glibc 2.36 or newer (Debian 12, Ubuntu 22.04, Fedora 37 and later) and a GPU driver with
Vulkan or OpenGL support.

## Building from source

```sh
cargo run --release -- path/to/file.vcd
```

On Linux, install the development packages for xkbcommon, Wayland, xcb, fontconfig, freetype and
Vulkan first (on Debian and Ubuntu: `pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev
libxcb1-dev libx11-xcb-dev libfontconfig-dev libfreetype-dev libvulkan-dev`).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.
