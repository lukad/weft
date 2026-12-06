//! The command line. `weft FILE` opens the file in the running window, or
//! starts Weft when none runs. The subcommands control a running window.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use weft_core::control::{Command, Instance, PROTOCOL, Reply};
use weft_core::derive::{self, DecoderSpec, ParamValue};
use weft_core::filter::find_in_path;
use weft_core::project::Project;
use weft_core::{FilterRadix, FilterSpec};

use super::client::{Connection, Found, PickError, Selector, discover, normalize, pick};
use super::{entry_path, instance_dir, now_ms};

/// How long a new Weft may take to start taking commands. The first start
/// after an install can be slow while the system checks the app.
const START_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(
    name = "weft",
    version,
    about = "A fast, friendly waveform viewer",
    // So `weft -w 12 goto 1us` reads goto as the command, not as FILE.
    subcommand_precedence_over_arg = true,
    after_help = "When Weft is already running, FILE opens in its window. Otherwise Weft starts in the \
                  background, or in this terminal with --foreground. With flags after FILE, the command returns \
                  once they apply. Without -w, \
                  commands go to the window that shows FILE, or else to the window used last."
)]
pub struct Args {
    /// A waveform (.vcd, .fst, .ghw) or a saved view (.weft) to open.
    pub file: Option<PathBuf>,
    /// Start a new window even when Weft is already running.
    #[arg(long, requires = "file")]
    pub new: bool,
    /// Load a value map file once FILE is open. Rows use it as its '# signals:' lines say,
    /// `weft add --map` points rows at it by hand. Repeat it for more.
    #[arg(long, value_name = "MAP", requires = "file")]
    pub map: Vec<PathBuf>,
    /// Add signals once FILE is open. Repeat it for more.
    #[arg(long, value_name = "PATH", requires = "file")]
    pub add: Vec<String>,
    /// Put the cursor at TIME once FILE is open.
    #[arg(long, value_name = "TIME", requires = "file")]
    pub goto: Option<String>,
    /// Show the time range START..END once FILE is open.
    #[arg(long, value_name = "START..END", requires = "file")]
    pub range: Option<String>,
    /// Add a marker at TIME, named when given as TIME:NAME. Repeat it for more.
    #[arg(long, value_name = "TIME[:NAME]", requires = "file")]
    pub marker: Vec<String>,
    /// Run Weft in this terminal and return once its window closes. From a terminal Weft
    /// otherwise starts in the background and the command returns right away.
    #[arg(long, conflicts_with_all = ["map", "add", "goto", "range", "marker"])]
    pub foreground: bool,
    /// The window to control: its process id, or a file it shows.
    #[arg(short, long, global = true, env = "WEFT_WINDOW", value_name = "PID|FILE")]
    pub window: Option<String>,
    #[command(subcommand)]
    pub command: Option<Verb>,
}

