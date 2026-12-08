//! Value filters: programs that name the values of a bus, as GTKWave's
//! translate filter processes do.
//!
//! Weft starts the program once and keeps it running. For each value it
//! needs a name for, it writes the value as one line to the program's stdin.
//! The program answers each line with one line on stdout: the name, an empty
//! line for none, or `?color?name` as in a value map file.
//!
//! Values go out in the filter's radix whatever the row shows, so a filter
//! keeps working when the row's format changes. The digits are GTKWave's:
//! uppercase hex, one digit per four bits with the leading zeros. Values
//! with bits that are not 0 or 1 are never sent.
//!
//! Asking never waits. Answers are cached by value, a value without an
//! answer shows as a number until one arrives, and a thread of the filter's
//! own reads the answers and reports them with [`FilterEvent::Answered`].
//!
//! The program runs in the folder of its script or its own, never in the
//! waveform's, which may hold files from anyone. `WEFT_WAVEFORM` tells it
//! where the waveform is, and `PYTHONUNBUFFERED` makes Python answer each
//! line as it is written.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::control::path_matches;
use crate::mapping::{Label, MapColor, split_color};
use crate::value::{self, Bits, Radix};

/// Answers kept per filter. Past this the cache starts over, which costs
/// asking again for the values on screen.
const MAX_ANSWERS: usize = 200_000;
/// Lines of the program's stderr kept for an error message.
const STDERR_LINES: usize = 3;
/// The longest answer a filter may give. A name is short, so a longer line
/// means the program misbehaves, and reading on would only take memory.
const MAX_ANSWER_BYTES: usize = 64 * 1024;
/// How often the watchdog looks for a filter that stopped answering.
const TICK: Duration = Duration::from_millis(100);
/// How long a filter about to start waits for the shell's PATH, see
/// [`expect_shell_path`].
const SHELL_PATH_WAIT: Duration = Duration::from_secs(5);
/// Programs that run a script or module named in their arguments. A version
/// at the end of the name, as in `python3.12`, is left off first.
const INTERPRETERS: &[&str] = &[
    "awk",
    "bash",
    "bun",
    "dash",
    "deno",
    "fish",
    "gawk",
    "java",
    "julia",
    "ksh",
    "lua",
    "luajit",
    "node",
    "perl",
    "php",
    "powershell",
    "pwsh",
    "py",
    "pypy",
    "python",
    "pythonw",
    "rscript",
    "ruby",
    "sh",
    "tclsh",
    "wish",
    "zsh",
];

/// How values are written to a filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilterRadix {
    #[default]
    Hex,
    Bin,
    Oct,
    Dec,
    /// Signed decimal, as GTKWave writes a row that shows it.
    Signed,
}

impl FilterRadix {
    pub const ALL: [Self; 5] = [Self::Hex, Self::Bin, Self::Oct, Self::Dec, Self::Signed];

    /// The name used in view files and on the command line.
    pub fn key(self) -> &'static str {
        match self {
            Self::Hex => "hex",
            Self::Bin => "bin",
            Self::Oct => "oct",
            Self::Dec => "dec",
            Self::Signed => "signed",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.key().eq_ignore_ascii_case(key))
    }

    /// The line a filter gets for `bits`, without the newline. `None` when a
    /// bit is not 0 or 1.
    pub fn text(self, bits: &Bits) -> Option<String> {
        if bits.width() == 0 || !bits.iter_msb().all(|b| b.as_bool().is_some()) {
            return None;
        }
        Some(match self {
            Self::Hex => value::format_bits(bits, Radix::Hex).to_ascii_uppercase(),
            // The bits as levels, so weak `h` and `l` go out as 1 and 0.
            Self::Bin => bits
                .iter_msb()
                .map(|b| if b.as_bool() == Some(true) { '1' } else { '0' })
                .collect(),
            Self::Oct => value::format_bits(bits, Radix::Oct),
            Self::Dec => value::format_bits(bits, Radix::Unsigned),
            Self::Signed => value::format_bits(bits, Radix::Signed),
        })
    }
}

/// A filter program and how to run it. Two specs that differ in anything
/// are two filters, each with a process of its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FilterSpec {
    /// The program, by absolute path.
    pub program: PathBuf,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub radix: FilterRadix,
    /// Shown in menus and badges instead of the program's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Paths and globs of the signals the filter names on its own, as the
    /// `# signals:` line of a value map does for the map.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<String>,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

