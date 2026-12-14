//! The command line. `weft FILE` opens the file in the running window, or
//! starts Weft when none runs. The subcommands control a running window.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use weft_core::control::{Command, Instance, PROTOCOL, Reply, RowInfo, RowKind, SignalValue, TimeValue};
use weft_core::derive::{self, DecoderSpec, ParamValue};
use weft_core::filter::find_in_path;
use weft_core::project::Project;
use weft_core::view_file;
use weft_core::{FilterRadix, FilterSpec, Radix};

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
    after_help = "When Weft is already running, FILE opens in a new window of it. A window that shows FILE \
                  already shows it again, and an empty window used last takes it. Otherwise Weft starts in the \
                  background, or in this terminal with --foreground. With flags after FILE, the command returns \
                  once they apply. Without -w, commands go to the window that shows FILE, or else to the window \
                  used last."
)]
pub struct Args {
    /// A waveform (.vcd, .fst, .ghw) or a saved view (.weft, or GTKWave's .gtkw) to open.
    pub file: Option<PathBuf>,
    /// A saved view (.weft or .gtkw) to show the waveform FILE with, in place of the
    /// waveform the view names. FILE and VIEW may come in either order.
    #[arg(value_name = "VIEW", requires = "file")]
    pub view: Option<PathBuf>,
    /// Open FILE in a new window, also when a window shows it already.
    #[arg(long, requires = "file")]
    pub new: bool,
    /// Load a value map file once FILE is open. Rows use it as its '# signals:' lines say,
    /// `weft add --map` points rows at it by hand. Repeat it for more.
    #[arg(long, value_name = "MAP", requires = "file")]
    pub map: Vec<PathBuf>,
    /// Add signals once FILE is open. Repeat it for more.
    #[arg(long, value_name = "PATH", requires = "file")]
    pub add: Vec<String>,
    /// Add the nested scopes of the scopes --add names as well, as `weft add --recursive` does.
    #[arg(long, requires = "add")]
    pub recursive: bool,
    /// Put the cursor at TIME once FILE is open.
    #[arg(long, value_name = "TIME", requires = "file")]
    pub goto: Option<String>,
    /// Show the time range START..END once FILE is open, or the whole file with fit, as `weft zoom`
    /// does.
    #[arg(long, alias = "range", value_name = "START..END|fit", requires = "file")]
    pub zoom: Option<String>,
    /// Add a marker at TIME, named when given as TIME:NAME. Repeat it for more.
    #[arg(long, value_name = "TIME[:NAME]", requires = "file")]
    pub marker: Vec<String>,
    /// Run Weft in this terminal, apart from any Weft already running, and return once it quits.
    /// From a terminal Weft otherwise starts in the background and the command returns right away.
    #[arg(long, conflicts_with_all = ["map", "add", "goto", "zoom", "marker"])]
    pub foreground: bool,
    /// Leave the focus where it is, so a build that opens or reloads FILE does not pull you out
    /// of your editor.
    #[arg(long)]
    pub no_focus: bool,
    /// The window to control: PID-N as `weft list` names it, a process id for the window of that
    /// process used last, or a file it shows.
    #[arg(short, long, global = true, env = "WEFT_WINDOW", value_name = "PID-N|PID|FILE")]
    pub window: Option<String>,
    #[command(subcommand)]
    pub command: Option<Verb>,
}

