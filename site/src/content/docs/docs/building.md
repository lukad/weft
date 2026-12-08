---
title: Building from source
description: Build and run Weft from its repository.
---

Weft is written in Rust. Clone the [repository](https://github.com/lukad/weft) and run:

```sh
cargo run --release -- path/to/file.vcd
```

On Linux, install the development packages for xkbcommon, Wayland, xcb, fontconfig, freetype and
Vulkan first. On Debian and Ubuntu:

```sh
sudo apt install pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libxcb1-dev libx11-xcb-dev libfontconfig-dev libfreetype-dev libvulkan-dev
```

## Contributing

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org), and
[CHANGELOG.md](https://github.com/lukad/weft/blob/main/CHANGELOG.md) is written from them. Set up the
git hooks once:

```sh
cargo xtask install-hooks
```

Before each commit, the hooks check the commit message and run `cargo xtask precommit`, which checks
formatting and runs clippy and the tests.
