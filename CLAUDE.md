# Weft

A fast, friendly waveform viewer (a GTKWave alternative) in Rust on gpui-kit. Reads VCD, FST and GHW through wellen.

## Layout

- `crates/weft-core/`: no GPUI. Data model (`model.rs`), the format seam (`source.rs`), loaders (`formats/`),
  values and radixes (`value.rs`), row display formats and bit transforms (`format.rs`), render queries
  (`query.rs`), viewport math (`viewport.rs`), time text (`timefmt.rs`), fuzzy search (`search.rs`), value
  maps (`mapping.rs`), value filter processes and their trust (`filter.rs`), decoders and derived signals
  (`derive/`, one file per built-in kind, the decoder program protocol in `derive/program.rs`), the `.weft`
  view file (`view_file.rs`) and the `weft.toml` project file (`project.rs`).
- `src/`: the GPUI app. Entry point, actions/keymap, menus, settings, theme, document state and the UI views.
- Remote control: the protocol and path matching are `weft-core::control`. `src/control/` has the socket
  server, instance registry, client and CLI. `src/workspace/remote.rs` applies commands to the open file.
  Bump `control::PROTOCOL` on any change a client or server of the previous version would misread.
- Updates: `src/update/` finds the latest GitHub release with `self_update`, downloads it and installs it the way
  this copy was installed (`channel.rs`): the bundle from the DMG on macOS, the installer or the portable `weft.exe`
  on Windows, the AppImage or the tarball's binary on Linux. Package-manager installs and dev builds never check.
  Distribution packages built from source can set `WEFT_UPDATE_EXPLANATION` at build time to turn it off with
  their own text. `release::asset_name` must match the file names the packaging scripts write.
- `assets/icon/weft.svg`: the app icon, the single source for every icon format. Edit the SVG, never the renders.
- `xtask/`: build tasks run with `cargo xtask` (alias in `.cargo/config.toml`). `release.rs` holds the
  Conventional Commit parsing and the release task.
- `.githooks/`: the `pre-commit` and `commit-msg` hooks, enabled with `cargo xtask install-hooks`.
- `packaging/`: per-platform packaging scripts and metadata, the Homebrew cask template and the AUR `PKGBUILD`
  templates (`aur/weft` from source, `aur/weft-bin` from the release tarball). `build.rs` embeds
  the icon and version info into `weft.exe`. gpui brings the Windows manifest, so never add a second one.
- `.github/workflows/`: `ci.yml` (fmt, clippy, tests on macOS, Windows, Linux) and `release.yml`.

## Commands