#[derive(Subcommand)]
pub enum Verb {
    /// Add signals: exact paths, scopes, or globs like 'top.*.valid' and 'top.**.clk'.
    Add {
        /// A signal path, a scope path or a glob. Quote globs so the shell leaves them alone.
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<String>,
        /// Add the nested scopes of a scope as well.
        #[arg(short, long)]
        recursive: bool,
        /// Go ahead when that adds more than 2000 signals.
        #[arg(long)]
        all: bool,
        /// Load this value map file and show the added signals' values with its names.
        #[arg(long, value_name = "MAP")]
        map: Option<PathBuf>,
        /// Start this value filter program and show the added signals' values with its
        /// names. 'weft filter' takes arguments and a radix for it.
        #[arg(long, value_name = "PROGRAM", conflicts_with = "map")]
        filter: Option<String>,
    },
    /// Remove signal rows by path or glob.
    Remove {
        /// A signal path or a glob.
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<String>,
    },
    /// Put the cursor at a time, like 1.5us or a tick count.
    Goto {
        /// A time with a unit (1.5us), or a tick count.
        time: String,
    },
    /// Show a time range (1us 2us, or 1us..2us), or the whole file (fit).
    Zoom {
        /// START END, START..END, or fit.
        #[arg(required = true, num_args = 1..=2, value_name = "RANGE")]
        range: Vec<String>,
    },
    /// Add a marker at a time.
    Marker {
        /// A time with a unit (1.5us), or a tick count.
        time: String,
        /// The marker's name. A marker of that name moves to TIME instead.
        name: Option<String>,
    },
    /// Read the file again, keeping the view.
    Reload,
    /// Apply a saved .weft view to the open file.
    View {
        /// The .weft file to apply.
        file: PathBuf,
    },
    /// Load a value map file, which names the values of buses, or read it again.
    Map {
        /// The map file: lines of a value and its name, as GTKWave translate filter files have them.
        file: PathBuf,
        /// Rows to show with this map, by path or glob. Without, the map applies to the
        /// signals its '# signals:' lines name.
        #[arg(value_name = "ROWS")]
        rows: Vec<String>,
    },
    /// Start a value filter: a program that names bus values, as GTKWave's translate filter
    /// processes do. Weft writes each value as a line to its stdin and shows the line it
    /// answers. Run again, it starts the program over.
    Filter {
        /// The program, by path or by name on PATH. Its arguments go after --.
        program: String,
        /// Rows to show with this filter, by path or glob.
        #[arg(value_name = "ROWS")]
        rows: Vec<String>,
        /// How values are written to the program: hex, bin, oct or dec.
        #[arg(long, default_value = "hex", value_parser = parse_radix)]
        radix: FilterRadix,
        /// The name for menus and badges, in place of the program's.
        #[arg(long)]
        name: Option<String>,
        /// Signals whose rows on Automatic use the filter, by path or glob. Separate several
        /// with commas or give it again.
        #[arg(long, value_name = "GLOBS", value_delimiter = ',')]
        signals: Vec<String>,
        /// Arguments for the program. Those that start with ./ or ../, and others that are files
        /// here, are passed as absolute paths, since the program runs in its own folder.
        #[arg(last = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Add a decoder, or change the one of the same name. KIND is uart, spi, i2c, handshake,
    /// program, or the name of a decoder in the project's weft.toml.
    Decode {
        /// The kind of decoder, or a decoder of weft.toml. Left out with --run.
        #[arg(required_unless_present_any = ["run", "list"])]
        kind: Option<String>,
        /// Print the kinds of decoder with their inputs and settings, and the decoders of the
        /// weft.toml for this folder.
        #[arg(long, exclusive = true)]
        list: bool,
        /// The decoder's name, which its rows show. Without, Weft picks one.
        #[arg(long)]
        name: Option<String>,
        /// The signal on an input, like line=top.uart.tx. Give it once for each input.
        #[arg(short = 'i', long = "input", value_name = "PORT=PATH", value_parser = parse_pair)]
        inputs: Vec<(String, String)>,
        /// A setting, like baud=9600. Give it once for each setting.
        #[arg(short = 's', long = "set", value_name = "NAME=VALUE", value_parser = parse_pair)]
        params: Vec<(String, String)>,
        /// Run this decoder program, by path or by name on PATH. Its arguments go after --.
        #[arg(long, value_name = "PROGRAM")]
        run: Option<String>,
        /// Arguments for the program, passed as 'weft filter' passes them.
        #[arg(last = true, value_name = "ARGS", requires = "run")]
        args: Vec<String>,
    },
    /// List the running Weft windows.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

/// What `main` does next.
pub enum Plan {
    /// Start Weft in this process and open `file`.
    App { file: Option<PathBuf> },
    /// The work was done by another Weft process.
    Exit(i32),
}

pub fn plan(args: Args) -> Plan {
    run(args).unwrap_or_else(|e| {
        eprintln!("weft: {e}");
        Plan::Exit(2)
    })
}

fn run(args: Args) -> Result<Plan, String> {
    let selector = args.window.as_deref().map(Selector::parse);
    if let Some(verb) = args.command {
        if args.file.is_some() {
            return Err("give either a file or a command, not both".into());
        }
        return run_verb(verb, selector.as_ref());
    }
    let commands = launch_commands(&args)?;
    let Some(file) = args.file.map(|f| std::path::absolute(&f).unwrap_or(f)) else {
        return start(None, commands, args.foreground);
    };
    if args.new {
        return start(Some(file), commands, args.foreground);
    }
    let mut found = running();
    // An older or newer Weft would misread the commands.
    found.retain(|f| {
        let ok = f.instance.protocol == PROTOCOL;
        if !ok && selector.is_none() {
            eprintln!(
                "weft: leaving Weft {} (process {}) alone, it needs a restart to take commands",
                f.instance.version, f.instance.pid
            );
        }
        ok
    });
    let instances: Vec<Instance> = found.iter().map(|f| f.instance.clone()).collect();
    match pick(&instances, selector.as_ref(), Some(&normalize(&file))) {
        Err(PickError::NoneRunning) if selector.is_none() => start(Some(file), commands, args.foreground),
        Err(e) => Err(e.to_string()),
        Ok(i) => Ok(Plan::Exit(open(&mut found[i].connection, file, commands))),
    }
}

/// Starts Weft, with `file` when given. From a terminal it runs as a
/// process of its own, like other editors, so the shell gets its prompt
/// back. Commands need that as well, so the caller gets their outcome while
/// the window stays open. Otherwise, as when the Dock or a desktop launcher
/// starts Weft, or with `--foreground`, it runs in this process.
fn start(file: Option<PathBuf>, commands: Vec<Command>, foreground: bool) -> Result<Plan, String> {
    if commands.is_empty() && (foreground || !from_terminal()) {
        return Ok(Plan::App { file });
    }
    let dir = instance_dir().ok_or("Weft has nowhere to register its window")?;
    let exe = std::env::current_exe().map_err(|e| format!("could not find the weft program: {e}"))?;
    #[cfg(windows)]
    keep_std_handles();
    let mut child = background(&exe, file.as_deref())
        .spawn()
        .map_err(|e| format!("could not start Weft: {e}"))?;
    // Waiting reports a start that fails, and a second `weft FILE` right
    // after this one finds the new window instead of starting another.
    let mut connection = wait_until_ready(&dir, &mut child)?;
    match file {
        Some(file) if !commands.is_empty() => Ok(Plan::Exit(open(&mut connection, file, commands))),
        _ => Ok(Plan::Exit(0)),
    }
}

/// Whether a person started Weft from a shell. The Dock, Finder and
/// desktop launchers give it no terminal. Windows needs none of this, as a
/// GUI program started from a console does not hold it.
fn from_terminal() -> bool {
    use std::io::IsTerminal as _;
    cfg!(unix) && (std::io::stdin().is_terminal() || std::io::stdout().is_terminal() || std::io::stderr().is_terminal())
}

fn open(connection: &mut Connection, file: PathBuf, commands: Vec<Command>) -> i32 {
    let all = std::iter::once(Command::Open { path: file }).chain(commands).collect();
    send_all(connection, all)
}

/// Weft in a process of its own: nothing to write to, and out of the
/// shell's job control so Ctrl-C there leaves it alone.
fn background(exe: &Path, file: Option<&Path>) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command.arg("--foreground");
    // With `--new` it opens the file itself and looks for no other window.
    if let Some(file) = file {
        command.arg("--new").arg(file);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    command
}

/// Windows passes every inheritable handle on to a child. A caller reading
/// our output through a pipe would then wait until Weft closes, so the
/// handles this process was given stay here.
#[cfg(windows)]
fn keep_std_handles() {
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // Fails for a handle that is not there, which passes nothing on.
        unsafe {
            SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0);
        }
    }
}