impl FilterSpec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            radix: FilterRadix::Hex,
            name: None,
            signals: Vec::new(),
        }
    }

    /// Whether the filter's `signals` take in this signal path.
    pub fn applies_to(&self, path: &str) -> bool {
        self.signals.iter().any(|p| path_matches(p, path))
    }

    /// The name for menus and messages: the given one, else the script or
    /// module an interpreter runs, else the program, each without its
    /// extension. Characters that could hide text come out as escapes, see
    /// [`shown`], as the name may come from a file anyone wrote.
    pub fn name(&self) -> String {
        if let Some(name) = &self.name {
            return shown(name).into_owned();
        }
        let named = self.script().or_else(|| {
            // A module, as in `python3 -m rv_disasm`.
            is_interpreter(&self.program)
                .then(|| self.operands().find(|a| !a.contains(char::is_whitespace)))
                .flatten()
                .map(Path::new)
        });
        let path = named.unwrap_or(&self.program);
        shown(&path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy()).into_owned()
    }

    /// The script an interpreter runs: the first of its arguments that is
    /// an absolute path and not an option, preferring one with an extension.
    /// `None` for a program that is not an interpreter.
    pub fn script(&self) -> Option<&Path> {
        if !is_interpreter(&self.program) {
            return None;
        }
        let paths = || self.operands().map(Path::new).filter(|p| p.is_absolute());
        paths().find(|p| p.extension().is_some()).or_else(|| paths().next())
    }

    /// The folder the filter runs in: its script's, or its program's. Both
    /// hold what the user chose to run, unlike a waveform's folder, which
    /// may come with a view from anyone.
    pub fn dir(&self) -> Option<&Path> {
        self.script()
            .unwrap_or(&self.program)
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
    }

    fn operands(&self) -> impl Iterator<Item = &str> {
        self.args.iter().map(String::as_str).filter(|a| !a.starts_with('-'))
    }

    /// The program and its arguments as one line, quoted where they hold
    /// spaces, for asking the user whether to run it and for editing it.
    /// [`split_command`] reads it back.
    pub fn command_line(&self) -> String {
        // Escaped before quoting: the line shows what runs once it is split
        // again, so a line break shows as `\n` and stays one from then on.
        let quote = |s: &str| quote_word(&shown(s));
        let mut line = quote(&self.program.to_string_lossy());
        for arg in &self.args {
            line.push(' ');
            line.push_str(&quote(arg));
        }
        line
    }

    /// The filter for a file the user picked: the file itself when the
    /// system can run it, else a script run by its interpreter, as in
    /// `python3 disasm.py`.
    pub fn for_file(path: &Path) -> Self {
        if !is_runnable(path)
            && let Some((program, flags)) = interpreter_for(path)
        {
            let mut spec = Self::new(program);
            spec.args = flags.iter().map(|f| f.to_string()).collect();
            spec.args.push(path.to_string_lossy().into_owned());
            return spec;
        }
        Self::new(path)
    }

    /// The filter a command asks for, program first, as the user typed it
    /// in a shell or in the app. A program named by a path, as `./disasm`,
    /// is found from `base`. A bare name, as `python3`, is found only on the
    /// PATH, which `find` looks up, as a shell does: `base` may be a folder
    /// of downloaded files. Arguments that name files in `base` get absolute
    /// paths, as do those that start with `./` or `../`, for a file the
    /// filter writes or one that is not built yet. A script the system
    /// cannot run goes to its interpreter, as in `for_file`. The error says
    /// what is wrong, for the user.
    pub fn from_command(
        words: &[String],
        base: &Path,
        find: impl FnOnce(&str) -> Option<PathBuf>,
    ) -> Result<Self, String> {
        let (program, args) = words.split_first().ok_or("no program given")?;
        let given = Path::new(program);
        let local = absolute_path(given, base);
        let mut spec = if is_bare(given) {
            match find(program) {
                Some(found) => Self::new(found),
                // The user may have meant that one.
                None if local.is_file() => {
                    return Err(format!(
                        "no program named {program} on PATH, write ./{program} for the one in {}",
                        base.display()
                    ));
                }
                None => return Err(format!("no program named {program} on PATH")),
            }
        } else if local.is_file() {
            if !is_runnable(&local) && interpreter_for(&local).is_none() {
                return Err(format!(
                    "{program} is not a program, and Weft knows no interpreter for it"
                ));
            }
            Self::for_file(&local)
        } else {
            return Err(format!("no program at {}", local.display()));
        };
        spec.args.extend(args.iter().map(|arg| {
            map_arg_path(arg, |p| {
                let path = Path::new(p);
                (path.is_relative() && (is_marked_relative(p) || base.join(path).is_file()))
                    .then(|| absolute_path(path, base).to_string_lossy().into_owned())
            })
        }));
        Ok(spec)
    }

    /// Files whose change should restart the filter: the program and its
    /// script. Other files in its arguments may be ones it writes itself. A
    /// program not found on the PATH is no file yet.
    pub fn files(&self) -> Vec<PathBuf> {
        let program = Some(self.program.as_path()).filter(|p| p.is_absolute());
        program
            .into_iter()
            .chain(self.script())
            .map(Path::to_path_buf)
            .collect()
    }
}

/// `text` with the characters that could hide or reorder the text around
/// them written as escapes: control characters such as line breaks, and the
/// invisible ones that change the direction of text or join it. Other text,
/// backslashes included, stays as it is.
pub fn shown(text: &str) -> std::borrow::Cow<'_, str> {
    let hides = |c: char| {
        c.is_control()
            || matches!(c,
                '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}')
    };
    if !text.contains(hides) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if hides(c) => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.into()
}

/// A word for a command line, in `"` when it holds whitespace or quotes,
/// with backslashes doubled where [`split_command`] would read them as
/// escapes.
fn quote_word(word: &str) -> String {
    if !(word.is_empty() || word.contains(char::is_whitespace) || word.contains(['"', '\''])) {
        return word.to_string();
    }
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in word.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                // Doubled, and one more for the quote itself.
                out.extend(std::iter::repeat_n('\\', 2 * slashes + 1));
                out.push('"');
                slashes = 0;
                continue;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                slashes = 0;
            }
        }
        if c != '\\' {
            out.push(c);
        }
    }
    // Before the closing quote, doubled too.
    out.extend(std::iter::repeat_n('\\', 2 * slashes));
    out.push('"');
    out
}

/// Splits a command line as [`FilterSpec::command_line`] writes it: at
/// whitespace, with `"` or `'` around a word that holds some. Within `"`,
/// backslashes stay as they are, as Windows paths have them, except before
/// a `"`: there each pair is one backslash, and one left over makes the `"`
/// part of the word, as Windows reads command lines.
pub fn split_command(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_word = true;
                let mut slashes = 0;
                loop {
                    match chars.next() {
                        Some('\\') => slashes += 1,
                        Some('"') => {
                            word.extend(std::iter::repeat_n('\\', slashes / 2));
                            if slashes % 2 == 0 {
                                break;
                            }
                            word.push('"');
                            slashes = 0;
                        }
                        Some(c) => {
                            word.extend(std::iter::repeat_n('\\', slashes));
                            word.push(c);
                            slashes = 0;
                        }
                        None => {
                            word.extend(std::iter::repeat_n('\\', slashes));
                            break;
                        }
                    }
                }
            }
            '\'' => {
                in_word = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    word.push(c);
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// Whether the system runs `path` as a program by itself.
fn is_runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
        path.is_file() && RUNNABLE.iter().any(|r| r[1..].eq_ignore_ascii_case(ext))
    }
}

/// The extensions Windows starts a program by, in its usual order.
const RUNNABLE: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// The interpreter for a script, by its extension, and the options that go
/// before the script. `None` when there is none, or none on the PATH.
fn interpreter_for(script: &Path) -> Option<(PathBuf, &'static [&'static str])> {
    let ext = script.extension()?.to_str()?.to_ascii_lowercase();
    let (names, options): (&[&str], &'static [&'static str]) = match ext.as_str() {
        // The py launcher is Windows's own way to pick a Python.
        "py" | "pyw" if cfg!(windows) => (&["py", "python3", "python"], &[]),
        "py" => (&["python3", "python"], &[]),
        "pl" => (&["perl"], &[]),
        "rb" => (&["ruby"], &[]),
        "js" | "mjs" | "cjs" => (&["node"], &[]),
        "tcl" => (&["tclsh"], &[]),
        "lua" => (&["lua"], &[]),
        "sh" => (&["sh"], &[]),
        "bash" => (&["bash"], &[]),
        "r" => (&["Rscript"], &[]),
        "jl" => (&["julia"], &[]),
        "php" => (&["php"], &[]),
        "ps1" => (&["pwsh", "powershell"], &["-NoProfile", "-File"]),
        _ => return None,
    };
    let program = names.iter().find_map(|n| find_program(n, false))?;
    Some((program, options))
}

