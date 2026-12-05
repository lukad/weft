//! The project file, `weft.toml`: value maps and filters for every waveform
//! in its folder and the folders below it. Kept with the code that writes
//! the waveforms, it gives everyone who works on it the same value names,
//! on every simulation run, without setting up a view first.
//!
//! ```toml
//! [[maps]]
//! path = "tools/fsm_states.map"
//! signals = ["top.**.state_q"]
//!
//! [[filters]]
//! program = "python3"
//! args = ["tools/rv-disasm.py", "--elf=./build/fw.elf"]
//! signals = ["top.cpu.**.instr_q"]
//! ```
//!
//! Paths are relative to the project file. In filter arguments, one that
//! starts with `./` or `../` is a path whether or not the file is there yet,
//! and another one is a path when it names a file that is. A map's `signals`
//! add to those of its own `# signals:` lines.
//!
//! A row on automatic, which only a bus can be, takes its value names from
//! the first of these whose signals take it in: the view's maps, the view's
//! filters, the project's maps, the project's filters. A filter that is not
//! running, because it is starting, failed or is not allowed to run, is
//! passed over.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;

use crate::control::path_matches;
use crate::filter::{FilterRadix, FilterSpec, find_program};
use crate::mapping::ValueMap;
use crate::view_file::{Find, resolve, resolve_filter};

pub const FILE_NAME: &str = "weft.toml";

/// A project file as read, with its paths made absolute.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// The project file itself.
    pub path: PathBuf,
    pub maps: Vec<ProjectMap>,
    pub filters: Vec<FilterSpec>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectMap {
    /// The map file, by its real path, as views keep maps.
    pub path: PathBuf,
    /// Paths and globs of signals the map takes in, besides those of its
    /// own `# signals:` lines.
    pub signals: Vec<String>,
}

