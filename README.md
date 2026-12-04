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

Both need glibc 2.36 or newer (Debian 12, Ubuntu 24.04, Fedora 37 and later) and a GPU driver with
Vulkan or OpenGL support.

On Arch Linux, install `weft` (built from source) or `weft-bin` (the prebuilt release) from the AUR:

```sh
paru -S weft-bin
```

## Controlling Weft from other tools

Scripts, Makefiles, editors and test runners can drive a running Weft from the command line:

```sh
weft sim.fst                     # opens in the running window, or starts Weft
weft sim.fst --add top.cpu.pc --range 1us..2us --goto 1.5us --marker 1.2us:fail
weft add top.cpu.pc 'top.alu.*'  # exact paths, scopes and globs
weft add 'top.**.valid'          # ** crosses scopes
weft add top.cpu --recursive     # a scope as a group, with its nested scopes
weft remove 'top.alu.*'
weft goto 1.2us                  # times take a unit, or are raw ticks
weft zoom 1us 2us                # or: weft zoom fit
weft marker 3.4us fail
weft reload
weft view layout.weft            # applies a saved view to the open file
weft list
```

With flags after the file, `weft FILE` returns once they apply, even when it had to start Weft, so a
script gets an exit code and goes on while the window stays open. Without flags and with no window
running, `weft FILE` runs Weft in that process like any app. `--new` follows the same rule, but always
starts another window.

Opening a file that is already shown reloads it if it changed and keeps the view. A script can repeat
its commands after every run: `add` skips signals that are already on screen, and a named marker moves
to its new time instead of adding a second one. With several windows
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

The commands are `open {path}`, `add {paths, recursive, all}`, `remove {paths}`, `goto {time}`,
`zoom {start, end}`, `zoom_fit`, `marker {time, name}`, `reload`, `view {path}` and `hello`, which
describes the window. Times are tick counts or strings like `"1.5us"`.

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