/// Waits until the new Weft listens, then connects to it.
fn wait_until_ready(dir: &Path, child: &mut Child) -> Result<Connection, String> {
    let entry = entry_path(dir, &child.id().to_string());
    let started = Instant::now();
    loop {
        if let Ok(mut connection) = Connection::open(&entry)
            && connection.send(Command::Hello).is_ok_and(|reply| reply.ok)
        {
            return Ok(connection);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "Weft quit while starting ({status}), `weft --foreground FILE` runs it here and shows why"
            ));
        }
        if started.elapsed() > START_TIMEOUT {
            return Err(format!(
                "Weft started as process {} but does not take commands",
                child.id()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn run_verb(verb: Verb, selector: Option<&Selector>) -> Result<Plan, String> {
    let commands = match verb {
        Verb::List { json } => return list(json).map(|()| Plan::Exit(0)),
        Verb::Add {
            paths,
            recursive,
            all,
            map,
            filter,
        } => vec![Command::Add {
            paths,
            recursive,
            all,
            map: map.map(absolute),
            filter: filter.map(|p| filter_command(&[p])).transpose()?,
        }],
        Verb::Remove { paths } => vec![Command::Remove { paths }],
        Verb::Goto { time } => vec![Command::Goto { time: time.into() }],
        Verb::Zoom { range } => vec![zoom(&range)?],
        Verb::Marker { time, name } => vec![Command::Marker {
            time: time.into(),
            name,
        }],
        Verb::Reload => vec![Command::Reload],
        Verb::View { file } => vec![Command::View { path: absolute(file) }],
        Verb::Map { file, rows } => vec![Command::Map {
            path: absolute(file),
            rows,
        }],
        Verb::Filter {
            program,
            rows,
            radix,
            name,
            signals,
            args,
        } => {
            let mut filter = filter_command(&[vec![program], args].concat())?;
            filter.radix = radix;
            filter.name = name;
            filter.signals = signals
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            vec![Command::Filter { filter, rows }]
        }
        Verb::Decode { list: true, .. } => {
            print!("{}", decoder_list());
            return Ok(Plan::Exit(0));
        }
        Verb::Decode {
            kind,
            name,
            inputs,
            params,
            run,
            args,
            ..
        } => vec![decode_command(kind, name, inputs, params, run, args)?],
    };
    let mut found = running();
    let instances: Vec<Instance> = found.iter().map(|f| f.instance.clone()).collect();
    let i = pick(&instances, selector, None).map_err(|e| e.to_string())?;
    let instance = &instances[i];
    if instance.protocol != PROTOCOL {
        return Err(format!(
            "Weft {} (process {}) needs a restart to take commands from this version",
            instance.version, instance.pid
        ));
    }
    Ok(Plan::Exit(send_all(&mut found[i].connection, commands)))
}

fn running() -> Vec<Found> {
    instance_dir().map(|dir| discover(&dir)).unwrap_or_default()
}

/// What the flags after FILE ask for, in the order they apply.
fn launch_commands(args: &Args) -> Result<Vec<Command>, String> {
    let mut out = Vec::new();
    for map in &args.map {
        out.push(Command::Map {
            path: absolute(map.clone()),
            rows: Vec::new(),
        });
    }
    if !args.add.is_empty() {
        out.push(Command::Add {
            paths: args.add.clone(),
            recursive: false,
            all: false,
            map: None,
            filter: None,
        });
    }
    if let Some(range) = &args.range {
        let (start, end) = split_range(range)?;
        out.push(Command::Zoom {
            start: start.into(),
            end: end.into(),
        });
    }
    if let Some(time) = &args.goto {
        out.push(Command::Goto {
            time: time.as_str().into(),
        });
    }
    for marker in &args.marker {
        let (time, name) = match marker.split_once(':') {
            Some((time, name)) => (time, Some(name.to_string())),
            None => (marker.as_str(), None),
        };
        out.push(Command::Marker {
            time: time.into(),
            name,
        });
    }
    Ok(out)
}

/// A path the window can read: it runs in another directory.
fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

/// The filter for a command typed in this shell. Files are found from
/// here and programs on this shell's PATH, which may differ from the
/// window's. The program goes over as an absolute path, which is how the
/// window asks the user about it. Links stay, see `absolute_path`.
fn filter_command(words: &[String]) -> Result<FilterSpec, String> {
    let here = std::env::current_dir().map_err(|e| format!("no current folder: {e}"))?;
    FilterSpec::from_command(words, &here, |name| find_in_path(name, &std::env::var_os("PATH")?))
}

/// The kinds of decoder, then the decoders of the project file that a
/// waveform in the current folder would use.
fn decoder_list() -> String {
    let mut out = derive::describe_kinds();
    let here = std::env::current_dir().unwrap_or_default();
    // Any file in this folder finds the project file a waveform here would.
    let Some(path) = Project::find(&here.join(weft_core::project::FILE_NAME)) else {
        return out;
    };
    match Project::load(&path) {
        Ok(project) if project.decoders.is_empty() => {}
        Ok(project) => {
            out.push_str(&format!("\nDecoders of {}, added by name:\n", path.display()));
            for d in &project.decoders {
                out.push_str(&format!("{:<11}{}\n", d.name, d.kind));
            }
        }
        Err(e) => out.push_str(&format!("\n{}: {e:#}\n", path.display())),
    }
    out
}

fn decode_command(
    kind: Option<String>,
    name: Option<String>,
    inputs: Vec<(String, String)>,
    params: Vec<(String, String)>,
    run: Option<String>,
    args: Vec<String>,
) -> Result<Command, String> {
    let kind = kind.unwrap_or_else(|| derive::PROGRAM.to_string());
    let program = match run {
        Some(_) if kind != derive::PROGRAM => {
            return Err(format!(
                "--run starts a decoder program, so leave out the kind {kind} or say program"
            ));
        }
        Some(program) => Some(filter_command(&[vec![program], args].concat())?),
        None if kind == derive::PROGRAM => return Err("a decoder program needs --run PROGRAM".into()),
        None => None,
    };
    Ok(Command::Decode {
        decoder: DecoderSpec {
            name: name.unwrap_or_default(),
            kind,
            program,
            inputs: inputs.into_iter().collect(),
            params: params.into_iter().map(|(k, v)| (k, ParamValue::parse(&v))).collect(),
        },
    })
}

fn parse_pair(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_string(), v.trim().to_string())),
        _ => Err(format!("\"{s}\" is not NAME=VALUE")),
    }
}

