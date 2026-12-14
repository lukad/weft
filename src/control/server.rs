//! The listening side. One thread accepts connections and one thread per
//! connection reads its requests in order. `hello` is answered on that
//! thread, so it works while the window is busy. Every other command goes
//! to the window, and the connection waits for its reply.

use std::io::{self, BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ListenerOptions, Stream};
use serde::Deserialize;
use weft_core::control::{self, Command, Instance, Reply, Request};

use super::{ControlRequest, ControlSender};

/// What `hello` reports, kept current by the window.
pub type SharedInstance = Arc<Mutex<Instance>>;

pub fn lock(instance: &SharedInstance) -> std::sync::MutexGuard<'_, Instance> {
    instance.lock().unwrap_or_else(|e| e.into_inner())
}

/// A registered listener. Dropping it removes the registration, the
/// listening thread ends with the process.
pub struct Server {
    entry: PathBuf,
}

impl Server {
    /// Registers as `key` in `dir` and starts accepting connections.
    pub fn start(dir: &Path, key: &str, instance: SharedInstance, tx: ControlSender) -> io::Result<Server> {
        super::create_dir(dir)?;
        let entry = super::entry_path(dir, key);
        let listener = bind(&entry, key)?;
        std::thread::Builder::new()
            .name("weft-control".into())
            .spawn(move || accept(listener, instance, tx))?;
        Ok(Server { entry })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        std::fs::remove_file(&self.entry).ok();
    }
}

#[cfg(unix)]
fn bind(entry: &Path, _key: &str) -> io::Result<LocalSocketListener> {
    // A socket left behind by a crashed process that had the same pid.
    std::fs::remove_file(entry).ok();
    ListenerOptions::new()
        .name(super::socket_name(entry)?)
        .reclaim_name(false)
        .create_sync()
}

#[cfg(windows)]
fn bind(entry: &Path, key: &str) -> io::Result<LocalSocketListener> {
    // Pipe names are global, so the name carries the pid next to the key.
    // The default security of a pipe gives other users read access only,
    // which is not enough to send a command.
    let pipe = format!("weft-{}-{key}", std::process::id());
    let listener = ListenerOptions::new().name(super::pipe_name(&pipe)?).create_sync()?;
    std::fs::write(entry, &pipe)?;
    Ok(listener)
}

fn accept(listener: LocalSocketListener, instance: SharedInstance, tx: ControlSender) {
    for conn in listener.incoming() {
        if tx.is_closed() {
            return;
        }
        match conn {
            Ok(stream) => {
                let instance = instance.clone();
                let tx = tx.clone();
                let spawned = std::thread::Builder::new()
                    .name("weft-control-connection".into())
                    .spawn(move || serve(stream, &instance, &tx));
                if let Err(e) = spawned {
                    log::warn!("remote control: {e}");
                }
            }
            Err(e) => {
                log::warn!("remote control could not accept a connection: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn serve(stream: Stream, instance: &SharedInstance, tx: &ControlSender) {
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.trim().is_empty() {
            continue;
        }
        let reply = match control::decode::<Request>(&line) {
            Ok(request) => answer(request.command, instance, tx).with_id(request.id),
            Err(e) => Reply::error(e).with_id(id_of(&line)),
        };
        let mut out = &stream;
        if out.write_all(control::encode(&reply).as_bytes()).is_err() || out.flush().is_err() {
            return;
        }
    }
}

fn answer(command: Command, instance: &SharedInstance, tx: &ControlSender) -> Reply {
    if command == Command::Hello {
        let mut reply = Reply::ok();
        reply.instance = Some(lock(instance).clone());
        return reply;
    }
    let (request, rx) = ControlRequest::new(command);
    if tx.unbounded_send(request).is_err() {
        return Reply::error("Weft is closing");
    }
    futures::executor::block_on(rx).unwrap_or_else(|_| Reply::error("Weft dropped the command"))
}

/// The id of a request that did not parse, so its error reply carries it.
fn id_of(line: &str) -> Option<u64> {
    #[derive(Deserialize)]
    struct Id {
        id: Option<u64>,
    }
    serde_json::from_str::<Id>(line).ok().and_then(|i| i.id)
}

#[cfg(test)]
pub(crate) mod tests {
    use futures::StreamExt as _;
    use weft_core::control::PROTOCOL;

    use super::*;
    use crate::control::{channel, entry_path, socket_name};

    pub fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("weft-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir
    }

    pub fn instance(pid: u32) -> SharedInstance {
        Arc::new(Mutex::new(Instance {
            pid,
            window: 0,
            version: "test".into(),
            protocol: PROTOCOL,
            file: None,
            loading: false,
            last_active: 0,
        }))
    }

    fn exchange(stream: &Stream, line: &str) -> Reply {
        let mut out = stream;
        out.write_all(line.as_bytes()).unwrap();
        out.write_all(b"\n").unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        control::decode(&reply).unwrap()
    }

    #[test]
    fn requests_reach_the_window_and_replies_come_back() {
        let dir = test_dir("server");
        let (tx, mut rx) = channel();
        let server = Server::start(&dir, "one", instance(42), tx).unwrap();
        // Stands in for the window.
        std::thread::spawn(move || {
            while let Some(request) = futures::executor::block_on(rx.next()) {
                let reply = match request.command {
                    Command::Reload => Reply::ok(),
                    _ => Reply::error("not here"),
                };
                request.answer(reply);
            }
        });

        let entry = entry_path(&dir, "one");
        let stream = Stream::connect(socket_name(&entry).unwrap()).unwrap();
        let hello = exchange(&stream, r#"{"id":1,"cmd":"hello"}"#);
        assert_eq!(hello.id, Some(1));
        assert_eq!(hello.instance.unwrap().pid, 42);
        assert_eq!(
            exchange(&stream, r#"{"id":2,"cmd":"reload"}"#),
            Reply::ok().with_id(Some(2))
        );
        assert_eq!(exchange(&stream, r#"{"cmd":"zoom_fit"}"#), Reply::error("not here"));
        let bad = exchange(&stream, r#"{"id":4,"cmd":"explode"}"#);
        assert_eq!(bad.id, Some(4));
        assert!(!bad.ok);

        drop(server);
        assert!(!entry.exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