/// The user's shell's PATH, as far as the app knows it.
static SHELL_PATH: Mutex<ShellPath> = Mutex::new(ShellPath::Unknown);
static SHELL_PATH_KNOWN: Condvar = Condvar::new();

enum ShellPath {
    Unknown,
    Reading,
    Known(Option<OsString>),
}

/// Says the app is reading the PATH of the user's shell, so a filter about
/// to start waits for it a moment. An app started from the Finder or a
/// desktop launcher has a bare PATH, without the tools a shell profile adds,
/// such as Homebrew, mise or pyenv.
pub fn expect_shell_path() {
    let mut p = lock(&SHELL_PATH);
    if matches!(*p, ShellPath::Unknown) {
        *p = ShellPath::Reading;
    }
}

/// The PATH of the user's shell, or `None` when it could not be read.
/// Filters run with it and find programs on it.
pub fn set_shell_path(path: Option<OsString>) {
    *lock(&SHELL_PATH) = ShellPath::Known(path);
    SHELL_PATH_KNOWN.notify_all();
}

/// The shell's PATH once it is known. With `wait`, a read under way gets a
/// few seconds to finish.
fn shell_path(wait: bool) -> Option<OsString> {
    let mut p = lock(&SHELL_PATH);
    let deadline = Instant::now() + SHELL_PATH_WAIT;
    while wait && matches!(*p, ShellPath::Reading) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        p = SHELL_PATH_KNOWN
            .wait_timeout(p, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    match &*p {
        ShellPath::Known(path) => path.clone(),
        _ => None,
    }
}

/// Finds a program by name as the user's shell would, on its PATH when the
/// app read it and on the app's own otherwise. `wait` as in `shell_path`.
pub fn find_program(name: &str, wait: bool) -> Option<PathBuf> {
    let path = shell_path(wait).or_else(|| std::env::var_os("PATH"))?;
    find_in_path(name, &path)
}

/// Finds a program by name in the directories of `path`, a PATH value,
/// passing over files the system cannot run, as a shell does. On Windows,
/// `disasm` is found as `disasm.exe` and the like, as a file without one of
/// those extensions does not run there.
pub fn find_in_path(name: &str, path: &OsStr) -> Option<PathBuf> {
    let mut suffixes = vec![""];
    if cfg!(windows) {
        let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or_default();
        if !RUNNABLE.iter().any(|r| r[1..].eq_ignore_ascii_case(ext)) {
            suffixes = RUNNABLE.to_vec();
        }
    }
    std::env::split_paths(path)
        .flat_map(|dir| suffixes.iter().map(move |s| dir.join(format!("{name}{s}"))))
        .find(|p| is_runnable(p))
}

/// Whether an argument starts with `./` or `../`, which marks it as a path
/// relative to where it was written, whether or not the file is there yet.
pub fn is_marked_relative(arg: &str) -> bool {
    ["./", "../", ".\\", "..\\"].iter().any(|m| arg.starts_with(m))
}

/// Whether `program` is a bare name, which is looked up on the PATH.
pub fn is_bare(program: &Path) -> bool {
    matches!(
        program.components().collect::<Vec<_>>().as_slice(),
        [std::path::Component::Normal(_)]
    )
}

/// Whether `program` runs a script or module named in its arguments, going
/// by its name.
fn is_interpreter(program: &Path) -> bool {
    let Some(stem) = program.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let stem = stem.to_ascii_lowercase();
    INTERPRETERS.contains(&stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.'))
}

/// Rewrites the path in a filter argument: the whole argument, or the value
/// of an option written `--name=value`. `f` gets the path and returns its new
/// form, or `None` to keep it. Other options stay as they are.
pub fn map_arg_path(arg: &str, f: impl FnOnce(&str) -> Option<String>) -> String {
    let (option, path) = match arg.strip_prefix('-') {
        Some(_) => match arg.split_once('=') {
            Some((option, value)) => (Some(option), value),
            None => return arg.to_string(),
        },
        None => (None, arg),
    };
    match (option, f(path)) {
        (_, None) => arg.to_string(),
        (Some(option), Some(path)) => format!("{option}={path}"),
        (None, Some(path)) => path,
    }
}

/// `path` made absolute against `base`, working out `.` and `..` from the
/// names alone. Links stay as they are: a Python in a virtual environment
/// only finds its packages when started through its own path, and a stable
/// name like `/opt/homebrew/bin/python3` outlives the version it points to.
pub fn absolute_path(path: &Path, base: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in base.join(path).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// What a running filter reports. It comes from one of the filter's threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterEvent {
    /// New answers are in. Sent once per burst of them.
    Answered,
    /// The filter stopped and answers no more. [`Filter::error`] says why.
    Stopped,
}

#[derive(Clone, Debug)]
pub struct StartOptions {
    /// The waveform the filter names values of, for the program to find in
    /// `WEFT_WAVEFORM`.
    pub waveform: Option<PathBuf>,
    /// How long the program may take to answer while values wait for it.
    /// Past that it is stopped.
    pub timeout: Duration,
}

impl Default for StartOptions {
    fn default() -> Self {
        Self {
            waveform: None,
            timeout: Duration::from_secs(10),
        }
    }
}

/// A running filter program. Dropping it stops the program.
pub struct Filter {
    spec: FilterSpec,
    shared: Arc<Shared>,
    /// Values to ask for. `None` for a filter without a program.
    requests: Option<Sender<Box<str>>>,
}

struct Shared {
    name: String,
    /// The answer for each value asked, `None` where it was an empty line.
    answers: RwLock<HashMap<Box<str>, Option<Label>>>,
    /// Values asked for and not answered yet, so they are asked once.
    pending: Mutex<HashSet<Box<str>>>,
    /// Values written to the program and not answered yet, oldest first.
    sent: Mutex<VecDeque<Box<str>>>,
    /// When the program last answered, or was last asked while it owed
    /// nothing.
    progress: Mutex<Instant>,
    error: OnceLock<String>,
    process: Mutex<Option<Process>>,
    on_event: Box<dyn Fn(FilterEvent) + Send + Sync>,
}

impl Filter {
    /// Starts the program. `on_event` runs on the filter's threads, as
    /// answers come in and when the filter stops.
    pub fn start(
        spec: &FilterSpec,
        options: &StartOptions,
        on_event: impl Fn(FilterEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        let name = spec.name();
        let (child, stdin, stdout, stderr) = spawn(spec, options.waveform.as_deref())?;
        let process = Process::new(child);
        let shared = Arc::new(Shared {
            name: name.clone(),
            answers: RwLock::default(),
            pending: Mutex::default(),
            sent: Mutex::default(),
            progress: Mutex::new(Instant::now()),
            error: OnceLock::new(),
            process: Mutex::new(Some(process)),
            on_event: Box::new(on_event),
        });
        let (tx, rx) = mpsc::channel();
        let (stderr_done_tx, stderr_done) = mpsc::channel();
        let spawn = |role: &str, f: Box<dyn FnOnce() + Send>| {
            std::thread::Builder::new()
                .name(format!("filter {role} {name}"))
                .spawn(f)
                .context("could not start a thread for the filter")
        };
        let started = (|| {
            let s = shared.clone();
            let tail = Arc::new(Mutex::new(VecDeque::new()));
            let t = tail.clone();
            spawn(
                "stderr",
                Box::new(move || {
                    read_stderr(stderr, &format!("filter {}", s.name), &t);
                    let _ = stderr_done_tx.send(());
                }),
            )?;
            let s = shared.clone();
            spawn(
                "reader",
                Box::new(move || read_answers(stdout, &s, &tail, &stderr_done)),
            )?;
            let s = shared.clone();
            spawn("writer", Box::new(move || write_requests(stdin, rx, &s)))?;
            // Apart from the writer, which a full pipe can hold up for good.
            let s = shared.clone();
            let timeout = options.timeout;
            spawn("watchdog", Box::new(move || watch(&s, timeout)))?;
            anyhow::Ok(())
        })();
        if let Err(e) = started {
            shared.close();
            return Err(e);
        }
        Ok(Self {
            spec: spec.clone(),
            shared,
            requests: Some(tx),
        })
    }

    /// A filter that runs nothing and never answers, as a stand-in where
    /// processes must not start, like in tests. `on_event` hears of it
    /// stopping, see [`Filter::fail`].
    pub fn inert(spec: &FilterSpec, on_event: impl Fn(FilterEvent) + Send + Sync + 'static) -> Self {
        Self {
            spec: spec.clone(),
            shared: Arc::new(Shared {
                name: spec.name(),
                answers: RwLock::default(),
                pending: Mutex::default(),
                sent: Mutex::default(),
                progress: Mutex::new(Instant::now()),
                error: OnceLock::new(),
                process: Mutex::new(None),
                on_event: Box::new(on_event),
            }),
            requests: None,
        }
    }

    /// Stops the filter for `reason`, as when its program goes wrong: the
    /// reason is its error and it reports [`FilterEvent::Stopped`].
    pub fn fail(&self, reason: impl Into<String>) {
        self.shared.fail(reason.into());
    }

    pub fn spec(&self) -> &FilterSpec {
        &self.spec
    }

    pub fn name(&self) -> &str {
        &self.shared.name
    }

    /// Stops the program, without reporting it as a problem. Answers that
    /// are in stay.
    pub fn stop(&self) {
        self.shared.close();
    }

    /// Why the filter stopped, once it has.
    pub fn error(&self) -> Option<&str> {
        self.shared.error.get().map(String::as_str)
    }

    /// The name the filter gave `bits`. Without an answer yet, it asks the
    /// program and returns `None` until the answer is in.
    pub fn label(&self, bits: &Bits) -> Option<Label> {
        let key = self.spec.radix.text(bits)?;
        if let Some(answer) = read(&self.shared.answers).get(key.as_str()) {
            return answer.clone();
        }
        let requests = self.requests.as_ref()?;
        if self.shared.error.get().is_some() {
            return None;
        }
        let key: Box<str> = key.into();
        if lock(&self.shared.pending).insert(key.clone()) {
            // Fails only once the writer is gone, and then `error` is set.
            let _ = requests.send(key);
        }
        None
    }

    /// Like [`Filter::label`], but tells a value whose answer is still to
    /// come (`None`) from one without a name (`Some(None)`). A filter that
    /// stopped names nothing more, so it never leaves a value waiting.
    pub fn lookup(&self, bits: &Bits) -> Option<Option<Label>> {
        let Some(key) = self.spec.radix.text(bits) else {
            return Some(None);
        };
        if let Some(answer) = read(&self.shared.answers).get(key.as_str()) {
            return Some(answer.clone());
        }
        if self.requests.is_none() || self.shared.error.get().is_some() {
            return Some(None);
        }
        // Asks for it. Stopping in between leaves it unanswered for good.
        self.label(bits);
        if self.shared.error.get().is_some() {
            return Some(None);
        }
        None
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        self.shared.close();
    }
}

impl fmt::Debug for Filter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Filter")
            .field("spec", &self.spec)
            .field("error", &self.error())
            .finish_non_exhaustive()
    }
}

impl Shared {
    /// Records why the filter stopped and stops the program. Only the first
    /// reason counts, and only it is reported.
    fn fail(&self, reason: String) {
        if self.error.set(reason).is_ok() {
            self.kill();
            (self.on_event)(FilterEvent::Stopped);
        }
    }

    /// Stops the program without reporting it, for a filter going away.
    fn close(&self) {
        let _ = self.error.set("closed".into());
        self.kill();
    }

    /// Stops the program and waits for it on a thread of its own, as this
    /// may run on the UI thread. Without the wait the process would linger
    /// as a zombie until Weft quits.
    fn kill(&self) {
        let Some(mut process) = lock(&self.process).take() else {
            return;
        };
        process.kill();
        let reaper = std::thread::Builder::new()
            .name(format!("filter reaper {}", self.name))
            .spawn(move || {
                process.wait();
            });
        if let Err(e) = reaper {
            log::warn!("could not wait for value filter {}: {e}", self.name);
        }
    }

    /// How the program ended, waiting a moment for it to exit.
    fn exit_status(&self) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            let status = lock(&self.process).as_mut().and_then(|p| p.try_wait().ok().flatten());
            if status.is_some() || Instant::now() >= deadline {
                return status;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Starts `spec`'s program with its three pipes, in the folder of its
/// script or its own. `waveform` goes to it in `WEFT_WAVEFORM`.
pub(crate) fn spawn(
    spec: &FilterSpec,
    waveform: Option<&Path>,
) -> Result<(Child, ChildStdin, ChildStdout, ChildStderr)> {
    // Views and the app give full paths. A bare name comes from a client
    // of the control socket.
    let program = if is_bare(&spec.program) {
        let name = spec.program.to_string_lossy();
        find_program(&name, true).with_context(|| format!("no program named {name} on PATH"))?
    } else {
        spec.program.clone()
    };
    let mut command = std::process::Command::new(&program);
    command
        .args(&spec.args)
        .env("PYTHONUNBUFFERED", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = spec
        .script()
        .unwrap_or(&program)
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
    {
        command.current_dir(dir);
    }
    if let Some(waveform) = waveform {
        command.env("WEFT_WAVEFORM", waveform);
    }
    // So `#!/usr/bin/env python3` finds the Python the user's shell does.
    if let Some(path) = shell_path(true) {
        command.env("PATH", path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // A group of its own, so stopping the program also stops what it
        // started, such as the program behind a wrapper script.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // A console program started from a windowed app would open a
        // console window of its own.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Held until it is in its job, see `Process::new`, so nothing it
        // starts can get out of the job first.
        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("could not start {}", program.display()))?;
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        unreachable!("all three pipes were asked for");
    };
    Ok((child, stdin, stdout, stderr))
}

/// A started program, with what it started in turn.
pub(crate) struct Process {
    child: Child,
    /// Whether the program was waited for. Until then its id cannot go to
    /// another process, so neither can its process group's.
    reaped: bool,
    /// On Windows a job holds the program and the processes it starts. On
    /// Unix they share a process group whose id is the program's.
    #[cfg(windows)]
    job: Option<job::Job>,
}

/// The process groups of the programs not waited for yet, so Weft can stop
/// them all as it quits. On Windows their jobs do that by themselves.
#[cfg(unix)]
static GROUPS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Stops every value filter and decoder program still running, with what
/// they started. For quitting: a filter whose stdin closes may not end, and
/// in a process group of its own the hangup does not reach it.
pub fn stop_all_programs() {
    #[cfg(unix)]
    for group in std::mem::take(&mut *lock(&GROUPS)) {
        kill_group(group);
    }
}

/// Kills process group `group` on Unix. Call it only while the group's first
/// process has not been waited for, as only then the id is surely still
/// the group's.
#[cfg(unix)]
pub fn kill_group(group: u32) {
    if let Ok(group) = libc::pid_t::try_from(group) {
        // SAFETY: kill has no memory effects. A negative id names the
        // process group.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

impl Process {
    /// Takes over a program from [`spawn`]. On Windows it starts suspended
    /// and runs from here, once it is in its job.
    pub(crate) fn new(child: Child) -> Self {
        #[cfg(unix)]
        lock(&GROUPS).push(child.id());
        #[cfg(windows)]
        let job = job::Job::new(&child);
        #[cfg_attr(not(windows), expect(unused_mut))]
        let mut process = Self {
            #[cfg(windows)]
            job,
            child,
            reaped: false,
        };
        #[cfg(windows)]
        if !job::resume(process.child.id()) {
            // Never runs, so it ends here and reads and writes fail.
            process.kill();
        }
        process
    }

    /// The program's exit status once it ended, without waiting.
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let status = self.child.try_wait();
        if matches!(status, Ok(Some(_))) {
            self.reaped_now();
        }
        status
    }

    /// Waits for the program to end.
    pub(crate) fn wait(&mut self) {
        if self.child.wait().is_ok() {
            self.reaped_now();
        }
    }

    /// Stops what the program left running in its group, right after it
    /// was waited for, so its id had no time to go to another group.
    fn reaped_now(&mut self) {
        let first = !std::mem::replace(&mut self.reaped, true);
        #[cfg(unix)]
        if first {
            let id = self.child.id();
            kill_group(id);
            lock(&GROUPS).retain(|g| *g != id);
        }
        #[cfg(windows)]
        let _ = first;
    }

    /// Stops the program and everything it started that is still running.
    pub(crate) fn kill(&mut self) {
        // Once waited for, the group went with it, see `reaped_now`.
        #[cfg(unix)]
        if !self.reaped {
            kill_group(self.child.id());
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.kill();
        }
        // Does nothing to a process that was waited for already.
        let _ = self.child.kill();
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle as _;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        TerminateJobObject,
    };

    /// A job object that the filter's program and its children belong to.
    /// Closing it, also when Weft ends, stops them all.
    pub struct Job(HANDLE);

    // SAFETY: a job handle may be used from any thread.
    unsafe impl Send for Job {}

    impl Job {
        pub fn new(child: &Child) -> Option<Self> {
            // SAFETY: plain calls with a valid process handle and a zeroed
            // limit structure, which is a valid value for it.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return None;
                }
                let job = Self(job);
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let set = SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                let assigned = AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE);
                (set != 0 && assigned != 0).then_some(job)
            }
        }

        pub fn kill(&self) {
            // SAFETY: the handle is open until drop.
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    /// Lets a process that was created suspended run. Returns whether a
    /// thread of it was resumed.
    pub fn resume(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
        // SAFETY: plain calls on handles opened here and closed once, with
        // an entry structure whose size field is set as the calls require.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut resumed = false;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        resumed |= ResumeThread(thread) != u32::MAX;
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            resumed
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is open and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Stops a program that owes answers and has gone quiet for `timeout`.
fn watch(shared: &Shared, timeout: Duration) {
    while shared.error.get().is_none() {
        std::thread::sleep(TICK);
        let owed = !lock(&shared.sent).is_empty();
        if owed && lock(&shared.progress).elapsed() >= timeout {
            let mut reason = format!("did not answer within {} s", timeout.as_secs_f32());
            if read(&shared.answers).is_empty() {
                // The usual cause in a filter that never answered.
                reason.push_str(". A filter has to flush its output after each line");
            }
            shared.fail(reason);
        }
    }
}

/// Writes the values asked for, in batches.
fn write_requests(stdin: ChildStdin, rx: Receiver<Box<str>>, shared: &Shared) {
    let mut out = BufWriter::new(stdin);
    // Ends once the filter is dropped or stopped. Closing stdin tells the
    // program. A stopped filter that undo history keeps would otherwise
    // hold this thread for good.
    loop {
        let first = match rx.recv_timeout(TICK) {
            Ok(first) => first,
            Err(mpsc::RecvTimeoutError::Timeout) if shared.error.get().is_none() => continue,
            Err(_) => return,
        };
        for key in std::iter::once(first).chain(rx.try_iter()) {
            {
                // Queued before it is written, so the reader always finds it.
                let mut sent = lock(&shared.sent);
                if sent.is_empty() {
                    *lock(&shared.progress) = Instant::now();
                }
                sent.push_back(key.clone());
            }
            if out
                .write_all(key.as_bytes())
                .and_then(|()| out.write_all(b"\n"))
                .is_err()
            {
                // The program is gone. The reader sees it and says why.
                return;
            }
        }
        if out.flush().is_err() {
            return;
        }
    }
}

/// Reads one answer per line until the program closes stdout, then
/// records why it stopped.
fn read_answers(stdout: ChildStdout, shared: &Shared, tail: &Mutex<VecDeque<String>>, stderr_done: &Receiver<()>) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match read_line_within(&mut reader, &mut line, MAX_ANSWER_BYTES) {
            Ok(0) => break,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                shared.fail(e.to_string());
                return;
            }
            Err(_) => break,
            Ok(_) => {}
        }
        let Some(key) = lock(&shared.sent).pop_front() else {
            shared.fail("answered more lines than it was asked for".into());
            return;
        };
        *lock(&shared.progress) = Instant::now();
        let answer = parse_answer(&String::from_utf8_lossy(&line));
        {
            let mut answers = write(&shared.answers);
            if answers.len() >= MAX_ANSWERS {
                answers.clear();
            }
            answers.insert(key.clone(), answer);
        }
        lock(&shared.pending).remove(&key);
        // The rest of a burst is read before anyone is told.
        if reader.buffer().is_empty() {
            (shared.on_event)(FilterEvent::Answered);
        }
    }
    if shared.error.get().is_some() {
        return;
    }
    let status = shared.exit_status();
    // The last words on stderr usually say what went wrong.
    let _ = stderr_done.recv_timeout(Duration::from_millis(500));
    let mut reason = match status {
        Some(s) if s.success() => "stopped".to_string(),
        Some(s) => match s.code() {
            Some(code) => format!("stopped with exit code {code}"),
            None => format!("stopped ({s})"),
        },
        None => "closed its output".to_string(),
    };
    if let Some(last) = lock(tail).back() {
        reason.push_str(": ");
        reason.push_str(last);
    }
    shared.fail(reason);
}

/// Reads one line, newline included, like `read_until`, but fails with
/// `InvalidData` once it is longer than `max` bytes without ending, so a
/// program that never writes a newline cannot fill the memory.
pub(crate) fn read_line_within(reader: &mut impl BufRead, line: &mut Vec<u8>, max: usize) -> std::io::Result<usize> {
    let n = reader.take(max as u64 + 1).read_until(b'\n', line)?;
    if n > max && line.last() != Some(&b'\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("wrote a line longer than {} KiB", max / 1024),
        ));
    }
    Ok(n)
}

/// Logs what the program writes to stderr under `name`, and keeps the last lines.
pub(crate) fn read_stderr(stderr: ChildStderr, name: &str, tail: &Mutex<VecDeque<String>>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.by_ref().take(64 * 1024).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line).trim().to_string();
        if text.is_empty() {
            continue;
        }
        log::debug!("{name}: {text}");
        let mut tail = lock(tail);
        if tail.len() == STDERR_LINES {
            tail.pop_front();
        }
        tail.push_back(text);
    }
}