fn parse_radix(s: &str) -> Result<FilterRadix, String> {
    FilterRadix::from_key(s).ok_or_else(|| format!("\"{s}\" is not hex, bin, oct or dec"))
}

fn zoom(range: &[String]) -> Result<Command, String> {
    let (start, end) = match range {
        [one] if one.eq_ignore_ascii_case("fit") => return Ok(Command::ZoomFit),
        [one] => split_range(one)?,
        [start, end] => (start.as_str(), end.as_str()),
        _ => return Err("zoom takes a range or fit".into()),
    };
    Ok(Command::Zoom {
        start: start.into(),
        end: end.into(),
    })
}

fn split_range(range: &str) -> Result<(&str, &str), String> {
    range
        .split_once("..")
        .ok_or_else(|| format!("\"{range}\" is not a range, write it as 1us..2us"))
}

/// Sends the commands in order and stops at the first that fails. The exit
/// code is 1 when one failed or warned.
fn send_all(connection: &mut Connection, commands: Vec<Command>) -> i32 {
    let mut code = 0;
    for command in commands {
        match connection.send(command) {
            Ok(reply) => {
                if !report(&reply) {
                    return 1;
                }
                if !reply.warnings.is_empty() {
                    code = 1;
                }
            }
            Err(e) => {
                eprintln!("weft: {e}");
                return 1;
            }
        }
    }
    code
}

