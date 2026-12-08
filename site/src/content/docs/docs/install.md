---
title: Install
description: Install Weft on macOS, Windows and Linux.
---

Every release can be downloaded from the [homepage](/#download) and from the
[releases page](https://github.com/lukad/weft/releases).

## macOS (Apple silicon)

Install Weft with Homebrew:

```sh
brew install lukad/tap/weft
```

Or download `Weft-<version>-macos-arm64.dmg`, open it and drag Weft into Applications. The app is
signed and notarized.

## Windows (x64)

- `Weft-<version>-windows-x64-setup.exe` installs Weft for your user, so you don't need admin rights.
  It can also associate `.vcd`, `.fst`, `.ghw` and `.weft` files with Weft.
- `Weft-<version>-windows-x64-portable.zip` contains a single `weft.exe` that runs without installing.

:::note[SmartScreen]
The Windows builds aren't code signed yet, so SmartScreen may warn you the first time you start Weft.
Choose :ui[More info], then :ui[Run anyway].
:::

## Linux (x86-64)

- `Weft-<version>-linux-x86_64.AppImage`: make it executable with `chmod +x` and run it.
- `weft-<version>-linux-x86_64.tar.gz`: the `weft` binary with a desktop file and icons.

Both need glibc 2.36 or newer (Debian 12, Ubuntu 24.04, Fedora 37 and later) and a GPU driver that
supports Vulkan or OpenGL.

On Arch Linux, Weft is in the AUR as `weft`, which builds from source, and as `weft-bin`, which
installs the prebuilt release:

```sh
paru -S weft-bin
```

To build Weft yourself, see [Building from source](/docs/building/).
