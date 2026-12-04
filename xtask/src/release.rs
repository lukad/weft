//! Releases from Conventional Commits, in the spirit of Elixir's `git_ops`.
//!
//! `cargo xtask release` reads the commits since the last `v*` tag, picks the
//! next version from them (a breaking change bumps major, or minor before 1.0,
//! `feat` bumps minor, anything else patch), prepends their notes to
//! `CHANGELOG.md`, writes the version to `Cargo.toml`, `Cargo.lock` and
//! `VERSION_FILES`, then commits `chore: release version vX.Y.Z` and tags it.
//! Nothing is pushed. Commits with a scope in `UNRELEASED_SCOPES` don't count.

use std::fmt;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};

const REPO_URL: &str = "https://github.com/lukad/weft";
const CHANGELOG: &str = "CHANGELOG.md";
/// New releases go right below this line of the changelog.
const MARKER: &str = "<!-- changelog -->";
/// Documents that mention the current version. A release replaces every
/// mention of the old version with the new one.
const VERSION_FILES: &[&str] = &["README.md"];

/// The commit types, and the changelog section each one lists under. `None`
/// keeps a type out of the changelog. Sections appear in this order.
const TYPES: &[(&str, Option<&str>)] = &[
    ("important", Some("Important Changes")),
    ("feat", Some("Features")),
    ("fix", Some("Bug Fixes")),
    ("perf", Some("Performance Improvements")),
    ("improvement", Some("Improvements")),
    ("build", None),
    ("chore", None),
    ("ci", None),
    ("docs", None),
    ("refactor", None),
    ("revert", None),
    ("style", None),
    ("test", None),
    ("tidbit", None),
];

/// Scopes of work that ships apart from the app, like the homepage in `site/`.
/// Their commits stay out of the changelog and the version bump.
const UNRELEASED_SCOPES: &[&str] = &["site"];

const USAGE: &str = "usage: cargo xtask release [--dry-run] [major | minor | patch | X.Y.Z]";

/// A parsed Conventional Commit subject.
#[derive(Debug, PartialEq, Eq)]
pub struct Commit<'a> {
    pub kind: &'a str,
    pub scope: Option<&'a str>,
    pub breaking: bool,
    pub description: &'a str,
}

impl Commit<'_> {
    /// Whether the commit belongs in a release of the app.
    fn ships(&self) -> bool {
        !self.scope.is_some_and(|scope| UNRELEASED_SCOPES.contains(&scope))
    }
}

/// Parses `type(scope)!: description` from the first line of `message`. A
/// `BREAKING CHANGE:` footer also marks the commit as breaking.
pub fn parse(message: &str) -> Result<Commit<'_>> {
    let subject = message.lines().next().unwrap_or_default().trim();
    let Some((header, description)) = subject.split_once(": ") else {
        bail!("it does not start with `type: `");
    };
    let (header, bang) = match header.strip_suffix('!') {
        Some(header) => (header, true),
        None => (header, false),
    };
    let (kind, scope) = match header.split_once('(') {
        Some((kind, rest)) => {
            let scope = rest
                .strip_suffix(')')
                .filter(|scope| !scope.is_empty() && !scope.contains(['(', ')']))
                .context("the scope must be one word in parentheses, like `fix(vcd): `")?;
            (kind, Some(scope))
        }
        None => (header, None),
    };
    if !TYPES.iter().any(|(name, _)| *name == kind) {
        bail!("`{kind}` is not a known type");
    }
    let description = description.trim();
    if description.is_empty() {
        bail!("the description is empty");
    }
    let breaking = bang
        || message
            .lines()
            .skip(1)
            .any(|line| line.starts_with("BREAKING CHANGE:") || line.starts_with("BREAKING-CHANGE:"));
    Ok(Commit {
        kind,
        scope,
        breaking,
        description,
    })
}

