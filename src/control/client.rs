//! The sending side: finds the running windows, picks one and talks to it.

use std::io::{self, BufRead as _, BufReader, Read, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use interprocess::local_socket::Stream;
use interprocess::local_socket::prelude::*;
use weft_core::control::{self, Command, Instance, Reply, Request};

use super::{entries, is_stale, socket_name};

/// How long a window may take to say hello, so a hung one does not block.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a command may take, loading a large file included.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);

pub struct Connection {
    stream: Arc<Stream>,
    reader: BufReader<Shared>,
    next_id: u64,
}

/// Reads from a stream that is also written to.
struct Shared(Arc<Stream>);

impl Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl Connection {
    pub fn open(entry: &Path) -> io::Result<Self> {
        let stream = Arc::new(Stream::connect(socket_name(entry)?)?);
        Ok(Self {
            reader: BufReader::new(Shared(stream.clone())),
            stream,
            next_id: 1,
        })
    }

    pub fn send(&mut self, command: Command) -> io::Result<Reply> {
        let timeout = if command == Command::Hello {
            HELLO_TIMEOUT
        } else {
            COMMAND_TIMEOUT
        };
        // Named pipes on Windows have no timeouts. There a window that stops
        // answering keeps the command waiting.
        match self.stream.set_recv_timeout(Some(timeout)) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {}
            other => other?,
        }
        let id = self.next_id;
        self.next_id += 1;
        let request = Request { id: Some(id), command };
        let mut out = &*self.stream;
        out.write_all(control::encode(&request).as_bytes())?;
        out.flush()?;
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Weft closed the connection",
            ));
        }
        let reply: Reply = control::decode(&line).map_err(io::Error::other)?;
        if reply.id != Some(id) {
            return Err(io::Error::other("Weft answered a different request"));
        }
        Ok(reply)
    }
}

/// A running window that answered `hello`.
pub struct Found {
    pub instance: Instance,
    pub connection: Connection,
}

/// Says hello to every registered window. Entries nobody answers for any
/// more are left over from a crash and get deleted.
pub fn discover(dir: &Path) -> Vec<Found> {
    let mut found = Vec::new();
    for entry in entries(dir) {
        let mut connection = match Connection::open(&entry) {
            Ok(c) => c,
            Err(e) => {
                if is_stale(&e) {
                    std::fs::remove_file(&entry).ok();
                } else {
                    log::warn!("{}: {e}", entry.display());
                }
                continue;
            }
        };
        match connection.send(Command::Hello) {
            Ok(Reply {
                instance: Some(instance),
                ..
            }) => found.push(Found { instance, connection }),
            Ok(_) => log::warn!("{}: no answer to hello", entry.display()),
            Err(e) => log::warn!("{}: {e}", entry.display()),
        }
    }
    found
}

/// How `-w` names a window.
#[derive(Clone, Debug, PartialEq)]
pub enum Selector {
    /// The window used last in a process.
    Pid(u32),
    /// One window of a process, as `weft list` names it: `PID-N`.
    Window { pid: u32, number: u32 },
    /// A file a window shows: matched by full path, or by file name alone
    /// when that is all that was given.
    File { path: PathBuf, name_only: bool },
}

impl Selector {
    pub fn parse(s: &str) -> Self {
        if let Ok(pid) = s.parse() {
            return Selector::Pid(pid);
        }
        if let Some((pid, number)) = s.split_once('-')
            && let (Ok(pid), Ok(number)) = (pid.parse(), number.parse())
        {
            return Selector::Window { pid, number };
        }
        let given = Path::new(s);
        let name_only = given.components().count() == 1;
        Selector::File {
            path: normalize(given),
            name_only,
        }
    }

    /// What to say when no window fits.
    fn no_match(&self) -> String {
        match self {
            Selector::Pid(pid) => format!("no Weft window has process id {pid}"),
            Selector::Window { pid, number } => format!("no Weft window is {pid}-{number}"),
            Selector::File { .. } => format!("no Weft window shows {}", self.describe()),
        }
    }

