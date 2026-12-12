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

## The weft command

The [`weft` command](/docs/command-line/) controls a running Weft from a terminal or a script. How you get it
depends on how you installed Weft:

- Homebrew, the AUR packages and the tarball put `weft` on your PATH. In the tarball it's the `weft` binary.
- With the DMG, move Weft to Applications, open it and choose :ui[Weft > Install Command Line Tool...]. That links
  `/usr/local/bin/weft` to the app and asks for an administrator password if the folder needs one. Updates
  keep the link working. `sudo rm /usr/local/bin/weft` removes it.
- The Windows installer adds Weft's folder to your PATH unless you untick :ui[Add the weft command to PATH].
  Open a new terminal afterwards. With the portable zip, add the folder that holds `weft.exe` to your PATH
  yourself.
- Give the AppImage a name without a version, which updates keep, and link it into a folder on your PATH:

  ```sh
  mv Weft-*-linux-x86_64.AppImage Weft.AppImage
  ln -s "$PWD/Weft.AppImage" ~/.local/bin/weft
  ```
