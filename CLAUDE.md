# Weft

A fast, friendly waveform viewer (a GTKWave alternative) in Rust on gpui-kit. Reads VCD today. More formats later.

## Layout

- `crates/weft-core/`: no GPUI. Data model (`model.rs`), the format seam (`source.rs`), loaders (`formats/`),
  values and radixes (`value.rs`), row display formats and bit transforms (`format.rs`), render queries
  (`query.rs`), viewport math (`viewport.rs`), time text (`timefmt.rs`), fuzzy search (`search.rs`) and the
  `.weft` view file (`view_file.rs`).
- `src/`: the GPUI app. Entry point, actions/keymap, menus, settings, theme, document state and the UI views.
- `assets/icon/weft.svg`: the app icon, the single source for every icon format. Edit the SVG, never the renders.
- `xtask/`: build tasks run with `cargo xtask` (alias in `.cargo/config.toml`).

## Commands

- Run: `cargo run --release -- path/to/file.vcd`
- Core tests (fast, no GPUI build): `cargo test -p weft-core`
- Everything: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`
- Format: `cargo fmt --all` (120 columns, see `rustfmt.toml`)
- Stress file: `cargo run --release -p weft-core --example gen_vcd -- --vars 20000 --changes 50000000 big.vcd`
  (about 690 MB, loads in about 0.5 s). `--seed N` gives new values with the same shape, handy for reload tests.
- Frame timing: run with `RUST_LOG=weft=debug` to log wave canvas frames slower than 8 ms.
- App icon: `cargo xtask icons [OUT_DIR]` renders the SVG to PNGs (16 to 1024), `weft.icns` and `weft.ico` in
  `target/icon` by default.

## Architecture rules

- New formats implement `WaveFormat` and `SignalBackend` from `weft-core::source` and get registered in
  `formats/mod.rs`. Only `formats/wellen.rs` may touch `wellen` types.
- `query::segments` is the render hot path. Keep it O(visible pixels * log n) per row, never O(changes).
- Load and signal fetches run on background threads (`cx.background_spawn`). Nothing blocking on the UI thread.
- Settings and state paths come from `dirs` (config dir `weft/`), never hard coded.
- Views store signals by full path (`Hierarchy::var_path`) so they survive reloads.

## GPUI notes

- Import GPUI through `gpui_kit::*` and components through `gpui_kit::component`. Never depend on `gpui` directly.
- `gpui-kit` is pinned to `=0.12.0` (it pins `gpui-pre =0.3.15`). Bump deliberately.
- Icons need `.with_assets(..)` on the application. Extra Lucide icons are embedded with `icon_assets!`.
- In custom painting: quads before paths before text, snap x to device pixels, keep quads at least
  `1 / scale_factor` wide, and shape text only when it fits.

## Workflow

- Every commit builds and passes tests.