- Run: `cargo run --release -- path/to/file.vcd`
- Core tests (fast, no GPUI build): `cargo test -p weft-core`
- Everything: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`
- Format: `cargo fmt --all` (120 columns, see `rustfmt.toml`)
- Before committing: `cargo xtask precommit` (fmt check, clippy, tests; the pre-commit hook runs it).
- Stress file: `cargo run --release -p weft-core --example gen_vcd -- --vars 20000 --changes 50000000 big.vcd`
  (about 720 MB, loads in about 0.4 s). `--seed N` gives new values with the same shape, handy for reload tests.
- From a terminal Weft starts in the background. `--foreground` keeps it in the terminal with its log output.
- Frame timing: run with `RUST_LOG=weft=debug` and `--foreground` to log wave canvas frames slower than 8 ms.
- App icon: `cargo xtask icons [OUT_DIR]` renders the SVG to PNGs (16 to 1024), `weft.icns` and `weft.ico` in
  `target/icon` by default.

## Packaging and releases

- `packaging/macos/package.sh` builds `Weft.app` and the DMG. Without signing secrets it signs ad-hoc and skips
  notarization, so it runs locally as is.
- `packaging/aur/render.sh VERSION [OUT_DIR]` fills in the AUR templates from a published release and writes
  each `.SRCINFO` (needs `makepkg`, so Arch). Test with `makepkg` in `target/aur/<pkg>`. `packaging/aur/ssh.sh`
  is ssh with the key in `AUR_SSH_KEY` and the AUR's pinned host key.
- `packaging/windows/package.ps1` (Inno Setup installer and portable zip) and `packaging/linux/package.sh`
  (AppImage in a `debian:bookworm` container for glibc 2.36, plus a tarball) only run in `release.yml`.
- Releasing: `cargo xtask release` (`--dry-run` to preview, or name `major`, `minor`, `patch` or `X.Y.Z`). It
  picks the version from the commits since the last tag (breaking: major, or minor before 1.0; `feat`: minor;
  else patch), prepends the section to `CHANGELOG.md`, bumps `[workspace.package]`, `Cargo.lock` and every
  mention of the old version in `VERSION_FILES` (`xtask/src/release.rs`), then commits
  `chore: release version vX.Y.Z` and tags it. Commits scoped `site` (the homepage) are left out of both the
  version and the changelog. Then `git push --atomic origin main vX.Y.Z`. The tag must match
  the Cargo version. The GitHub release notes are the tag's `CHANGELOG.md` section. The release jobs skip the
  tests and wait for the commit's CI run to pass instead.
  Tags with a `-` (`v0.2.0-rc.1`) become prereleases and leave the Homebrew cask and the AUR alone. Running
  `release.yml` by hand is a dry run that only uploads artifacts. Stable tags also push `weft` and `weft-bin` to
  the AUR.
- CI builds with `--profile ci` (no debug info, unoptimized dependencies) to keep builds fast and caches under
  GitHub's 10 GB limit. Only runs on main save caches.
- Repo secrets: `MACOS_CERT_P12`, `MACOS_CERT_PASSWORD` (Developer ID Application certificate),
  `APPLE_API_KEY`, `APPLE_API_KEY_ID`, `APPLE_API_ISSUER` (App Store Connect key for notarization),
  `HOMEBREW_TAP_TOKEN` (push access to `lukad/homebrew-tap`) and `AUR_SSH_KEY` (private key of an AUR account
  that maintains `weft` and `weft-bin`). Signing and notarization skip themselves when their secrets are
  missing. A stable tag needs `HOMEBREW_TAP_TOKEN` and `AUR_SSH_KEY`: the `version` job checks that they can push
  to the tap and to both AUR packages and stops the release before anything is built if they cannot.
- Key bindings use `primary!("k")` (cmd on macOS, ctrl elsewhere). Off macOS the menus render in the title bar
  through `AppMenuBar`, so new menu items show up on every platform.

## Architecture rules

- New formats implement `WaveFormat` and `SignalBackend` from `weft-core::source` and get registered in
  `formats/mod.rs`. Only `formats/wellen.rs` may touch `wellen` types.
- `query::segments` is the render hot path. Keep it O(visible pixels * log n) per row, never O(changes).
- Load and signal fetches run on background threads (`cx.background_spawn`). Nothing blocking on the UI thread.
- Settings and state paths come from `dirs` (config dir `weft/`), never hard coded.
- Views store signals by full path (`Hierarchy::var_path`) so they survive reloads.

## GPUI notes

- Import GPUI through `gpui_kit::*` and components through `gpui_kit::component`. Never depend on `gpui` directly.
- `gpui-kit` is pinned to `=1.0.0` (it pins the official `gpui =0.3.0`). Bump deliberately: GPUI upgrades, which
  can change the GPUI API it re-exports, come in its minor releases and are listed in their release notes.
- Icons need `.with_assets(..)` on the application. Extra Lucide icons are embedded with `icon_assets!`.
- In custom painting: quads before paths before text, snap x to device pixels, keep quads at least
  `1 / scale_factor` wide, and shape text only when it fits.

## Workflow

- Every commit builds and passes tests.
- Commit messages are Conventional Commits: `type(scope)!: description`, lowercase description, scope and `!`
  optional. `feat`, `fix`, `perf`, `improvement` and `important` show up in the changelog; `build`, `chore`,
  `ci`, `docs`, `refactor`, `revert`, `style`, `test` and `tidbit` stay out. A `!` or a `BREAKING CHANGE:`
  footer marks a breaking change.