/// Prints a reply's warnings and error. Returns whether it succeeded.
fn report(reply: &Reply) -> bool {
    for warning in &reply.warnings {
        eprintln!("weft: {warning}");
    }
    if let Some(error) = &reply.error {
        eprintln!("weft: {error}");
    }
    reply.ok
}

fn list(json: bool) -> Result<(), String> {
    let mut instances: Vec<Instance> = running().into_iter().map(|f| f.instance).collect();
    instances.sort_by_key(|i| Reverse(i.last_active));
    if json {
        let text = serde_json::to_string_pretty(&instances).map_err(|e| e.to_string())?;
        println!("{text}");
        return Ok(());
    }
    if instances.is_empty() {
        eprintln!("weft: no Weft window is running");
        return Ok(());
    }
    let now = now_ms();
    println!("{:<8} {:<12} FILE", "PID", "ACTIVE");
    for i in &instances {
        let mut file = i
            .file
            .as_deref()
            .map_or("(no file)".into(), |p| p.display().to_string());
        if i.loading {
            file.push_str(" (loading)");
        }
        if i.protocol != PROTOCOL {
            file.push_str(&format!(" (Weft {}, needs a restart)", i.version));
        }
        println!("{:<8} {:<12} {file}", i.pid, ago(now.saturating_sub(i.last_active)));
    }
    Ok(())
}

