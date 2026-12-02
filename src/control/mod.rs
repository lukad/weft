//! Remote control: other programs drive a running Weft over a local socket
//! that only the same user can open. Every running Weft registers one entry
//! in the instance directory. The protocol itself is in
//! `weft_core::control`.

pub mod cli;
pub mod client;
pub mod server;

use std::io;
use std::path::{Path, PathBuf};

use futures::channel::{mpsc, oneshot};
use interprocess::local_socket::Name;
use weft_core::control::{Command, Reply};

/// A command for the window, with the way back to whoever sent it.
pub struct ControlRequest {
    pub command: Command,
    pub reply: oneshot::Sender<Reply>,
}

impl ControlRequest {
    pub fn new(command: Command) -> (Self, oneshot::Receiver<Reply>) {
        let (reply, rx) = oneshot::channel();
        (Self { command, reply }, rx)
    }

    /// Answers the sender. One that stopped waiting is no error.
    pub fn answer(self, reply: Reply) {
        self.reply.send(reply).ok();
    }
}

pub type ControlSender = mpsc::UnboundedSender<ControlRequest>;
pub type ControlReceiver = mpsc::UnboundedReceiver<ControlRequest>;

pub fn channel() -> (ControlSender, ControlReceiver) {
    mpsc::unbounded()
}

/// Where running instances register, one entry each.
pub fn instance_dir() -> Option<PathBuf> {
    let base = dirs::runtime_dir().or_else(dirs::cache_dir)?;
    Some(base.join("weft").join("instances"))
}

const ENTRY_EXTENSION: &str = "sock";

pub fn entry_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.{ENTRY_EXTENSION}"))
}

/// The entries in `dir`, live or stale.
pub fn entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == ENTRY_EXTENSION))
        .collect();
    out.sort();
    out
}

fn create_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The socket an entry stands for. On Unix the entry is the socket itself.
#[cfg(unix)]
pub fn socket_name(entry: &Path) -> io::Result<Name<'static>> {
    use interprocess::local_socket::{GenericFilePath, ToFsName as _};
    entry.to_path_buf().to_fs_name::<GenericFilePath>()
}

/// The socket an entry stands for. On Windows the entry is a file holding
/// the name of a named pipe.
#[cfg(windows)]
pub fn socket_name(entry: &Path) -> io::Result<Name<'static>> {
    let pipe = std::fs::read_to_string(entry)?;
    pipe_name(pipe.trim())
}

#[cfg(windows)]
fn pipe_name(pipe: &str) -> io::Result<Name<'static>> {
    use interprocess::local_socket::{GenericNamespaced, ToNsName as _};
    std::ffi::OsString::from(pipe).to_ns_name::<GenericNamespaced>()
}

/// Whether a failed connection means nobody is behind the entry any more,
/// as after a crash. Other errors may pass, so they keep the entry.
pub fn is_stale(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound)
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
