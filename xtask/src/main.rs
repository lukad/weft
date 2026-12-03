//! Build tasks for Weft. Run them with `cargo xtask <task>`.
//!
//! - `icons [OUT_DIR]` renders the app icon from `assets/icon/weft.svg`, the
//!   single source of the design, into PNG files plus a macOS `.icns` and a
//!   Windows `.ico`. OUT_DIR defaults to `target/icon`.
//! - `precommit` checks formatting, runs clippy and the tests, like CI.
//! - `release [--dry-run] [major | minor | patch | X.Y.Z]` bumps the version
//!   from the Conventional Commits since the last tag, updates the changelog,
//!   commits and tags. See `release.rs`.
//! - `install-hooks` points git at `.githooks`, which run `precommit` and
//!   `commit-msg` on every commit.
//! - `commit-msg FILE` checks a commit message is a Conventional Commit.

mod release;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use resvg::{tiny_skia, usvg};

const USAGE: &str = "usage: cargo xtask <task>

  icons [OUT_DIR]                                 render the app icon
  precommit                                       check formatting, run clippy and the tests
  release [--dry-run] [major|minor|patch|X.Y.Z]   bump, update the changelog, commit and tag
  install-hooks                                   use the git hooks in .githooks
  commit-msg FILE                                 check a commit message";

/// Every size any output needs, in pixels. Each is also written as a PNG.
const PNG_SIZES: [u32; 9] = [16, 24, 32, 48, 64, 128, 256, 512, 1024];

/// ICNS entries and their pixel sizes. All of them hold PNG data, which
/// macOS reads since 10.8.
const ICNS_ENTRIES: [(&[u8; 4], u32); 10] = [
    (b"icp4", 16),
    (b"ic11", 32), // 16 @2x
    (b"icp5", 32),
    (b"ic12", 64), // 32 @2x
    (b"ic07", 128),
    (b"ic13", 256), // 128 @2x
    (b"ic08", 256),
    (b"ic14", 512), // 256 @2x
    (b"ic09", 512),
    (b"ic10", 1024), // 512 @2x
];

/// The sizes Windows asks an `.ico` for, from list views up to tiles.
const ICO_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("icons") => {
            let root = workspace_root();
            let out = args
                .next()
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join("target/icon"));
            icons(&root.join("assets/icon/weft.svg"), &out)
        }
        Some("precommit") => precommit(&workspace_root()),
        Some("release") => release::release(&workspace_root(), args),
        Some("install-hooks") => {
            run(Command::new("git")
                .args(["config", "core.hooksPath", ".githooks"])
                .current_dir(workspace_root()))?;
            println!("git now runs the hooks in .githooks");
            Ok(())
        }
        Some("commit-msg") => {
            let path = args.next().context(USAGE)?;
            let text = fs::read_to_string(&path).with_context(|| format!("reading {path}"))?;
            release::check_message(&text)
        }
        _ => bail!(USAGE),
    }
}

/// What CI checks, so a commit that passes here passes there.
fn precommit(root: &Path) -> Result<()> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    for args in [
        &["fmt", "--all", "--check"][..],
        &["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
        &["test", "--workspace"],
    ] {
        run(Command::new(&cargo).args(args).current_dir(root))?;
    }
    Ok(())
}

fn run(command: &mut Command) -> Result<()> {
    let status = command.status().with_context(|| format!("running {command:?}"))?;
    if !status.success() {
        bail!("{command:?} failed");
    }
    Ok(())
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the workspace")
        .to_path_buf()
}

fn icons(svg: &Path, out: &Path) -> Result<()> {
    let data = fs::read(svg).with_context(|| format!("reading {}", svg.display()))?;
    let pngs = render_all(&data)?;
    fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    for (size, png) in &pngs {
        write(&out.join(format!("weft-{size}.png")), png)?;
    }
    write(&out.join("weft.icns"), &icns(&pngs))?;
    write(&out.join("weft.ico"), &ico(&pngs))?;
    println!("icons written to {}", out.display());
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// Renders the SVG at every size in `PNG_SIZES`, straight from the vectors
/// so small sizes stay sharp.
fn render_all(svg: &[u8]) -> Result<BTreeMap<u32, Vec<u8>>> {
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).context("parsing the icon svg")?;
    let side = tree.size();
    if side.width() != side.height() {
        bail!("the icon svg is {}x{}, it must be square", side.width(), side.height());
    }
    PNG_SIZES.iter().map(|&size| Ok((size, render(&tree, size)?))).collect()
}