impl ProjectMap {
    /// Whether the map, with the contents `map`, takes in this signal path.
    pub fn applies_to(&self, map: &ValueMap, path: &str) -> bool {
        map.applies_to(path) || self.signals.iter().any(|p| path_matches(p, path))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    maps: Vec<MapEntry>,
    #[serde(default)]
    filters: Vec<FilterEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapEntry {
    path: PathBuf,
    #[serde(default)]
    signals: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilterEntry {
    program: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    radix: FilterRadix,
    name: Option<String>,
    #[serde(default)]
    signals: Vec<String>,
}

impl Project {
    /// The project file for a waveform: `weft.toml` in the waveform's folder
    /// or in the nearest folder above it that has one.
    pub fn find(waveform: &Path) -> Option<PathBuf> {
        let waveform = std::path::absolute(waveform).ok()?;
        waveform
            .parent()?
            .ancestors()
            .map(|dir| dir.join(FILE_NAME))
            .find(|p| p.is_file())
    }

    /// Reads a project file. A program named bare is looked up on the PATH,
    /// which may wait a moment for the shell's at startup.
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
        Self::parse(&text, path, &|name| find_program(name, true))
    }

    /// Reads `text` as the project file at `path`. `find` looks programs up
    /// on the PATH. A mistake in the file is an error that names its line.
    pub fn parse(text: &str, path: &Path, find: Find) -> Result<Self> {
        let file: File = toml::from_str(text).map_err(|e| {
            let line = e
                .span()
                .map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
            match line {
                Some(n) => anyhow!("line {n}: {}", e.message().trim()),
                None => anyhow!("{}", e.message().trim()),
            }
        })?;
        let mut project = Project {
            path: path.to_path_buf(),
            maps: Vec::new(),
            filters: Vec::new(),
        };
        for entry in file.maps {
            if entry.path.as_os_str().is_empty() {
                bail!("a map has an empty path");
            }
            let map_path = resolve(&entry.path, path);
            let map_path = dunce::canonicalize(&map_path).unwrap_or(map_path);
            let signals = clean(entry.signals);
            // A map listed twice takes the signals of both entries.
            match project.maps.iter_mut().find(|m| m.path == map_path) {
                Some(m) => m.signals.extend(signals),
                None => project.maps.push(ProjectMap {
                    path: map_path,
                    signals,
                }),
            }
        }
        for entry in file.filters {
            if entry.program.as_os_str().is_empty() {
                bail!("a filter has an empty program");
            }
            let mut spec = FilterSpec::new(entry.program);
            spec.args = entry.args;
            spec.radix = entry.radix;
            spec.name = entry.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
            spec.signals = clean(entry.signals);
            resolve_filter(&mut spec, path, find);
            if project.filters.contains(&spec) {
                continue;
            }
            // Rows that ask for a project filter keep its name, so the name
            // has to say which one.
            let name = spec.name();
            if project.filters.iter().any(|f| f.name() == name) {
                bail!("two filters go by the name {name}, give one of them a `name`");
            }
            project.filters.push(spec);
        }
        Ok(project)
    }

    /// The project's entry for the map at `path`, if it has one.
    pub fn map(&self, path: &Path) -> Option<&ProjectMap> {
        self.maps.iter().find(|m| m.path == path)
    }

    /// The project's filter that goes by `name`, see [`FilterSpec::name`].
    pub fn filter(&self, name: &str) -> Option<&FilterSpec> {
        self.filters.iter().find(|f| f.name() == name)
    }
}

/// Signal globs as written, without blanks.
fn clean(globs: Vec<String>) -> Vec<String> {
    globs
        .into_iter()
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own under the temp folder, by its real path.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("weft-project-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dunce::canonicalize(dir).unwrap()
    }

    fn no_path(_: &str) -> Option<PathBuf> {
        None
    }

    #[test]
    fn the_nearest_project_file_above_the_waveform_counts() {
        let root = scratch("find");
        let deep = root.join("sim/out/test_add");
        std::fs::create_dir_all(&deep).unwrap();
        let wave = deep.join("dump.fst");
        assert_eq!(Project::find(&wave), None);
        std::fs::write(root.join(FILE_NAME), "").unwrap();
        assert_eq!(Project::find(&wave), Some(root.join(FILE_NAME)));
        std::fs::write(root.join("sim").join(FILE_NAME), "").unwrap();
        assert_eq!(Project::find(&wave), Some(root.join("sim").join(FILE_NAME)));
        // A folder by that name is not a project file.
        std::fs::create_dir_all(deep.join(FILE_NAME)).unwrap();
        assert_eq!(Project::find(&wave), Some(root.join("sim").join(FILE_NAME)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paths_are_relative_to_the_project_file() {
        let root = scratch("paths");
        std::fs::create_dir_all(root.join("tools")).unwrap();
        std::fs::write(root.join("tools/fsm.map"), "1 A\n").unwrap();
        std::fs::write(root.join("tools/rv-disasm.py"), "").unwrap();
        let file = root.join(FILE_NAME);
        let text = r#"
            [[maps]]
            path = "tools/fsm.map"
            signals = ["top.**.state_q", " "]

            [[maps]]
            path = "tools/fsm.map"
            signals = ["top.fsm"]

            [[filters]]
            program = "python3"
            args = ["tools/rv-disasm.py", "--elf=./build/fw.elf", "--isa", "rv32imc", "notes.txt"]
            radix = "bin"
            name = " "
            signals = ["top.cpu.**.instr_q"]

            [[filters]]
            program = "tools/rv-disasm.py"
            name = "direct"
        "#;
        let python = root.join("bin/python3");
        let find = |name: &str| (name == "python3").then(|| python.clone());
        let project = Project::parse(text, &file, &find).unwrap();
        assert_eq!(project.path, file);
        assert_eq!(
            project.maps,
            [ProjectMap {
                path: root.join("tools/fsm.map"),
                signals: vec!["top.**.state_q".into(), "top.fsm".into()],
            }],
            "one entry per map, without blank globs"
        );
        let [disasm, direct] = project.filters.as_slice() else {
            panic!("{:?}", project.filters);
        };
        assert_eq!(disasm.program, python);
        let path = |p: &str| root.join(p).to_string_lossy().into_owned();
        assert_eq!(
            disasm.args,
            [
                path("tools/rv-disasm.py"),
                format!("--elf={}", path("build/fw.elf")),
                "--isa".into(),
                "rv32imc".into(),
                // Not there and not marked, so not a path.
                "notes.txt".into(),
            ]
        );
        assert_eq!(disasm.radix, FilterRadix::Bin);
        assert_eq!(disasm.name, None, "a blank name is none");
        assert!(disasm.applies_to("top.cpu.core0.instr_q[31:0]"));
        assert!(!disasm.applies_to("top.cpu.core0.instr_addr"));
        assert_eq!(direct.program, root.join("tools/rv-disasm.py"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mistakes_name_their_line() {
        let file = Path::new("/proj/weft.toml");
        let error = |text: &str| format!("{:#}", Project::parse(text, file, &no_path).unwrap_err());
        let typo = error("[[maps]]\npath = \"a.map\"\nsingals = [\"top.x\"]\n");
        assert!(typo.starts_with("line 3: unknown field `singals`"), "{typo}");
        let radix = error("[[filters]]\nprogram = \"rv\"\nradix = \"hexa\"\n");
        assert!(radix.starts_with("line 3:"), "{radix}");
        let syntax = error("[[filters]\n");
        assert!(syntax.starts_with("line 1:"), "{syntax}");
        assert!(error("[[filters]]\nargs = [\"x\"]\n").contains("program"));
        assert!(error("[[filters]]\nprogram = \"\"\n").contains("empty program"));
        let twins =
            "[[filters]]\nprogram = \"/t/rv\"\nargs = [\"32\"]\n[[filters]]\nprogram = \"/t/rv\"\nargs = [\"64\"]\n";
        assert_eq!(error(twins), "two filters go by the name rv, give one of them a `name`");
        // Named apart, both are fine. The same filter twice is one.
        let named = format!("{twins}name = \"rv64\"\n[[filters]]\nprogram = \"/t/rv\"\nargs = [\"32\"]\n");
        let project = Project::parse(&named, file, &no_path).unwrap();
        assert_eq!(project.filters.len(), 2);
        assert_eq!(
            project.filter("rv64").map(|f| f.args.as_slice()),
            Some(&["64".to_string()][..])
        );
        // An empty file is a project without maps or filters.
        let empty = Project::parse("", file, &no_path).unwrap();
        assert!(empty.maps.is_empty() && empty.filters.is_empty());
    }

    #[test]
    fn a_projects_map_globs_add_to_the_files() {
        let (map, _) = ValueMap::parse("# signals: top.a\n1 X\n", "m");
        let entry = ProjectMap {
            path: PathBuf::from("/m"),
            signals: vec!["top.**.b".into()],
        };
        assert!(entry.applies_to(&map, "top.a"));
        assert!(entry.applies_to(&map, "top.x.y.b[3:0]"));
        assert!(!entry.applies_to(&map, "top.c"));
    }
}