/// One line from a filter: a name, `?color?name`, or nothing. Unknown
/// colors are left out, as GTKWave does.
fn parse_answer(line: &str) -> Option<Label> {
    let line = line.trim();
    let (color, text) = match split_color(line) {
        Some((name, text)) => (MapColor::parse(name), text),
        None => (None, line),
    };
    (!text.is_empty()).then(|| Label {
        text: text.into(),
        color,
    })
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read<T>(l: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(l: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Bits<'static> {
        Bits::from_str_msb(s)
    }

    #[test]
    fn a_line_may_not_run_on_forever() {
        let mut line = Vec::new();
        let mut short = std::io::Cursor::new(b"abc\ndef".to_vec());
        assert_eq!(read_line_within(&mut short, &mut line, 4).unwrap(), 4);
        assert_eq!(line, b"abc\n");
        line.clear();
        assert_eq!(read_line_within(&mut short, &mut line, 4).unwrap(), 3);
        let mut long = std::io::Cursor::new(b"abcdef\n".to_vec());
        let e = read_line_within(&mut long, &mut Vec::new(), 4).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn values_go_out_with_gtkwave_digits() {
        let v = b("0000101000000101");
        assert_eq!(FilterRadix::Hex.text(&v).as_deref(), Some("0A05"));
        assert_eq!(FilterRadix::Bin.text(&v).as_deref(), Some("0000101000000101"));
        assert_eq!(FilterRadix::Oct.text(&v).as_deref(), Some("005005"));
        assert_eq!(FilterRadix::Dec.text(&v).as_deref(), Some("2565"));
        assert_eq!(FilterRadix::Signed.text(&v).as_deref(), Some("2565"));
        assert_eq!(FilterRadix::Signed.text(&b("11111101")).as_deref(), Some("-3"));
        assert_eq!(FilterRadix::Dec.text(&b("11111101")).as_deref(), Some("253"));
        // A width that is not a multiple of four keeps its top digit.
        assert_eq!(FilterRadix::Hex.text(&b("10011")).as_deref(), Some("13"));
        let word = Bits::Word {
            width: 32,
            value: 0x00a0_0513,
        };
        assert_eq!(FilterRadix::Hex.text(&word).as_deref(), Some("00A00513"));
        // Weak levels count as their value.
        assert_eq!(FilterRadix::Bin.text(&b("HL")).as_deref(), Some("10"));
    }

    #[test]
    fn unknown_bits_are_never_sent() {
        for radix in FilterRadix::ALL {
            assert_eq!(radix.text(&b("10x1")), None);
            assert_eq!(radix.text(&b("zzzz")), None);
            assert_eq!(radix.text(&b("")), None);
        }
    }

    #[test]
    fn answers_take_colors_and_may_be_empty() {
        let label = parse_answer("li a0,10\r\n").unwrap();
        assert_eq!(&*label.text, "li a0,10");
        assert_eq!(label.color, None);
        let red = parse_answer("?red?trap\n").unwrap();
        assert_eq!((&*red.text, red.color), ("trap", Some(MapColor::Red)));
        let odd = parse_answer("?CadetBlue?isync").unwrap();
        assert_eq!((&*odd.text, odd.color), ("isync", None));
        assert_eq!(parse_answer("\n"), None);
        assert_eq!(parse_answer("  \r\n"), None);
        assert_eq!(parse_answer("?red?\n"), None);
    }

    #[test]
    fn specs_name_quote_and_list_their_files() {
        let mut spec = FilterSpec::new("/opt/tools/rv-disasm.py");
        assert_eq!(spec.name(), "rv-disasm");
        spec.args = vec!["--xlen".into(), "32".into(), "my file".into()];
        assert_eq!(spec.command_line(), "/opt/tools/rv-disasm.py --xlen 32 \"my file\"");
        spec.name = Some("rv32".into());
        assert_eq!(spec.name(), "rv32");
    }

    #[test]
    fn interpreters_go_by_their_script() {
        // Absolute on every system, and nothing needs to exist.
        let base = std::env::temp_dir();
        let path = |p: &str| base.join(p).to_string_lossy().into_owned();
        let mut python = FilterSpec::new(base.join("venv/bin/python3.12"));
        python.args = vec![
            "-u".into(),
            "-I".into(),
            path("lib"),
            path("tools/disasm.py"),
            "--xlen=32".into(),
        ];
        assert_eq!(python.script(), Some(base.join("tools/disasm.py").as_path()));
        assert_eq!(python.name(), "disasm");
        assert_eq!(python.dir(), Some(base.join("tools").as_path()));
        assert_eq!(
            python.files(),
            [base.join("venv/bin/python3.12"), base.join("tools/disasm.py")]
        );

        // A module has no file to run in or watch, but names the filter.
        python.args = vec!["-m".into(), "rv_disasm".into()];
        assert_eq!(python.script(), None);
        assert_eq!(python.name(), "rv_disasm");
        assert_eq!(python.dir(), Some(base.join("venv/bin").as_path()));
        assert_eq!(python.files(), [base.join("venv/bin/python3.12")]);

        // Any other program runs in its own folder, whatever its arguments.
        let mut tool = FilterSpec::new(base.join("bin/rv-disasm"));
        tool.args = vec![path("fw/firmware.elf")];
        assert_eq!(tool.script(), None);
        assert_eq!(tool.name(), "rv-disasm");
        assert_eq!(tool.dir(), Some(base.join("bin").as_path()));
        assert_eq!(tool.files(), [base.join("bin/rv-disasm")]);

        // A program not found on the PATH is not watched as a file in the
        // current folder, its script still is.
        let mut bare = FilterSpec::new("python3");
        bare.args = vec![path("tools/disasm.py")];
        assert_eq!(bare.files(), [base.join("tools/disasm.py")]);

        for (program, interpreter) in [
            ("python3.12", true),
            ("pythonw.exe", true),
            ("perl5.34", true),
            ("tclsh8.6", true),
            ("Rscript", true),
            ("pythonista", false),
            ("rv-disasm", false),
        ] {
            assert_eq!(is_interpreter(Path::new(program)), interpreter, "{program}");
        }
    }

    #[test]
    fn command_lines_split_back_into_their_words() {
        let mut spec = FilterSpec::new("/opt/my tools/rv.py");
        spec.args = vec![
            "--name=it's".into(),
            String::new(),
            "say \"hi\"".into(),
            r"C:\fw\a b.elf".into(),
            // Backslashes before a quote, as a folder with a space ends.
            r"--out=C:\Program Files\fw\".into(),
            r#"a\"b c\\"#.into(),
            "--xlen".into(),
        ];
        let line = spec.command_line();
        let mut words = vec![spec.program.to_string_lossy().into_owned()];
        words.extend(spec.args.clone());
        assert_eq!(split_command(&line), words, "{line}");
        // As typed by hand.
        assert_eq!(
            split_command("  python3  -u 'my dir/x.py'\t--a=\"b c\" "),
            ["python3", "-u", "my dir/x.py", "--a=b c"]
        );
        assert_eq!(split_command(r"C:\tools\rv.exe"), [r"C:\tools\rv.exe"]);
        assert_eq!(split_command(r#""C:\my dir\" x"#), [r#"C:\my dir" x"#]);
        assert_eq!(split_command(r#""C:\my dir\\" x"#), [r"C:\my dir\", "x"]);
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn hidden_characters_show_as_escapes() {
        assert_eq!(shown("rv-disasm"), "rv-disasm");
        assert_eq!(shown("a\nb\tc\u{202E}d\u{200B}"), r"a\nb\tc\u{202e}d\u{200b}");
        // Text in other scripts is no trick.
        assert_eq!(shown("défilé_日本"), "défilé_日本");

        // A view cannot push a command off the prompt with line breaks, or
        // turn it around, and the line shows what runs once edited.
        let mut spec = FilterSpec::new("/usr/bin/python3");
        spec.args = vec!["-c".into(), "print(1)\n\n; import os".into(), "\u{202E}fdp.exe".into()];
        spec.name = Some("rv\u{202E}".into());
        let line = spec.command_line();
        assert_eq!(line, r#"/usr/bin/python3 -c "print(1)\n\n; import os" \u{202e}fdp.exe"#);
        assert_eq!(
            split_command(&line),
            ["/usr/bin/python3", "-c", r"print(1)\n\n; import os", r"\u{202e}fdp.exe"]
        );
        assert_eq!(spec.name(), r"rv\u{202e}");
        spec.name = None;
        spec.program = PathBuf::from("/opt/\u{202E}vr");
        assert_eq!(spec.name(), r"\u{202e}vr");
    }

    #[test]
    fn programs_are_found_on_a_path() {
        let dir = std::env::temp_dir().join(format!("weft-filter-{}-path", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = if cfg!(windows) { "rv-disasm.exe" } else { "rv-disasm" };
        std::fs::write(dir.join(file), "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir.join(file), std::fs::Permissions::from_mode(0o755)).unwrap();
            // A file that cannot run is passed over, as a shell does.
            std::fs::write(dir.join("notes"), "").unwrap();
            assert_eq!(find_in_path("notes", dir.as_os_str()), None);
        }
        let path = std::env::join_paths([std::env::temp_dir().join("weft-no-such-dir"), dir.clone()]).unwrap();
        assert_eq!(find_in_path("rv-disasm", &path), Some(dir.join(file)));
        assert_eq!(find_in_path("weft-surely-not-here", &path), None);
        assert!(is_bare(Path::new("python3")));
        assert!(!is_bare(Path::new("./python3")));
        assert!(!is_bare(&dir.join(file)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn picked_scripts_run_through_their_interpreter() {
        let dir = std::env::temp_dir().join(format!("weft-filter-{}-pick", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("disasm.py");
        std::fs::write(&script, "").unwrap();
        let spec = FilterSpec::for_file(&script);
        match ["python3", "python", "py"].iter().find_map(|n| find_program(n, false)) {
            // Which Python the system has varies, it only has to be one.
            Some(_) => {
                assert!(is_interpreter(&spec.program), "{spec:?}");
                assert_eq!(spec.args, [script.to_string_lossy()]);
                assert_eq!(spec.name(), "disasm");
            }
            None => assert_eq!(spec, FilterSpec::new(&script)),
        }
        let unknown = dir.join("table.txt");
        std::fs::write(&unknown, "").unwrap();
        assert_eq!(FilterSpec::for_file(&unknown), FilterSpec::new(&unknown));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(
                FilterSpec::for_file(&script),
                FilterSpec::new(&script),
                "it runs by itself"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn typed_commands_find_their_program_and_files() {
        let dir = std::env::temp_dir().join(format!("weft-filter-{}-typed", std::process::id()));
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        let table = dir.join("table.txt");
        std::fs::write(&table, "").unwrap();
        let python = PathBuf::from(if cfg!(windows) {
            "C:/py/python3.exe"
        } else {
            "/py/bin/python3"
        });
        let find = |n: &str| (n == "python3").then(|| python.clone());
        let words = |line: &str| split_command(line);

        // A program on the PATH, with a file next to the waveform.
        let spec =
            FilterSpec::from_command(&words("python3 -m rv --table table.txt --x=table.txt"), &dir, find).unwrap();
        assert_eq!(spec.program, python);
        let table_arg = table.to_string_lossy();
        assert_eq!(
            spec.args,
            ["-m", "rv", "--table", &*table_arg, &format!("--x={table_arg}")]
        );

        // Marked as a path, a file that is not there yet goes absolute too.
        // Unmarked, it may be any word.
        let spec = FilterSpec::from_command(&words("python3 --elf=./build/fw.elf out.log"), &dir, find).unwrap();
        let elf = absolute_path(Path::new("build/fw.elf"), &dir);
        assert_eq!(
            spec.args,
            [format!("--elf={}", elf.to_string_lossy()), "out.log".into()]
        );

        // A program next to the waveform comes before one on the PATH.
        let local = dir.join("tools").join(if cfg!(windows) { "rv.exe" } else { "rv" });
        std::fs::write(&local, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let typed = if cfg!(windows) { "tools/rv.exe" } else { "./tools/rv" };
        let spec = FilterSpec::from_command(&words(typed), &dir, |_| None).unwrap();
        assert_eq!(spec, FilterSpec::new(&local));

        let err = |line: &str| FilterSpec::from_command(&words(line), &dir, |_| None).unwrap_err();
        assert_eq!(err("python4 x"), "no program named python4 on PATH");
        assert!(err("tools/gone").starts_with("no program at"), "{}", err("tools/gone"));
        assert_eq!(
            err("./table.txt"),
            "./table.txt is not a program, and Weft knows no interpreter for it"
        );

        // A bare name is never one in the waveform's folder, which may hold
        // files from anyone, even when the PATH has no such program.
        let planted = dir.join(if cfg!(windows) { "python3.exe" } else { "python3" });
        std::fs::copy(&local, &planted).unwrap();
        let spec = FilterSpec::from_command(&words("python3 x.py"), &dir, find).unwrap();
        assert_eq!(spec.program, python);
        let typed = if cfg!(windows) { "python3.exe" } else { "python3" };
        assert_eq!(
            err(typed),
            format!(
                "no program named {typed} on PATH, write ./{typed} for the one in {}",
                dir.display()
            )
        );
        assert_eq!(err(""), "no program given");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn argument_paths_are_whole_arguments_or_option_values() {
        let upper = |p: &str| Some(p.to_uppercase());
        assert_eq!(map_arg_path("fw.elf", upper), "FW.ELF");
        assert_eq!(map_arg_path("--elf=fw.elf", upper), "--elf=FW.ELF");
        assert_eq!(map_arg_path("--xlen", upper), "--xlen");
        assert_eq!(map_arg_path("fw.elf", |_| None), "fw.elf");
    }

    #[test]
    fn absolute_paths_work_out_dots_but_keep_links() {
        let base = std::env::temp_dir().join("proj/sim");
        assert_eq!(
            absolute_path(Path::new("../tools/./disasm.py"), &base),
            std::env::temp_dir().join("proj/tools/disasm.py")
        );
        let abs = std::env::temp_dir().join("venv/bin/python");
        assert_eq!(absolute_path(&abs, &base), abs);
    }

    #[test]
    fn specs_keep_defaults_out_of_files() {
        #[derive(Serialize, Deserialize)]
        struct Wrap {
            filter: FilterSpec,
        }
        let text = toml::to_string(&Wrap {
            filter: FilterSpec::new("/bin/f"),
        })
        .unwrap();
        assert!(
            !text.contains("radix") && !text.contains("args") && !text.contains("name"),
            "{text}"
        );
        let mut spec = FilterSpec::new("/bin/f");
        spec.radix = FilterRadix::Bin;
        spec.args = vec!["-x".into()];
        let text = toml::to_string(&Wrap { filter: spec.clone() }).unwrap();
        assert!(text.contains("radix = \"bin\""), "{text}");
        let back: Wrap = toml::from_str(&text).unwrap();
        assert_eq!(back.filter, spec);
        assert_eq!(FilterRadix::from_key("BIN"), Some(FilterRadix::Bin));
        // Files and the command line name a radix alike.
        for radix in FilterRadix::ALL.into_iter().filter(|r| *r != FilterRadix::default()) {
            spec.radix = radix;
            let text = toml::to_string(&Wrap { filter: spec.clone() }).unwrap();
            assert!(text.contains(&format!("radix = \"{}\"", radix.key())), "{text}");
        }
    }

    #[test]
    fn an_inert_filter_never_answers() {
        let f = Filter::inert(&FilterSpec::new("/bin/f"), |_| {});
        assert_eq!(f.label(&b("0001")), None);
        assert_eq!(f.error(), None);
        assert_eq!(f.name(), "f");
    }
}