fn render(tree: &usvg::Tree, size: u32) -> Result<Vec<u8>> {
    let mut pixmap = tiny_skia::Pixmap::new(size, size).context("allocating the pixmap")?;
    let scale = size as f32 / tree.size().width();
    resvg::render(
        tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
        .encode_png()
        .with_context(|| format!("encoding the {size} px png"))
}

/// An Apple icon container: a header, then one tagged block per entry.
/// All lengths are big endian and include their own 8 byte header.
fn icns(pngs: &BTreeMap<u32, Vec<u8>>) -> Vec<u8> {
    let mut body = Vec::new();
    for (tag, size) in ICNS_ENTRIES {
        let png = &pngs[&size];
        body.extend_from_slice(tag);
        body.extend_from_slice(&(png.len() as u32 + 8).to_be_bytes());
        body.extend_from_slice(png);
    }
    let mut file = Vec::with_capacity(body.len() + 8);
    file.extend_from_slice(b"icns");
    file.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    file.extend(body);
    file
}

/// A Windows icon: a directory of 16 byte entries followed by the images,
/// stored as PNG (read since Windows Vista). Little endian throughout.
fn ico(pngs: &BTreeMap<u32, Vec<u8>>) -> Vec<u8> {
    let mut file = Vec::new();
    file.extend_from_slice(&0u16.to_le_bytes()); // reserved
    file.extend_from_slice(&1u16.to_le_bytes()); // 1 means icon
    file.extend_from_slice(&(ICO_SIZES.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * ICO_SIZES.len();
    for size in ICO_SIZES {
        let png = &pngs[&size];
        // A width or height of 0 stands for 256.
        let side = u8::try_from(size).unwrap_or(0);
        file.extend_from_slice(&[side, side, 0, 0]); // no palette, reserved
        file.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        file.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        file.extend_from_slice(&(png.len() as u32).to_le_bytes());
        file.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += png.len();
    }
    for size in ICO_SIZES {
        file.extend_from_slice(&pngs[&size]);
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be32(bytes: &[u8]) -> usize {
        u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize
    }

    fn le32(bytes: &[u8]) -> usize {
        u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize
    }

    fn png_side(png: &[u8]) -> usize {
        // Width sits in the IHDR chunk, right after the 8 byte signature and the chunk header.
        be32(&png[16..])
    }

    #[test]
    fn master_svg_renders_at_every_size() {
        let pngs = render_all(&fs::read(workspace_root().join("assets/icon/weft.svg")).unwrap()).unwrap();
        for (size, png) in &pngs {
            assert_eq!(png_side(png), *size as usize);
        }
        // The body is opaque in the middle and the canvas clear in the corner.
        let pixmap = tiny_skia::Pixmap::decode_png(&pngs[&64]).unwrap();
        assert_eq!(pixmap.pixel(32, 32).unwrap().alpha(), 255);
        assert_eq!(pixmap.pixel(0, 0).unwrap().alpha(), 0);
    }

    fn fake_pngs() -> BTreeMap<u32, Vec<u8>> {
        PNG_SIZES
            .iter()
            .map(|&s| (s, vec![s as u8; 10 + s as usize % 7]))
            .collect()
    }

    #[test]
    fn icns_blocks_add_up() {
        let pngs = fake_pngs();
        let file = icns(&pngs);
        assert_eq!(&file[..4], b"icns");
        assert_eq!(be32(&file[4..]), file.len());
        let mut at = 8;
        for (tag, size) in ICNS_ENTRIES {
            assert_eq!(&file[at..at + 4], tag);
            let len = be32(&file[at + 4..]);
            assert_eq!(&file[at + 8..at + len], pngs[&size].as_slice());
            at += len;
        }
        assert_eq!(at, file.len());
    }

    #[test]
    fn ico_directory_points_at_each_image() {
        let pngs = fake_pngs();
        let file = ico(&pngs);
        assert_eq!(&file[..6], &[0, 0, 1, 0, ICO_SIZES.len() as u8, 0]);
        for (i, size) in ICO_SIZES.into_iter().enumerate() {
            let entry = &file[6 + 16 * i..];
            assert_eq!(entry[0] as u32, size % 256);
            let (len, offset) = (le32(&entry[8..]), le32(&entry[12..]));
            assert_eq!(&file[offset..offset + len], pngs[&size].as_slice());
        }
    }
}