    fn describe(&self) -> String {
        match self {
            Selector::Pid(pid) => format!("process {pid}"),
            Selector::Window { pid, number } => format!("window {pid}-{number}"),
            Selector::File { path, name_only: true } => file_name(path),
            Selector::File { path, .. } => path.display().to_string(),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum PickError {
    NoneRunning,
    NoMatch(String),
    /// What was asked for, and the windows that fit, by name and file.
    Ambiguous(String, Vec<(String, Option<PathBuf>)>),
}

impl std::fmt::Display for PickError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PickError::NoneRunning => write!(f, "no Weft window is running"),
            PickError::NoMatch(message) => write!(f, "{message}"),
            PickError::Ambiguous(what, candidates) => {
                write!(f, "{what} is open in several windows, choose one with -w:")?;
                for (name, file) in candidates {
                    let file = file.as_ref().map_or("(no file)".into(), |p| p.display().to_string());
                    write!(f, "\n  {name:<10} {file}")?;
                }
                Ok(())
            }
        }
    }
}

/// Which window a command goes to: the one `-w` names, else the one that
/// already shows the file being opened, else the one used last.
pub fn pick(instances: &[Instance], selector: Option<&Selector>, opening: Option<&Path>) -> Result<usize, PickError> {
    if instances.is_empty() {
        return Err(PickError::NoneRunning);
    }
    if let Some(selector) = selector {
        let matches: Vec<usize> = match selector {
            // A process's windows are one choice: the one used last.
            Selector::Pid(pid) => last_used(instances, (0..instances.len()).filter(|&i| instances[i].pid == *pid))
                .into_iter()
                .collect(),
            Selector::Window { pid, number } => (0..instances.len())
                .filter(|&i| instances[i].pid == *pid && instances[i].window == *number)
                .collect(),
            Selector::File { path, name_only } => {
                let exact = showing(instances, path);
                if exact.is_empty() && *name_only {
                    let name = path.file_name();
                    (0..instances.len())
                        .filter(|&i| instances[i].file.as_ref().is_some_and(|f| f.file_name() == name))
                        .collect()
                } else {
                    exact
                }
            }
        };
        return match matches[..] {
            [] => Err(PickError::NoMatch(selector.no_match())),
            [i] => Ok(i),
            _ => Err(PickError::Ambiguous(
                selector.describe(),
                matches
                    .iter()
                    .map(|&i| (instances[i].name(), instances[i].file.clone()))
                    .collect(),
            )),
        };
    }
    if let Some(path) = opening
        && let Some(&i) = showing(instances, path).first()
    {
        return Ok(i);
    }
    Ok(last_used(instances, 0..instances.len()).unwrap_or(0))
}

/// The window among `candidates` that was used last.
fn last_used(instances: &[Instance], candidates: impl Iterator<Item = usize>) -> Option<usize> {
    candidates.max_by_key(|&i| (instances[i].last_active, instances[i].pid, instances[i].window))
}

fn showing(instances: &[Instance], path: &Path) -> Vec<usize> {
    (0..instances.len())
        .filter(|&i| instances[i].file.as_deref() == Some(path))
        .collect()
}