#[derive(Subcommand)]
pub enum Verb {
    /// Add signals: exact paths, scopes, globs like 'top.*.valid' and 'top.**.clk', or bits like '(0)top.bus'.
    Add {
        /// A signal path, a scope path, a glob, or (N)VECTOR for bit N of a vector, counted from the
        /// left. Quote globs and bits so the shell leaves them alone.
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
        /// Do not print how many signals were added.
        #[arg(short, long)]
        quiet: bool,
    },
    /// Print the open file's signals, one path per line.
    Signals {
        /// Signal paths, scope paths or globs. Without, every signal.
        #[arg(value_name = "PATH")]
        patterns: Vec<String>,
        /// List the signals of nested scopes as well.
        #[arg(short, long)]
        recursive: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the cursor time.
    Cursor {
        /// Print JSON, with the time in ticks.
        #[arg(long)]
        json: bool,
    },
    /// Print signal values at the cursor, or at @TIME. One signal prints its value alone, more
    /// print a path and a value per line. Without SIGNAL, every signal row's value.
    Get {
        /// Signal paths, scope paths or globs, and @TIME like @1.5us. Decoder outputs go by
        /// their row's path, like @uart.rx.
        #[arg(value_name = "SIGNAL|@TIME")]
        args: Vec<String>,
        /// Print the values in this radix instead of as their rows show them: bin, hex, oct,
        /// dec, sdec, ascii, float, time or pop.
        #[arg(long, value_parser = parse_value_radix)]
        radix: Option<Radix>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the rows of the view, groups as NAME/ with their rows indented below.
    Rows {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove signal rows by path or glob, or groups as NAME/, the way rows prints them.
    Remove {
        /// A signal path, a glob, or a group like cpu/ or core/cpu/.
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
    /// Add a marker at a time, or remove markers with --remove or --clear.
    Marker {
        /// A time with a unit (1.5us), or a tick count.
        #[arg(required_unless_present_any = ["remove", "clear"])]
        time: Option<String>,
        /// The marker's name. A marker of that name moves to TIME instead.
        name: Option<String>,
        /// Remove the markers with these names.
        #[arg(long, value_name = "NAME", num_args = 1.., conflicts_with_all = ["time", "clear"])]
        remove: Vec<String>,
        /// Remove every marker.
        #[arg(long, conflicts_with = "time")]
        clear: bool,
    },
    /// Set the baseline, or clear it with --clear.
    Baseline {
        /// A time with a unit (1.5us), or a tick count.
        #[arg(required_unless_present = "clear")]
        time: Option<String>,
        /// Clear the baseline.
        #[arg(long, conflicts_with = "time")]
        clear: bool,
    },
    /// Read the file again, keeping the view.
    Reload,
    /// Save the view as a .weft file, by default the one it was opened from or last saved to.
    Save {
        /// The file to save to. It becomes the view's file, as with Save View As.
        file: Option<PathBuf>,
    },
    /// Save a picture of the view, every row and the time range on screen.
    Export {
        /// A .png or .svg file.
        file: PathBuf,
    },
    /// Close the window.
    Close,
    /// Quit Weft.
    Quit,
    /// Apply a saved .weft view or a GTKWave .gtkw save file to the open file.
    View {
        /// The .weft or .gtkw file to apply.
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
        /// How values are written to the program: hex, bin, oct, dec or signed.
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
    /// Start Weft in this process and open `file`, shown with `view`. With
    /// `focus` it comes to the front.
    App {
        file: Option<PathBuf>,
        view: Option<PathBuf>,
        focus: bool,
    },
    /// The work was done by another Weft process.
    Exit(i32),
}

/// The exit code for wrong arguments, and for anything else that stops a
/// command before a window gets it.
const USAGE: i32 = 2;
/// The exit code when no window can take the command: none runs, -w names
/// none, the one picked speaks another protocol version, or a new Weft does
/// not start.
const NO_WINDOW: i32 = 3;

/// Why a command did not get to a window, with its exit code.
struct Failure {
    message: String,
    code: i32,
}

impl Failure {
    fn no_window(message: String) -> Self {
        Failure {
            message,
            code: NO_WINDOW,
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure { message, code: USAGE }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl From<PickError> for Failure {
    fn from(e: PickError) -> Self {
        match e {
            // Choosing between them is up to the arguments.
            PickError::Ambiguous(..) => e.to_string().into(),
            PickError::NoneRunning | PickError::NoMatch(_) => Failure::no_window(e.to_string()),
        }
    }
}

pub fn plan(args: Args) -> Plan {
    run(args).unwrap_or_else(|e| {
        eprintln!("weft: {}", e.message);
        Plan::Exit(e.code)
    })
}

fn run(args: Args) -> Result<Plan, Failure> {
    let selector = args.window.as_deref().map(Selector::parse);
    if let Some(verb) = args.command {
        if args.file.is_some() || args.view.is_some() {
            return Err("give either a file or a command, not both".into());
        }
        return run_verb(verb, selector.as_ref());
    }
    if let Some(name) = args
        .file
        .as_deref()
        .filter(|f| args.view.is_none() && looks_like_a_command(f))
    {
        return Err(format!(
            "{} is neither a command nor a file. The commands are {}.",
            name.display(),
            command_names().join(", ")
        )
        .into());
    }
    let commands = launch_commands(&args)?;
    let focus = !args.no_focus;
    let (file, view) = waveform_and_view(args.file, args.view)?;
    // Weft in this terminal, as the Weft this command starts runs, is a Weft
    // of its own and looks for no other.
    if args.foreground {
        return start(file, view, commands, args.foreground, focus).map_err(Failure::no_window);
    }
    let mut found = running();
    // An older or newer Weft would misread the commands.
    found.retain(|f| {
        let ok = f.instance.protocol == PROTOCOL;
        if !ok && selector.is_none() {
            eprintln!(
                "weft: leaving {} alone, {}",
                described(&f.instance),
                mismatch(&f.instance)
            );
        }
        ok
    });
    let instances: Vec<Instance> = found.iter().map(|f| f.instance.clone()).collect();
    let Some(file) = file else {
        // Another window of the Weft that runs.
        return match pick(&instances, selector.as_ref(), None) {
            Err(PickError::NoneRunning) if selector.is_none() => {
                start(None, None, commands, args.foreground, focus).map_err(Failure::no_window)
            }
            Err(e) => Err(e.into()),
            Ok(i) => Ok(Plan::Exit(new_window(&mut found[i].connection, focus))),
        };
    };
    match pick(&instances, selector.as_ref(), Some(&normalize(&file))) {
        Err(PickError::NoneRunning) if selector.is_none() => {
            start(Some(file), view, commands, args.foreground, focus).map_err(Failure::no_window)
        }
        Err(e) => Err(e.into()),
        Ok(i) => {
            let new_window = args.new || (selector.is_none() && takes_a_new_window(&instances[i], &file));
            let commands = with_view(view, commands);
            Ok(Plan::Exit(open(
                &mut found[i].connection,
                file,
                commands,
                focus,
                new_window,
            )))
        }
    }
}

/// Whether `file` opens in a new window rather than in `target`, the window
/// picked for it. A window busy with another file keeps that file.
fn takes_a_new_window(target: &Instance, file: &Path) -> bool {
    let shows = target.file.as_deref() == Some(normalize(file).as_path());
    (target.file.is_some() || target.loading) && !shows
}

/// Asks a running Weft for an empty window.
fn new_window(connection: &mut Connection, focus: bool) -> i32 {
    send_all(connection, vec![Command::NewWindow { background: !focus }])
}

/// A window as messages name it.
fn described(instance: &Instance) -> String {
    format!("Weft {} (process {})", instance.version, instance.pid)
}

/// Why a window of another protocol version takes no commands from here,
/// and what to do about it.
fn mismatch(instance: &Instance) -> String {
    if instance.protocol < PROTOCOL {
        "it needs a restart to take commands from this version".into()
    } else {
        format!(
            "it is newer than this weft command ({}), use the weft command of its version",
            env!("CARGO_PKG_VERSION")
        )
    }
}

/// Whether FILE is more likely a mistyped command than a file: a bare name,
/// with no folder and no extension, that names nothing here.
fn looks_like_a_command(file: &Path) -> bool {
    let mut parts = file.components();
    let bare = matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    bare && file.extension().is_none() && !file.exists()
}

/// The subcommands, as `weft --help` lists them.
fn command_names() -> Vec<String> {
    use clap::CommandFactory as _;
    Args::command()
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
        .map(|c| c.get_name().to_string())
        .collect()
}

/// FILE and VIEW, in either order, as the waveform and the view to show it
/// with, both absolute.
fn waveform_and_view(
    file: Option<PathBuf>,
    view: Option<PathBuf>,
) -> Result<(Option<PathBuf>, Option<PathBuf>), String> {
    let Some(view) = view else {
        return Ok((file.map(absolute), None));
    };
    let file = file.ok_or("VIEW needs a waveform FILE")?;
    let (file, view) = match (view_file::is_view(&file), view_file::is_view(&view)) {
        (false, true) => (file, view),
        (true, false) => (view, file),
        _ => return Err("give one waveform and one saved view (.weft or .gtkw) to show it with".into()),
    };
    Ok((Some(absolute(file)), Some(absolute(view))))
}

/// `commands` after applying `view`, if any.
fn with_view(view: Option<PathBuf>, commands: Vec<Command>) -> Vec<Command> {
    view.map(|path| Command::View { path })
        .into_iter()
        .chain(commands)
        .collect()
}

/// Starts Weft, with `file` when given. From a terminal it runs as a
/// process of its own, like other editors, so the shell gets its prompt
/// back. Commands need that as well, so the caller gets their outcome while
/// the window stays open. Otherwise, as when the Dock or a desktop launcher
/// starts Weft, or with `--foreground`, it runs in this process.
fn start(
    file: Option<PathBuf>,
    view: Option<PathBuf>,
    commands: Vec<Command>,
    foreground: bool,
    focus: bool,
) -> Result<Plan, String> {
    if commands.is_empty() && (foreground || !from_terminal()) {
        return Ok(Plan::App { file, view, focus });
    }
    // What a view leaves out is reported here, as from a Weft already
    // running, so the new one gets it through the socket.
    let views = view.is_some() || file.as_deref().is_some_and(view_file::is_view);
    let commands = with_view(view, commands);
    let dir = instance_dir().ok_or("Weft has nowhere to register its window")?;
    let exe = std::env::current_exe().map_err(|e| format!("could not find the weft program: {e}"))?;
    #[cfg(windows)]
    keep_std_handles();
    let mut child = background(&exe, file.as_deref().filter(|_| !views), focus)
        .spawn()
        .map_err(|e| format!("could not start Weft: {e}"))?;
    // Waiting reports a start that fails, and a second `weft FILE` right
    // after this one finds the new window instead of starting another.
    let mut connection = wait_until_ready(&dir, &mut child)?;
    match file {
        Some(file) if views || !commands.is_empty() => {
            Ok(Plan::Exit(open(&mut connection, file, commands, focus, false)))
        }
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

fn open(connection: &mut Connection, file: PathBuf, commands: Vec<Command>, focus: bool, new_window: bool) -> i32 {
    let open = Command::Open {
        path: file,
        background: !focus,
        new_window,
    };
    let reply = match connection.send(open) {
        Ok(reply) => reply,
        Err(e) => {
            eprintln!("weft: {e}");
            return 1;
        }
    };
    if !report(&reply) {
        return 1;
    }
    let code = i32::from(!reply.warnings.is_empty());
    // A file that opened in a new window names it, and the rest goes there.
    let mut moved;
    let connection = match reply.instance.filter(|_| !commands.is_empty()) {
        Some(window) => {
            let reached = instance_dir().map(|dir| Connection::open(&entry_path(&dir, &window.name())));
            let Some(Ok(reached)) = reached else {
                eprintln!("weft: could not reach the new window {}", window.name());
                return NO_WINDOW;
            };
            moved = reached;
            &mut moved
        }
        None => connection,
    };
    code.max(send_all(connection, commands))
}

/// Weft in a process of its own: nothing to write to, and out of the
/// shell's job control so Ctrl-C there leaves it alone.
fn background(exe: &Path, file: Option<&Path>, focus: bool) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command.arg("--foreground");
    if !focus {
        command.arg("--no-focus");
    }
    if let Some(file) = file {
        command.arg(file);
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
    // Its first window registers as PID-1.
    let entry = entry_path(dir, &format!("{}-1", child.id()));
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

fn run_verb(verb: Verb, selector: Option<&Selector>) -> Result<Plan, Failure> {
    let mut show = Show::Nothing;
    let command = match verb {
        Verb::List { json } => return Ok(list(json).map(|()| Plan::Exit(0))?),
        Verb::Add {
            paths,
            recursive,
            all,
            map,
            filter,
            quiet,
        } => {
            if !quiet {
                show = Show::Added;
            }
            Command::Add {
                paths,
                recursive,
                all,
                map: map.map(absolute),
                filter: filter.map(|p| filter_command(&[p])).transpose()?,
            }
        }
        Verb::Signals {
            patterns,
            recursive,
            json,
        } => {
            show = Show::Signals { json };
            Command::Signals { patterns, recursive }
        }
        Verb::Cursor { json } => {
            show = Show::Cursor { json };
            Command::Cursor
        }
        Verb::Get { args, radix, json } => {
            let (paths, time) = split_get_args(args)?;
            // One signal named by its path prints its value alone, so
            // `$(weft get top.state)` is the value.
            let alone = matches!(&paths[..], [one] if !one.contains(['*', '?']));
            show = Show::Values { json, alone };
            Command::Get {
                paths,
                time: time.map(Into::into),
                radix,
            }
        }
        Verb::Rows { json } => {
            show = Show::Rows { json };
            Command::Rows
        }
        Verb::Remove { paths } => Command::Remove { paths },
        Verb::Goto { time } => Command::Goto { time: time.into() },
        Verb::Zoom { range } => zoom(&range)?,
        Verb::Marker {
            time: Some(time), name, ..
        } => Command::Marker {
            time: time.into(),
            name,
        },
        Verb::Marker { remove, clear, .. } => Command::RemoveMarkers {
            names: remove,
            all: clear,
        },
        Verb::Baseline { time, .. } => Command::Baseline {
            time: time.map(Into::into),
        },
        Verb::Reload => Command::Reload,
        Verb::Save { file } => Command::Save {
            path: file.map(absolute),
        },
        Verb::Export { file } => Command::Export { path: absolute(file) },
        Verb::Close => Command::Close,
        Verb::Quit => Command::Quit,
        Verb::View { file } => Command::View { path: absolute(file) },
        Verb::Map { file, rows } => Command::Map {
            path: absolute(file),
            rows,
        },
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
            Command::Filter { filter, rows }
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
        } => decode_command(kind, name, inputs, params, run, args)?,
    };
    // A Weft with no window can open one or quit, and nothing else.
    let quit = command == Command::Quit;
    let mut found: Vec<Found> = running()
        .into_iter()
        .filter(|f| quit || !f.instance.is_windowless())
        .collect();
    let instances: Vec<Instance> = found.iter().map(|f| f.instance.clone()).collect();
    let i = pick(&instances, selector, None)?;
    let instance = &instances[i];
    if instance.protocol != PROTOCOL {
        return Err(Failure::no_window(format!(
            "{} takes no commands from here, {}",
            described(instance),
            mismatch(instance)
        )));
    }
    // Weft may close the connection before the reply arrives.
    if matches!(command, Command::Close | Command::Quit) {
        return Ok(Plan::Exit(match found[i].connection.send(command) {
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => 0,
            Err(e) => {
                eprintln!("weft: {e}");
                1
            }
            Ok(reply) => i32::from(!report(&reply)),
        }));
    }
    Ok(Plan::Exit(send_one(&mut found[i].connection, command, show)))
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
            recursive: args.recursive,
            all: false,
            map: None,
            filter: None,
        });
    }
    if let Some(range) = &args.zoom {
        out.push(zoom(std::slice::from_ref(range))?);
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
    FilterRadix::from_key(s).ok_or_else(|| format!("\"{s}\" is not hex, bin, oct, dec or signed"))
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

/// What a command prints from its reply on stdout.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Show {
    Nothing,
    Added,
    Signals {
        json: bool,
    },
    Cursor {
        json: bool,
    },
    /// With `alone`, a single value prints without its path.
    Values {
        json: bool,
        alone: bool,
    },
    Rows {
        json: bool,
    },
}

/// Sends one command and prints its answer. The exit code is 1 when it
/// failed or warned.
fn send_one(connection: &mut Connection, command: Command, show: Show) -> i32 {
    let reply = match connection.send(command) {
        Ok(reply) => reply,
        Err(e) => {
            eprintln!("weft: {e}");
            return 1;
        }
    };
    if reply.ok {
        print!("{}", output(&reply, show));
    }
    if report(&reply) && reply.warnings.is_empty() {
        0
    } else {
        1
    }
}

/// The text `show` takes from a reply that succeeded.
fn output(reply: &Reply, show: Show) -> String {
    match show {
        Show::Nothing => String::new(),
        Show::Added => match reply.count.unwrap_or(0) {
            0 => "added no signals, they are shown already\n".into(),
            1 => "added 1 signal\n".into(),
            n => format!("added {n} signals\n"),
        },
        Show::Signals { json: true } => json(&reply.signals),
        Show::Signals { json: false } => lines(reply.signals.iter().flatten().map(|s| s.path.clone())),
        Show::Cursor { json: true } => json(&reply.time),
        Show::Cursor { json: false } => lines(reply.time.iter().map(time_text)),
        Show::Values { json: true, .. } => json(&serde_json::json!({
            "time": reply.time,
            "values": reply.values,
        })),
        Show::Values { json: false, alone } => {
            let values = reply.values.as_deref().unwrap_or_default();
            let text = |v: &SignalValue| v.value.clone().unwrap_or_else(|| "-".into());
            if let ([one], true) = (values, alone) {
                return lines([text(one)]);
            }
            let width = values.iter().map(|v| v.path.chars().count()).max().unwrap_or(0);
            lines(values.iter().map(|v| format!("{:<width$}  {}", v.path, text(v))))
        }
        Show::Rows { json: true } => json(&reply.rows),
        Show::Rows { json: false } => lines(reply.rows.iter().flatten().map(row_line)),
    }
}

/// A part of a reply as pretty JSON.
fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default() + "\n"
}

fn lines(items: impl IntoIterator<Item = String>) -> String {
    items.into_iter().map(|line| line + "\n").collect()
}

/// A time as `weft goto` reads it back, without the space before its unit
/// so the shell keeps it in one word.
fn time_text(time: &TimeValue) -> String {
    time.text.replace(' ', "")
}

/// A row indented by its depth: a signal by its path, a group as `NAME/`.
fn row_line(row: &RowInfo) -> String {
    let indent = "  ".repeat(row.depth as usize);
    match (&row.kind, &row.path) {
        (RowKind::Signal, Some(path)) if row.missing => format!("{indent}{path} (missing)"),
        (RowKind::Signal, Some(path)) => format!("{indent}{path}"),
        _ => format!("{indent}{}/", row.name),
    }
}

/// Splits what `get` was given into paths and the time after an `@`. A
/// time starts with a number, which tells it from a decoder output such as
/// `@uart.rx`.
fn split_get_args(args: Vec<String>) -> Result<(Vec<String>, Option<String>), String> {
    let mut paths = Vec::new();
    let mut time = None;
    for arg in args {
        match arg.strip_prefix('@') {
            Some("") => return Err("@ needs a time after it, like @1.5us".into()),
            Some(t) if t.starts_with(|c: char| c.is_ascii_digit() || c == '.') => {
                if time.replace(t.to_string()).is_some() {
                    return Err("get reads at one time, give @TIME once".into());
                }
            }
            _ => paths.push(arg),
        }
    }
    Ok((paths, time))
}

fn parse_value_radix(s: &str) -> Result<Radix, String> {
    const RADIXES: [Radix; 9] = [
        Radix::Bin,
        Radix::Hex,
        Radix::Oct,
        Radix::Unsigned,
        Radix::Signed,
        Radix::Ascii,
        Radix::Float,
        Radix::Time,
        Radix::Popcount,
    ];
    let s = s.trim().to_ascii_lowercase();
    let long = |r: Radix| {
        serde_json::to_value(r)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
    };
    RADIXES
        .into_iter()
        .find(|&r| r.short() == s || long(r).as_deref() == Some(&s))
        .ok_or_else(|| format!("\"{s}\" is not bin, hex, oct, dec, sdec, ascii, float, time or pop"))
}

fn list(json: bool) -> Result<(), String> {
    let mut instances: Vec<Instance> = running()
        .into_iter()
        .map(|f| f.instance)
        .filter(|i| !i.is_windowless())
        .collect();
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
    println!("{:<10} {:<12} FILE", "WINDOW", "ACTIVE");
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
        println!("{:<10} {:<12} {file}", i.name(), ago(now.saturating_sub(i.last_active)));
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

    use weft_core::control::{SignalInfo, TimeArg};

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
    fn no_window_has_an_exit_code_of_its_own() {
        let code = |e: PickError| Failure::from(e).code;
        assert_eq!(code(PickError::NoneRunning), NO_WINDOW);
        assert_eq!(code(PickError::NoMatch("no window shows x.fst".into())), NO_WINDOW);
        assert_eq!(code(PickError::Ambiguous("x.fst".into(), vec![])), USAGE);
        assert_eq!(Failure::from("give either a file or a command").code, USAGE);
    }

    #[test]
    fn a_mistyped_command_is_not_opened_as_a_file() {
        assert!(looks_like_a_command(Path::new("frobnicate")));
        assert!(matches!(plan(parse(&["frobnicate"])), Plan::Exit(2)));
        for file in ["sim.fst", "./frobnicate", "out/frobnicate", "Cargo.toml", "src"] {
            assert!(!looks_like_a_command(Path::new(file)), "{file}");
        }
        assert!(command_names().iter().any(|c| c == "add"));
        assert!(!command_names().iter().any(|c| c == "help"));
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
    fn a_waveform_and_a_view_come_in_either_order() {
        let wave = Some(absolute("sim.fst".into()));
        let view = Some(absolute("old.gtkw".into()));
        for args in [&["sim.fst", "old.gtkw"][..], &["old.gtkw", "sim.fst", "--foreground"]] {
            let args = parse(args);
            assert_eq!(
                waveform_and_view(args.file, args.view).unwrap(),
                (wave.clone(), view.clone())
            );
        }
        let args = parse(&["sim.fst"]);
        assert_eq!(waveform_and_view(args.file, args.view).unwrap(), (wave, None));
        for pair in [["a.fst", "b.vcd"], ["a.weft", "b.gtkw"]] {
            let args = parse(&pair);
            assert!(waveform_and_view(args.file, args.view).is_err());
        }
        assert_eq!(
            with_view(Some("v.weft".into()), vec![Command::Reload]),
            [Command::View { path: "v.weft".into() }, Command::Reload]
        );
    }

    #[test]
    fn launch_flags_need_a_file() {
        assert!(Args::try_parse_from(["weft", "--goto", "1us"]).is_err());
        // Those flags go to a window in another process, which `--foreground` rules out.
        assert!(Args::try_parse_from(["weft", "sim.fst", "--foreground", "--goto", "1us"]).is_err());
        assert!(parse(&["--foreground"]).foreground);
        assert!(parse(&["sim.fst", "--new", "--foreground"]).foreground);
        let args = parse(&[
            "sim.fst", "--add", "a", "--add", "b.*", "--zoom", "1us..2us", "--marker", "3us:fail", "--map", "fsm.txt",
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
        // --range is the old name of --zoom, which also takes fit, as `weft zoom` does.
        let old = parse(&["sim.fst", "--range", "1us..2us"]);
        assert_eq!(old.zoom.as_deref(), Some("1us..2us"));
        let commands = launch_commands(&parse(&["sim.fst", "--zoom", "fit", "--add", "top", "--recursive"])).unwrap();
        assert!(matches!(commands[0], Command::Add { recursive: true, .. }));
        assert_eq!(commands[1], Command::ZoomFit);
        assert!(Args::try_parse_from(["weft", "sim.fst", "--recursive"]).is_err());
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
    fn read_commands_parse() {
        let Some(Verb::Get { args, radix, json }) = parse(&["get", "top.pc", "@1.5us", "--radix", "dec"]).command
        else {
            panic!("not a get command");
        };
        assert_eq!((radix, json), (Some(Radix::Unsigned), false));
        assert_eq!(
            split_get_args(args),
            Ok((vec!["top.pc".to_string()], Some("1.5us".to_string())))
        );
        assert_eq!(split_get_args(vec![]), Ok((vec![], None)));
        assert!(split_get_args(vec!["@1us".into(), "@2us".into()]).is_err());
        assert!(split_get_args(vec!["@".into()]).is_err());
        // A decoder output is a path, not a time.
        assert_eq!(
            split_get_args(vec!["@uart.rx".into(), "@.5us".into()]),
            Ok((vec!["@uart.rx".to_string()], Some(".5us".to_string())))
        );
        assert!(matches!(
            parse(&["signals", "top.cpu", "-r", "--json"]).command,
            Some(Verb::Signals { ref patterns, recursive: true, json: true }) if patterns == &["top.cpu"]
        ));
        assert!(matches!(
            parse(&["cursor", "-w", "12"]).command,
            Some(Verb::Cursor { json: false })
        ));
        assert!(matches!(
            parse(&["rows", "--json"]).command,
            Some(Verb::Rows { json: true })
        ));
        assert!(matches!(
            parse(&["add", "top.a", "-q"]).command,
            Some(Verb::Add { quiet: true, .. })
        ));
        let Some(Verb::Marker { remove, clear, .. }) = parse(&["marker", "--remove", "a", "b"]).command else {
            panic!()
        };
        assert_eq!((remove, clear), (vec!["a".to_string(), "b".to_string()], false));
        assert!(matches!(
            parse(&["marker", "--clear"]).command,
            Some(Verb::Marker {
                time: None,
                clear: true,
                ..
            })
        ));
        assert!(matches!(
            parse(&["marker", "1us", "start"]).command,
            Some(Verb::Marker {
                time: Some(_),
                name: Some(_),
                ..
            })
        ));
        assert!(matches!(
            parse(&["baseline", "--clear"]).command,
            Some(Verb::Baseline {
                time: None,
                clear: true
            })
        ));
        assert!(matches!(parse(&["save"]).command, Some(Verb::Save { file: None })));
        assert!(matches!(parse(&["quit"]).command, Some(Verb::Quit)));
        assert!(matches!(parse(&["export", "a.png"]).command, Some(Verb::Export { .. })));
        for wrong in [
            &["marker"][..],
            &["marker", "1us", "--clear"],
            &["marker", "1us", "--remove", "a"],
            &["baseline"],
        ] {
            let args = std::iter::once("weft").chain(wrong.iter().copied());
            assert!(Args::try_parse_from(args).is_err(), "{wrong:?}");
        }
        assert!(parse(&["sim.fst", "--no-focus", "--goto", "1us"]).no_focus);
        assert!(parse(&["--foreground", "--no-focus"]).no_focus);
    }

    #[test]
    fn radixes_go_by_short_or_long_name() {
        assert_eq!(parse_value_radix("hex"), Ok(Radix::Hex));
        assert_eq!(parse_value_radix("sdec"), Ok(Radix::Signed));
        assert_eq!(parse_value_radix("Signed"), Ok(Radix::Signed));
        assert_eq!(parse_value_radix("pop"), Ok(Radix::Popcount));
        assert_eq!(parse_value_radix("popcount"), Ok(Radix::Popcount));
        assert!(parse_value_radix("b64").is_err());
    }

    fn values(paths: &[(&str, Option<&str>)]) -> Reply {
        Reply {
            time: Some(TimeValue {
                ticks: 1500,
                text: "1.5 ns".into(),
            }),
            values: Some(
                paths
                    .iter()
                    .map(|(p, v)| SignalValue {
                        path: p.to_string(),
                        value: v.map(str::to_string),
                    })
                    .collect(),
            ),
            ..Reply::ok()
        }
    }

    #[test]
    fn values_print_alone_or_by_path() {
        let one = values(&[("top.state[1:0]", Some("IDLE"))]);
        assert_eq!(
            output(
                &one,
                Show::Values {
                    json: false,
                    alone: true
                }
            ),
            "IDLE\n"
        );
        assert_eq!(
            output(
                &one,
                Show::Values {
                    json: false,
                    alone: false
                }
            ),
            "top.state[1:0]  IDLE\n"
        );
        let two = values(&[("top.clk", Some("1")), ("top.cpu.pc[31:0]", None)]);
        // A scope named alone still prints its signals' paths.
        assert_eq!(
            output(
                &two,
                Show::Values {
                    json: false,
                    alone: true
                }
            ),
            "top.clk           1\ntop.cpu.pc[31:0]  -\n"
        );
        let text = output(
            &two,
            Show::Values {
                json: true,
                alone: false,
            },
        );
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["time"]["ticks"], 1500);
        assert_eq!(parsed["values"][0]["value"], "1");
        assert!(parsed["values"][1]["value"].is_null());
    }

    #[test]
    fn read_replies_print_one_item_per_line() {
        let time = Reply {
            time: Some(TimeValue {
                ticks: 1_500_000,
                text: "1.5 us".into(),
            }),
            ..Reply::ok()
        };
        // Without the space, `weft goto $(weft cursor)` reads it back.
        assert_eq!(output(&time, Show::Cursor { json: false }), "1.5us\n");
        assert_eq!(
            output(&time, Show::Cursor { json: true }),
            "{\n  \"ticks\": 1500000,\n  \"text\": \"1.5 us\"\n}\n"
        );
        let signals = Reply {
            signals: Some(vec![
                SignalInfo {
                    path: "top.clk".into(),
                    width: Some(1),
                },
                SignalInfo {
                    path: "top.temp".into(),
                    width: None,
                },
            ]),
            ..Reply::ok()
        };
        assert_eq!(output(&signals, Show::Signals { json: false }), "top.clk\ntop.temp\n");
        assert!(output(&signals, Show::Signals { json: true }).contains("\"width\": 1"));
        let row = |kind, depth, name: &str, path: Option<&str>, missing| RowInfo {
            kind,
            depth,
            name: name.into(),
            path: path.map(Into::into),
            format: None,
            shift: None,
            missing,
        };
        let rows = Reply {
            rows: Some(vec![
                row(RowKind::Signal, 0, "clk", Some("top.clk"), false),
                row(RowKind::Group, 0, "alu", None, false),
                row(RowKind::Signal, 1, "out[7:0]", Some("top.alu.out[7:0]"), false),
                row(RowKind::Signal, 1, "gone", Some("top.alu.gone"), true),
            ]),
            ..Reply::ok()
        };
        assert_eq!(
            output(&rows, Show::Rows { json: false }),
            "top.clk\nalu/\n  top.alu.out[7:0]\n  top.alu.gone (missing)\n"
        );
    }

    #[test]
    fn adds_say_how_many() {
        let added = |n| {
            output(
                &Reply {
                    count: Some(n),
                    ..Reply::ok()
                },
                Show::Added,
            )
        };
        assert_eq!(added(5), "added 5 signals\n");
        assert_eq!(added(1), "added 1 signal\n");
        assert_eq!(added(0), "added no signals, they are shown already\n");
        assert_eq!(output(&Reply::ok(), Show::Nothing), "");
    }

    #[test]
    fn a_window_busy_with_another_file_keeps_it() {
        // Windows report their files normalized. On Windows that puts the
        // current drive in front of /w.
        let window = |file: Option<&str>, loading| Instance {
            pid: 1,
            window: 1,
            version: "0.1.0".into(),
            protocol: PROTOCOL,
            file: file.map(|f| normalize(Path::new(f))),
            loading,
            last_active: 0,
        };
        let file = Path::new("/w/sim.fst");
        assert!(!takes_a_new_window(&window(None, false), file));
        assert!(!takes_a_new_window(&window(Some("/w/sim.fst"), false), file));
        assert!(takes_a_new_window(&window(Some("/w/other.fst"), false), file));
        // Loading a file it does not report yet.
        assert!(takes_a_new_window(&window(None, true), file));
    }

    #[test]
    fn protocol_mismatches_say_which_side_to_update() {
        let window = |protocol| Instance {
            pid: 1,
            window: 1,
            version: "0.1.0".into(),
            protocol,
            file: None,
            loading: false,
            last_active: 0,
        };
        assert!(mismatch(&window(PROTOCOL - 1)).contains("needs a restart"));
        assert!(mismatch(&window(PROTOCOL + 1)).contains("is newer than this weft command"));
    }

    #[test]
    fn ages_read_short() {
        assert_eq!(ago(3_000), "now");
        assert_eq!(ago(42_000), "42 s ago");
        assert_eq!(ago(5 * 60_000), "5 min ago");
        assert_eq!(ago(3 * 3_600_000), "3 h ago");
    }
}