/// Checks a commit message file the way the `commit-msg` hook sees it, with
/// git's comment lines still in. Merges, reverts and fixups pass as they are.
pub fn check_message(text: &str) -> Result<()> {
    let message: String = text
        .lines()
        .take_while(|line| !line.starts_with("# ------------------------ >8"))
        .filter(|line| !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    let message = message.trim_start();
    if message.is_empty() {
        return Ok(()); // git aborts an empty commit itself
    }
    if ["Merge ", "Revert \"", "fixup! ", "squash! ", "amend! "]
        .iter()
        .any(|prefix| message.starts_with(prefix))
    {
        return Ok(());
    }
    if let Err(err) = parse(message) {
        let types: Vec<&str> = TYPES.iter().map(|(name, _)| *name).collect();
        bail!(
            "the commit message is not a Conventional Commit: {err}\n\n  {}\n\n\
             Write it as `type(scope)!: description`, where the scope and `!` (a breaking change) are optional\n\
             and the type is one of {}.",
            message.lines().next().unwrap_or_default(),
            types.join(", ")
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Major,
    Minor,
    Patch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

impl Version {
    fn bump(&self, level: Level) -> Version {
        let (major, minor, patch) = match level {
            Level::Major => (self.major + 1, 0, 0),
            Level::Minor => (self.major, self.minor + 1, 0),
            Level::Patch => (self.major, self.minor, self.patch + 1),
        };
        Version {
            major,
            minor,
            patch,
            pre: None,
        }
    }

    /// The version the commits ask for. A prerelease becomes its release.
    fn next(&self, commits: &[Commit]) -> Version {
        if self.pre.is_some() {
            return Version {
                pre: None,
                ..self.clone()
            };
        }
        let level = if commits.iter().any(|commit| commit.breaking) {
            if self.major == 0 { Level::Minor } else { Level::Major }
        } else if commits.iter().any(|commit| commit.kind == "feat") {
            Level::Minor
        } else {
            Level::Patch
        };
        self.bump(level)
    }
}

impl FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre.to_string())),
            Some(_) => bail!("`{text}` is not a version like 1.2.3 or 1.2.3-rc.1"),
            None => (text, None),
        };
        let numbers: Vec<u64> = core
            .split('.')
            .map(|part| part.parse())
            .collect::<Result<_, _>>()
            .ok()
            .filter(|numbers: &Vec<u64>| numbers.len() == 3)
            .with_context(|| format!("`{text}` is not a version like 1.2.3 or 1.2.3-rc.1"))?;
        Ok(Version {
            major: numbers[0],
            minor: numbers[1],
            patch: numbers[2],
            pre,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

pub fn release(root: &Path, args: impl Iterator<Item = String>) -> Result<()> {
    let mut dry_run = false;
    let mut target = None;
    for arg in args {
        match arg.as_str() {
            "--dry-run" | "-n" => dry_run = true,
            _ if target.is_none() && !arg.starts_with('-') => target = Some(arg),
            _ => bail!(USAGE),
        }
    }

    let manifest_path = root.join("Cargo.toml");
    let manifest = read(&manifest_path)?;
    let current: Version = workspace_version(&manifest)?.parse()?;
    if !dry_run && !git(root, &["status", "--porcelain"])?.trim().is_empty() {
        bail!("the working tree has uncommitted changes, commit or stash them first");
    }

    let last_tag = git(root, &["describe", "--tags", "--abbrev=0", "--match", "v[0-9]*"])
        .ok()
        .map(|tag| tag.trim().to_string());
    if let Some(tag) = &last_tag
        && *tag != format!("v{current}")
    {
        eprintln!("warning: the last tag is {tag} but Cargo.toml says {current}");
    }
    let range = last_tag
        .as_ref()
        .map_or("HEAD".to_string(), |tag| format!("{tag}..HEAD"));
    let log = git(root, &["log", "--reverse", "--format=%h%x1f%B%x1e", &range])?;
    let mut commits = Vec::new();
    let mut skipped = Vec::new();
    let mut unreleased = 0;
    for entry in log
        .split('\x1e')
        .map(|entry| entry.trim())
        .filter(|entry| !entry.is_empty())
    {
        let (hash, message) = entry.split_once('\x1f').context("unexpected git log output")?;
        match parse(message) {
            Ok(commit) if !commit.ships() => unreleased += 1,
            Ok(commit) => commits.push(commit),
            Err(_) => skipped.push(format!("{hash} {}", message.lines().next().unwrap_or_default())),
        }
    }
    if commits.is_empty() && skipped.is_empty() {
        let since = last_tag.as_deref().unwrap_or("the start");
        if unreleased > 0 {
            bail!("the commits since {since} only touch {}", UNRELEASED_SCOPES.join(", "));
        }
        bail!("there are no commits since {since}");
    }

    let next = match target.as_deref() {
        None => current.next(&commits),
        Some("major") => current.bump(Level::Major),
        Some("minor") => current.bump(Level::Minor),
        Some("patch") => current.bump(Level::Patch),
        Some(version) => version.strip_prefix('v').unwrap_or(version).parse()?,
    };
    let tag = format!("v{next}");
    if next == current || git(root, &["rev-parse", "--quiet", "--verify", &format!("refs/tags/{tag}")]).is_ok() {
        bail!("{tag} is already released");
    }

    let section = render(&next, last_tag.as_deref(), &commits, &today());
    for commit in &skipped {
        eprintln!("warning: left out of the changelog, not a Conventional Commit: {commit}");
    }
    println!("{current} -> {next}\n\n{section}");
    if dry_run {
        return Ok(());
    }

    let changelog_path = root.join(CHANGELOG);
    let changelog = read(&changelog_path)?;
    if !changelog.contains(MARKER) {
        bail!("{CHANGELOG} has no `{MARKER}` line to put the release under");
    }
    write(
        &changelog_path,
        &changelog.replacen(MARKER, &format!("{MARKER}\n\n{}", section.trim_end()), 1),
    )?;
    write(&manifest_path, &set_workspace_version(&manifest, &next.to_string())?)?;
    for file in VERSION_FILES {
        let path = root.join(file);
        let text = read(&path)?;
        let replaced = replace_version(&text, &current.to_string(), &next.to_string());
        if replaced != text {
            write(&path, &replaced)?;
        }
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(["update", "--workspace", "--offline"])
        .current_dir(root)
        .status()?;
    if !status.success() {
        bail!("`cargo update --workspace` failed");
    }

    let mut add = vec!["add", "Cargo.toml", "Cargo.lock", CHANGELOG];
    add.extend(VERSION_FILES);
    git(root, &add)?;
    git(
        root,
        &["commit", "--quiet", "-m", &format!("chore: release version {tag}")],
    )?;
    git(root, &["tag", "-a", &tag, "-m", &format!("Weft {next}")])?;
    println!("Committed and tagged {tag}. Publish it with:\n\n    git push --atomic origin main {tag}");
    Ok(())
}

/// The changelog section for one release, newest commits last.
fn render(version: &Version, previous: Option<&str>, commits: &[Commit], date: &str) -> String {
    let tag = format!("v{version}");
    let link = match previous {
        Some(previous) => format!("{REPO_URL}/compare/{previous}...{tag}"),
        None => format!("{REPO_URL}/releases/tag/{tag}"),
    };
    let mut out = format!("## [{tag}]({link}) ({date})\n");
    let entry = |commit: &Commit| match commit.scope {
        Some(scope) => format!("* {scope}: {}\n", commit.description),
        None => format!("* {}\n", commit.description),
    };
    let mut section = |title: &str, entries: Vec<String>| {
        if !entries.is_empty() {
            out.push_str(&format!("\n### {title}\n\n{}", entries.concat()));
        }
    };
    section(
        "Breaking Changes",
        commits.iter().filter(|commit| commit.breaking).map(entry).collect(),
    );
    for (kind, title) in TYPES {
        if let Some(title) = title {
            let entries = commits
                .iter()
                .filter(|commit| !commit.breaking && commit.kind == *kind)
                .map(entry)
                .collect();
            section(title, entries);
        }
    }
    if !out.contains("\n### ") {
        out.push_str("\nNo user-facing changes.\n");
    }
    out
}

/// The `version` line of `[workspace.package]`: its index and its value.
fn find_workspace_version(manifest: &str) -> Result<(usize, &str)> {
    let mut in_package = false;
    for (index, line) in manifest.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[workspace.package]";
        } else if in_package
            && let Some(value) = line.strip_prefix("version").map(str::trim_start)
            && let Some(value) = value.strip_prefix('=')
        {
            let value = value.trim().trim_matches('"');
            return Ok((index, value));
        }
    }
    bail!("Cargo.toml has no version in [workspace.package]")
}

fn workspace_version(manifest: &str) -> Result<&str> {
    Ok(find_workspace_version(manifest)?.1)
}

fn set_workspace_version(manifest: &str, version: &str) -> Result<String> {
    let (index, _) = find_workspace_version(manifest)?;
    let mut lines: Vec<String> = manifest.lines().map(String::from).collect();
    lines[index] = format!("version = \"{version}\"");
    let mut out = lines.join("\n");
    if manifest.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// Replaces `old` with `new` wherever it stands as a whole version, so 0.1.1
/// leaves 10.1.1 and 0.1.10 alone.
fn replace_version(text: &str, old: &str, new: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = 0;
    for (start, _) in text.match_indices(old) {
        let end = start + old.len();
        let before = text[..start].chars().next_back();
        let mut after = text[end..].chars();
        let longer_before = before.is_some_and(|c| c.is_ascii_digit() || c == '.');
        let longer_after = match after.next() {
            Some(c) if c.is_ascii_digit() => true,
            Some('.') => after.next().is_some_and(|c| c.is_ascii_digit()),
            _ => false,
        };
        if longer_before || longer_after {
            continue;
        }
        out.push_str(&text[rest..start]);
        out.push_str(new);
        rest = end;
    }
    out.push_str(&text[rest..]);
    out
}

/// Today's date in UTC as YYYY-MM-DD.
fn today() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (year, month, day) = civil_from_days((secs / 86_400) as i64);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Howard Hinnant's days-since-1970 to proleptic Gregorian date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .context("running git")?;
    if !output.status.success() {
        bail!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

fn write(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(message: &str) -> Commit<'_> {
        parse(message).unwrap()
    }

    #[test]
    fn parses_subjects() {
        assert_eq!(
            commit("feat(vcd)!: read real values"),
            Commit {
                kind: "feat",
                scope: Some("vcd"),
                breaking: true,
                description: "read real values"
            }
        );
        assert_eq!(
            commit("fix: keep a fitted view fitted\n\nCo-Authored-By: Someone <a@b.c>"),
            Commit {
                kind: "fix",
                scope: None,
                breaking: false,
                description: "keep a fitted view fitted"
            }
        );
        assert!(commit("refactor: split the loader\n\nBREAKING CHANGE: the view file changed").breaking);
        assert!(parse("Add a thing").is_err());
        assert!(parse("feature: add a thing").is_err());
        assert!(parse("feat(): add a thing").is_err());
        assert!(parse("feat: ").is_err());
    }

    #[test]
    fn leaves_out_unreleased_scopes() {
        assert!(commit("feat: add markers").ships());
        assert!(commit("fix(vcd): read real values").ships());
        assert!(!commit("feat(site): add a download button").ships());
        assert!(!commit("fix(site)!: drop the old links").ships());
    }

    #[test]
    fn checks_messages_like_git_writes_them() {
        assert!(check_message("feat: add markers\n# Please enter the commit message\n").is_ok());
        assert!(check_message("# only comments\n\n").is_ok());
        assert!(check_message("Merge branch 'x'\n").is_ok());
        assert!(check_message("fixup! feat: add markers\n").is_ok());
        assert!(check_message("Add markers\n").is_err());
        assert!(check_message("# leading comment\nfeat: add markers\n").is_ok());
    }

    #[test]
    fn picks_the_next_version() {
        let v = |text: &str| text.parse::<Version>().unwrap();
        let fix = commit("fix: a");
        let feat = commit("feat: b");
        let breaking = commit("chore!: c");
        assert_eq!(v("0.1.1").next(&[commit("docs: a")]), v("0.1.2"));
        assert_eq!(v("0.1.1").next(&[fix, feat]), v("0.2.0"));
        assert_eq!(v("0.1.1").next(std::slice::from_ref(&breaking)), v("0.2.0"));
        assert_eq!(v("1.4.2").next(&[breaking]), v("2.0.0"));
        assert_eq!(v("0.2.0-rc.1").next(&[commit("feat: d")]), v("0.2.0"));
        assert_eq!(v("0.2.0-rc.1").to_string(), "0.2.0-rc.1");
        assert!("0.2".parse::<Version>().is_err());
        assert!("0.2.0-".parse::<Version>().is_err());
    }

    #[test]
    fn renders_a_section() {
        let commits = [
            commit("feat: add markers"),
            commit("chore: tidy"),
            commit("fix(fst): read empty scopes"),
            commit("feat!: drop the old view file"),
        ];
        let version = "0.2.0".parse().unwrap();
        assert_eq!(
            render(&version, Some("v0.1.1"), &commits, "2026-12-03"),
            "## [v0.2.0](https://github.com/lukad/weft/compare/v0.1.1...v0.2.0) (2026-12-03)\n\
             \n### Breaking Changes\n\n* drop the old view file\n\
             \n### Features\n\n* add markers\n\
             \n### Bug Fixes\n\n* fst: read empty scopes\n"
        );
        assert!(render(&version, None, &[commit("ci: a")], "2026-12-03").ends_with("\nNo user-facing changes.\n"));
    }

    #[test]
    fn edits_the_workspace_version() {
        let manifest = "[workspace]\nmembers = []\n\n[workspace.package]\nedition = \"2024\"\nversion = \"0.1.1\"\n\n[package]\nversion.workspace = true\n";
        assert_eq!(workspace_version(manifest).unwrap(), "0.1.1");
        let bumped = set_workspace_version(manifest, "0.2.0").unwrap();
        assert_eq!(bumped, manifest.replace("version = \"0.1.1\"", "version = \"0.2.0\""));
    }

    #[test]
    fn replaces_whole_versions_only() {
        assert_eq!(
            replace_version(
                "weft 0.1.1, Weft-0.1.1-macos, 10.1.1, 0.1.10, 0.1.1.2, v0.1.1.",
                "0.1.1",
                "0.2.0"
            ),
            "weft 0.2.0, Weft-0.2.0-macos, 10.1.1, 0.1.10, 0.1.1.2, v0.2.0."
        );
    }

    #[test]
    fn converts_days_to_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(20_790), (2026, 12, 3));
    }
}