/// The form windows report their files in, so paths compare equal.
pub fn normalize(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    dunce::canonicalize(&absolute).unwrap_or(absolute)
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use weft_core::control::PROTOCOL;

    use super::*;
    use crate::control::server::Server;
    use crate::control::server::tests::{instance, test_dir};
    use crate::control::{ControlRequest, channel};

    fn window(pid: u32, file: Option<&str>, last_active: u64) -> Instance {
        Instance {
            pid,
            window: 0,
            version: "test".into(),
            protocol: PROTOCOL,
            file: file.map(PathBuf::from),
            loading: false,
            last_active,
        }
    }

    fn windows() -> Vec<Instance> {
        vec![
            window(10, Some("/a/bus.fst"), 300),
            window(11, Some("/b/bus.fst"), 100),
            window(12, Some("/a/cpu.vcd"), 200),
            window(13, None, 50),
        ]
    }

    fn file(path: &str, name_only: bool) -> Selector {
        Selector::File {
            path: path.into(),
            name_only,
        }
    }

    #[test]
    fn plain_commands_go_to_the_window_used_last() {
        assert_eq!(pick(&windows(), None, None), Ok(0));
        assert_eq!(pick(&[], None, None), Err(PickError::NoneRunning));
    }

    #[test]
    fn opening_prefers_the_window_that_shows_the_file() {
        assert_eq!(pick(&windows(), None, Some(Path::new("/a/cpu.vcd"))), Ok(2));
        assert_eq!(pick(&windows(), None, Some(Path::new("/c/new.vcd"))), Ok(0));
    }

    #[test]
    fn selectors_name_a_pid_or_a_file() {
        let w = windows();
        assert_eq!(pick(&w, Some(&Selector::Pid(13)), None), Ok(3));
        assert!(matches!(
            pick(&w, Some(&Selector::Pid(99)), None),
            Err(PickError::NoMatch(_))
        ));
        assert_eq!(pick(&w, Some(&file("/b/bus.fst", false)), None), Ok(1));
        assert_eq!(pick(&w, Some(&file("/here/cpu.vcd", true)), None), Ok(2));
        // A full path must match in full.
        assert!(matches!(
            pick(&w, Some(&file("/c/cpu.vcd", false)), None),
            Err(PickError::NoMatch(_))
        ));
        let Err(PickError::Ambiguous(_, candidates)) = pick(&w, Some(&file("/here/bus.fst", true)), None) else {
            panic!("bus.fst is in two windows");
        };
        assert_eq!(
            candidates.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
            ["10", "11"]
        );
        // The selector wins over the file being opened.
        assert_eq!(pick(&w, Some(&Selector::Pid(11)), Some(Path::new("/a/cpu.vcd"))), Ok(1));
    }

    #[test]
    fn selectors_parse() {
        assert_eq!(Selector::parse("4211"), Selector::Pid(4211));
        assert!(matches!(
            Selector::parse("bus.fst"),
            Selector::File { name_only: true, .. }
        ));
        assert!(matches!(
            Selector::parse("x/bus.fst"),
            Selector::File { name_only: false, .. }
        ));
        assert_eq!(Selector::parse("4211-2"), Selector::Window { pid: 4211, number: 2 });
        // Not a window name, so a file.
        assert!(matches!(Selector::parse("4211-x"), Selector::File { .. }));
    }

    #[test]
    fn windows_of_one_process_are_told_apart() {
        let numbered = |number, file, last_active| Instance {
            window: number,
            ..window(20, file, last_active)
        };
        let w = vec![
            numbered(1, Some("/a/bus.fst"), 100),
            numbered(2, Some("/a/cpu.vcd"), 300),
            numbered(3, None, 200),
        ];
        assert_eq!(w[1].name(), "20-2");
        assert_eq!(window(20, None, 0).name(), "20");
        assert_eq!(pick(&w, Some(&Selector::Window { pid: 20, number: 3 }), None), Ok(2));
        assert!(matches!(
            pick(&w, Some(&Selector::Window { pid: 20, number: 4 }), None),
            Err(PickError::NoMatch(_))
        ));
        // The process id alone is its window used last.
        assert_eq!(pick(&w, Some(&Selector::Pid(20)), None), Ok(1));
    }

    #[test]
    fn discovery_finds_live_windows_and_drops_stale_entries() {
        let dir = test_dir("client");
        let (tx, mut rx) = channel();
        let _server = Server::start(&dir, "live", instance(7), tx).unwrap();
        std::thread::spawn(move || {
            use futures::StreamExt as _;
            while let Some(request) = futures::executor::block_on(rx.next()) {
                let ok = matches!(request.command, Command::ZoomFit);
                ControlRequest::answer(request, if ok { Reply::ok() } else { Reply::error("no") });
            }
        });
        // Left behind by a crash: nothing listens there.
        let stale = crate::control::entry_path(&dir, "gone");
        #[cfg(unix)]
        drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
        #[cfg(windows)]
        std::fs::write(&stale, "weft-test-gone").unwrap();

        let mut found = discover(&dir);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].instance.pid, 7);
        assert!(!stale.exists());
        let reply = found[0].connection.send(Command::ZoomFit).unwrap();
        assert!(reply.ok);
        assert!(!found[0].connection.send(Command::Reload).unwrap().ok);
        std::fs::remove_dir_all(&dir).ok();
    }
}