/// `ms` milliseconds as a short "how long ago".
fn ago(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..10 => "now".into(),
        10..60 => format!("{s} s ago"),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use weft_core::control::TimeArg;

    use super::*;

    fn parse(args: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("weft").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn subcommands_win_over_files() {
        let args = parse(&["add", "top.a", "top.b", "-r"]);
        assert!(args.file.is_none());
        assert!(matches!(args.command, Some(Verb::Add { ref paths, recursive: true, .. }) if paths.len() == 2));
        let args = parse(&["./add"]);
        assert_eq!(args.file.as_deref(), Some(Path::new("./add")));
        assert!(matches!(plan(parse(&["sim.fst", "reload"])), Plan::Exit(2)));
    }

    #[test]
    fn window_selector_goes_anywhere() {
        for args in [&["-w", "12", "goto", "1us"][..], &["goto", "1us", "-w", "12"]] {
            let args = parse(args);
            assert_eq!(args.window.as_deref(), Some("12"));
            assert!(args.file.is_none());
            assert!(matches!(args.command, Some(Verb::Goto { .. })));
        }
    }

    #[test]
    fn launch_flags_need_a_file() {
        assert!(Args::try_parse_from(["weft", "--goto", "1us"]).is_err());
        // Those flags go to a window in another process, which `--foreground` rules out.
        assert!(Args::try_parse_from(["weft", "sim.fst", "--foreground", "--goto", "1us"]).is_err());
        assert!(parse(&["--foreground"]).foreground);
        assert!(parse(&["sim.fst", "--new", "--foreground"]).foreground);
        let args = parse(&[
            "sim.fst", "--add", "a", "--add", "b.*", "--range", "1us..2us", "--marker", "3us:fail", "--map", "fsm.txt",
        ]);
        let commands = launch_commands(&args).unwrap();
        assert_eq!(
            commands,
            [
                Command::Map {
                    path: absolute("fsm.txt".into()),
                    rows: vec![]
                },
                Command::Add {
                    paths: vec!["a".into(), "b.*".into()],
                    recursive: false,
                    all: false,
                    map: None,
                    filter: None
                },
                Command::Zoom {
                    start: TimeArg::from("1us"),
                    end: TimeArg::from("2us")
                },
                Command::Marker {
                    time: TimeArg::from("3us"),
                    name: Some("fail".into())
                },
            ]
        );
    }

    #[test]
    fn map_paths_go_absolute() {
        let args = parse(&["map", "fsm.txt", "top.**.state"]);
        let Some(Verb::Map { file, rows }) = args.command else {
            panic!("not a map command");
        };
        assert_eq!(file, Path::new("fsm.txt"));
        assert_eq!(rows, ["top.**.state"]);
        assert!(absolute(file).is_absolute());
        let args = parse(&["add", "top.state", "--map", "fsm.txt"]);
        assert!(matches!(args.command, Some(Verb::Add { map: Some(ref m), .. }) if m == Path::new("fsm.txt")));
    }

    #[test]
    fn filters_take_rows_a_radix_and_arguments() {
        let args = parse(&[
            "filter",
            "rv-disasm",
            "top.cpu.instr",
            "top.**.ir",
            "--radix",
            "bin",
            "--signals",
            "top.cpu.**.instr_q, top.dbg.ir",
            "--signals=top.x",
            "--",
            "--xlen",
            "32",
        ]);
        let Some(Verb::Filter {
            program,
            rows,
            radix,
            name,
            signals,
            args,
            ..
        }) = args.command
        else {
            panic!("not a filter command");
        };
        assert_eq!(program, "rv-disasm");
        assert_eq!(rows, ["top.cpu.instr", "top.**.ir"]);
        assert_eq!(radix, FilterRadix::Bin);
        assert_eq!(name, None);
        assert_eq!(signals, ["top.cpu.**.instr_q", " top.dbg.ir", "top.x"]);
        assert_eq!(args, ["--xlen", "32"]);
        let args = parse(&["filter", "./rv.py"]);
        assert!(
            matches!(args.command, Some(Verb::Filter { radix: FilterRadix::Hex, ref rows, .. }) if rows.is_empty())
        );
        assert!(Args::try_parse_from(["weft", "filter", "f", "--radix", "b64"]).is_err());
        assert!(Args::try_parse_from(["weft", "add", "x", "--map", "m", "--filter", "f"]).is_err());
    }

    #[test]
    fn decoders_take_inputs_settings_and_programs() {
        let args = parse(&[
            "decode",
            "uart",
            "-i",
            "line=top.uart.tx",
            "--set",
            "baud=9600",
            "-s",
            "parity=even",
            "--name",
            "con",
        ]);
        let Some(Verb::Decode {
            kind,
            name,
            inputs,
            params,
            run,
            args,
            ..
        }) = args.command
        else {
            panic!("not a decode command");
        };
        let Command::Decode { decoder } = decode_command(kind, name, inputs, params, run, args).unwrap() else {
            unreachable!()
        };
        assert_eq!(decoder.name, "con");
        assert_eq!(decoder.kind, "uart");
        assert_eq!(decoder.inputs["line"], "top.uart.tx");
        assert_eq!(decoder.params["baud"], ParamValue::Int(9600));
        assert_eq!(decoder.params["parity"], ParamValue::Str("even".into()));
        assert_eq!(decoder.program, None);

        let decode = |words: &[&str]| {
            let Some(Verb::Decode {
                kind,
                name,
                inputs,
                params,
                run,
                args,
                ..
            }) = parse(words).command
            else {
                panic!("not a decode command");
            };
            decode_command(kind, name, inputs, params, run, args)
        };
        // A project decoder goes by its name, which the server looks up.
        let Ok(Command::Decode { decoder }) = decode(&["decode", "console"]) else {
            panic!()
        };
        assert_eq!((decoder.kind.as_str(), decoder.name.as_str()), ("console", ""));
        assert!(decode(&["decode", "program"]).unwrap_err().contains("needs --run"));
        assert!(
            decode(&["decode", "spi", "--run", "x"])
                .unwrap_err()
                .contains("leave out the kind")
        );
        assert_eq!(ParamValue::parse("true"), ParamValue::Bool(true));
        assert!(Args::try_parse_from(["weft", "decode", "uart", "-i", "line"]).is_err());
        assert!(Args::try_parse_from(["weft", "decode"]).is_err());
        // --list takes nothing else.
        assert!(Args::try_parse_from(["weft", "decode", "--list"]).is_ok());
        assert!(Args::try_parse_from(["weft", "decode", "--list", "uart"]).is_err());
        let list = decoder_list();
        assert!(
            list.contains("  -s baud=       1 to 1000000000 baud, default 115200"),
            "{list}"
        );
    }

    /// An empty file the system takes for a program.
    fn program_file(path: &Path) {
        std::fs::write(path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn filter_programs_resolve_to_absolute_paths() {
        let dir = std::env::temp_dir().join(format!("weft-cli-{}-filter", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join(if cfg!(windows) { "my-filter.exe" } else { "my-filter" });
        program_file(&program);
        let abs = program.to_string_lossy().into_owned();
        let words: Vec<String> = [&*abs, "--xlen", "32", "--elf=no-such.elf", &*abs]
            .map(String::from)
            .to_vec();
        let spec = filter_command(&words).unwrap();
        assert_eq!(spec.program, program);
        // Options and paths that are not files here pass as they are.
        assert_eq!(spec.args, ["--xlen", "32", "--elf=no-such.elf", &*abs]);
        let err = |program: &str| filter_command(&[program.to_string()]).unwrap_err();
        assert!(err("weft-surely-no-such-program").contains("on PATH"));
        assert!(err(&dir.join("gone").to_string_lossy()).starts_with("no program at"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn filter_programs_keep_their_links() {
        let dir = std::env::temp_dir().join(format!("weft-cli-{}-link", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("python3.12");
        program_file(&real);
        let link = dir.join("python");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // A virtual environment's Python only works started as itself.
        let spec = filter_command(&[link.to_string_lossy().into_owned()]).unwrap();
        assert_eq!(spec.program, link);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn zoom_takes_fit_a_range_or_two_times() {
        assert_eq!(zoom(&["fit".into()]), Ok(Command::ZoomFit));
        let two = Command::Zoom {
            start: TimeArg::from("1us"),
            end: TimeArg::from("2us"),
        };
        assert_eq!(zoom(&["1us..2us".into()]), Ok(two.clone()));
        assert_eq!(zoom(&["1us".into(), "2us".into()]), Ok(two));
        assert!(zoom(&["1us".into()]).is_err());
    }

    #[test]
    fn ages_read_short() {
        assert_eq!(ago(3_000), "now");
        assert_eq!(ago(42_000), "42 s ago");
        assert_eq!(ago(5 * 60_000), "5 min ago");
        assert_eq!(ago(3 * 3_600_000), "3 h ago");
    }
}
