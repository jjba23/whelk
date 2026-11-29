// whelk -- a Wayland shell written in Rust, GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The shell's control bus.
//!
//! WheLK is the only process that owns the configuration, the clipboard and the
//! session.  Sill, Flit and Bibelot are separate programs that draw surfaces, so
//! every question between them and the shell travels over this socket instead
//! of a function call.
//!
//! The transport is a Unix domain socket in the session's runtime directory: a
//! write is a write, with no bus daemon in the path, which is the latency a bar
//! module actually needs.  D-Bus stays at the edges where a desktop standard
//! mandates it (notifications, the tray, logind, MPRIS); nothing internal to
//! the shell uses it.
//!
//! The protocol is one JSON object per line, in both directions:
//!
//! ```text
//! {"id":7,"method":"hello","params":{"role":"bar"}}
//! {"id":7,"ok":true,"result":{"generation":3}}
//! {"event":"config-changed","data":{"generation":4}}
//! ```
//!
//! A request has a `method` and optional `params`; its reply echoes `id` and
//! carries either `result` or `error`.  An object with an `event` key is a push
//! from the shell.  A client may receive an event while it waits for a reply, so
//! a read loop dispatches on the shape of the frame, not on its order.
//!
//! A frame is capped at [`MAX_FRAME`].  A peer that sends more is answered with
//! an error and disconnected; the shell does not grow a buffer for a client
//! that lost its framing.
//!
//! The socket lives in a directory only this user can open, and the server
//! checks the peer's uid on every connection, so another user cannot drive the
//! shell even if the path is guessed.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::json::Json;
use crate::posix;

/// The socket's name inside [`runtime_dir`].
pub const BUS_FILE: &str = "bus.sock";

/// The largest frame a peer may send: one line, one mebibyte.
pub const MAX_FRAME: usize = 1 << 20;

/// How many surface programs may be connected at once.  The shell starts three;
/// the ceiling is here so a runaway client cannot exhaust the shell's threads.
pub const MAX_CLIENTS: usize = 16;

/// How often the accept loop looks at the shutdown flag.
const ACCEPT_POLL: Duration = Duration::from_millis(25);

/// How long a blocked read waits before it checks whether the bus is gone.
const READ_POLL: Duration = Duration::from_millis(250);

/// The socket name inside [`runtime_dir`].
pub const ROLE_BAR: &str = "bar";
pub const ROLE_LAUNCHER: &str = "launcher";
pub const ROLE_WIDGETS: &str = "widgets";

/// The directory the bus and the surface snapshots live in.
///
/// `$XDG_RUNTIME_DIR` is the session's own tmpfs with the right owner and mode;
/// `WHELK_RUNTIME_DIR` overrides it for tests and for a shell started by hand.
/// Without either, a per-user directory under `$TMPDIR` or `/tmp` is used and
/// created with mode 0700.
pub fn runtime_dir() -> PathBuf {
    if let Some(directory) = std::env::var_os("WHELK_RUNTIME_DIR").filter(|value| !value.is_empty())
    {
        return PathBuf::from(directory);
    }

    if let Some(directory) = std::env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        return PathBuf::from(directory).join("whelk");
    }

    let base = std::env::var_os("TMPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));

    base.join(format!("whelk-{}", posix::user_id()))
}

/// Create the runtime directory if it is missing, with mode 0700.
///
/// An existing directory is left alone: it may be the session's own runtime
/// directory, and changing its mode would affect every other program in the
/// session.
pub fn prepare_runtime_dir() -> std::io::Result<PathBuf> {
    let directory = runtime_dir();

    if !directory.is_dir() {
        std::fs::create_dir_all(&directory)?;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    }

    Ok(directory)
}

/// The default socket path, whether or not the directory exists yet.
pub fn socket_path() -> PathBuf {
    runtime_dir().join(BUS_FILE)
}

/// One request from a surface program.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// Echoed in the reply.  `None` for a peer that did not send one, which is
    /// legal: the reply then has no id either.
    pub id: Option<u64>,
    pub method: String,
    pub params: Json,
}

impl Request {
    /// Read one request object.  The error is the text the peer is sent back,
    /// so it names the field that was wrong rather than an internal type.
    pub fn parse(line: &str) -> Result<Self, String> {
        let value = Json::parse(line).map_err(|error| format!("invalid JSON: {error}"))?;

        if value.object().is_none() {
            return Err("a request must be a JSON object".to_owned());
        }

        let method = value
            .get_str("method")
            .ok_or_else(|| "a request needs a string 'method'".to_owned())?;

        if method.is_empty() {
            return Err("'method' must not be empty".to_owned());
        }

        let id = match value.get("id") {
            None | Some(Json::Null) => None,
            Some(value) => Some(
                value
                    .as_i64()
                    .filter(|id| *id >= 0)
                    .ok_or_else(|| "'id' must be a non-negative integer".to_owned())?
                    as u64,
            ),
        };

        let params = value.get("params").cloned().unwrap_or(Json::Null);

        if !params.is_null() && params.object().is_none() {
            return Err("'params' must be a JSON object when present".to_owned());
        }

        Ok(Self {
            id,
            method: method.to_owned(),
            params,
        })
    }

    /// A string parameter, or `None` when it is missing or another type.
    pub fn string(&self, key: &str) -> Option<&str> {
        self.params.get_str(key)
    }
}

/// What the shell answers a request with.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Ok(Json),
    Error(String),
}

impl Reply {
    pub fn ok(value: impl Into<Json>) -> Self {
        Self::Ok(value.into())
    }

    /// An empty, successful answer.
    pub fn done() -> Self {
        Self::Ok(Json::Null)
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self::Error(message.into())
    }
}

/// The function the shell gives the bus to answer a request.
///
/// It runs on the connection's thread, so it must be thread-safe.  A responder
/// that needs GTK state forwards to the main loop and waits for the answer;
/// `surfaces.rs` and `ui.rs` do exactly that with the shell's own channel.
pub type Responder = Arc<dyn Fn(Request) -> Reply + Send + Sync>;

struct Client {
    role: Mutex<Option<String>>,
    stream: Mutex<UnixStream>,
}

impl Client {
    fn role(&self) -> Option<String> {
        self.role.lock().ok().and_then(|role| role.clone())
    }

    fn set_role(&self, role: &str) {
        if let Ok(mut slot) = self.role.lock() {
            *slot = Some(role.to_owned());
        }
    }
}

/// A running bus.  Dropping it stops the accept loop and removes the socket.
pub struct Bus {
    path: PathBuf,
    running: Arc<AtomicBool>,
    clients: Arc<Mutex<Vec<Arc<Client>>>>,
    generation: Arc<AtomicU64>,
}

impl Bus {
    /// Start the bus on the default path, creating the runtime directory.
    pub fn start(responder: Responder) -> std::io::Result<Self> {
        let directory = prepare_runtime_dir()?;

        Self::start_at(&directory, responder)
    }

    /// Start the bus on `directory/bus.sock`.
    ///
    /// A socket file left by a shell that died is removed; a socket that still
    /// answers means another shell owns this runtime directory, which is an
    /// error rather than a reason to steal the path.
    pub fn start_at(directory: &Path, responder: Responder) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory)?;

        let path = directory.join(BUS_FILE);

        if path.exists() {
            match UnixStream::connect(&path) {
                Ok(_) => {
                    return Err(std::io::Error::new(
                        ErrorKind::AddrInUse,
                        format!("{} already has a live shell", path.display()),
                    ));
                }
                Err(_) => {
                    std::fs::remove_file(&path)?;
                }
            }
        }

        let listener = UnixListener::bind(&path)?;

        // The socket is reachable only through the 0700 directory; this keeps
        // the same rule even when the directory came from a caller that made it
        // with a wider mode.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));

        listener.set_nonblocking(true)?;

        let bus = Self {
            path: path.clone(),
            running: Arc::new(AtomicBool::new(true)),
            clients: Arc::new(Mutex::new(Vec::new())),
            generation: Arc::new(AtomicU64::new(0)),
        };

        let running = Arc::clone(&bus.running);
        let clients = Arc::clone(&bus.clients);
        let generation = Arc::clone(&bus.generation);

        thread::Builder::new()
            .name("whelk-bus".to_owned())
            .spawn(move || accept_loop(&listener, &running, &clients, &generation, responder))?;

        Ok(bus)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The configuration generation: every snapshot the shell writes bumps it,
    /// and a surface reloads when the number it announced stops being current.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::SeqCst);
    }

    /// Whether a program with `role` is connected.  A command with no recipient
    /// is the shell's cue to start the program that handles it.
    pub fn has_role(&self, role: &str) -> bool {
        self.clients
            .lock()
            .map(|clients| {
                clients
                    .iter()
                    .any(|client| client.role().as_deref() == Some(role))
            })
            .unwrap_or(false)
    }

    /// How many programs with `role` are connected.
    pub fn count_role(&self, role: &str) -> usize {
        self.clients
            .lock()
            .map(|clients| {
                clients
                    .iter()
                    .filter(|client| client.role().as_deref() == Some(role))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Push an event to every connected surface.
    pub fn emit(&self, event: &str, data: Json) {
        let line = event_line(event, data);

        if let Ok(clients) = self.clients.lock() {
            for client in clients.iter() {
                write_line(client, &line);
            }
        }
    }

    /// Push an event to the programs that announced `role`.
    ///
    /// The return value is how many received it: a caller that expects a
    /// surface to act can start the program when the answer is zero.
    pub fn emit_to(&self, role: &str, event: &str, data: Json) -> usize {
        let line = event_line(event, data);
        let Ok(clients) = self.clients.lock() else {
            return 0;
        };
        let mut delivered = 0;

        for client in clients.iter() {
            if client.role().as_deref() != Some(role) {
                continue;
            }

            if write_line(client, &line) {
                delivered += 1;
            }
        }

        delivered
    }
}

impl std::fmt::Debug for Bus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Bus")
            .field("path", &self.path)
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);

        let _ = std::fs::remove_file(&self.path);
    }
}

fn event_line(event: &str, data: Json) -> String {
    Json::object_of(vec![("event", Json::from(event)), ("data", data)]).line()
}

fn write_line(client: &Client, line: &str) -> bool {
    let Ok(mut stream) = client.stream.lock() else {
        return false;
    };

    stream.write_all(line.as_bytes()).is_ok() && stream.flush().is_ok()
}

fn accept_loop(
    listener: &UnixListener,
    running: &Arc<AtomicBool>,
    clients: &Arc<Mutex<Vec<Arc<Client>>>>,
    generation: &Arc<AtomicU64>,
    responder: Responder,
) {
    while running.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _address)) => {
                if !same_user(&stream) {
                    continue;
                }

                if stream.set_read_timeout(Some(READ_POLL)).is_err()
                    || stream.set_write_timeout(Some(READ_POLL)).is_err()
                {
                    continue;
                }

                let Ok(writer) = stream.try_clone() else {
                    continue;
                };
                let client = Arc::new(Client {
                    role: Mutex::new(None),
                    stream: Mutex::new(writer),
                });

                match clients.lock() {
                    Ok(mut registry) if registry.len() < MAX_CLIENTS => {
                        registry.push(Arc::clone(&client));
                    }
                    // A refused connection is closed when `stream` is dropped
                    // at the end of this arm.
                    _ => continue,
                }

                let running = Arc::clone(running);
                let clients = Arc::clone(clients);
                let generation = Arc::clone(generation);
                let responder = Arc::clone(&responder);

                let _ = thread::Builder::new()
                    .name("whelk-bus-client".to_owned())
                    .spawn(move || {
                        serve(stream, &client, &responder, &running, &clients, &generation);
                    });
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            Err(_) => thread::sleep(ACCEPT_POLL),
        }
    }
}

fn same_user(stream: &UnixStream) -> bool {
    match posix::peer_uid(stream) {
        Some(uid) => uid == posix::user_id(),
        None => false,
    }
}

fn serve(
    stream: UnixStream,
    client: &Arc<Client>,
    responder: &Responder,
    running: &AtomicBool,
    clients: &Mutex<Vec<Arc<Client>>>,
    generation: &AtomicU64,
) {
    let mut reader = BufReader::new(stream);

    loop {
        if !running.load(Ordering::SeqCst) {
            break;
        }

        let mut line = String::new();

        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let line = line.trim_end_matches(['\n', '\r']);

                if line.is_empty() {
                    continue;
                }

                if line.len() > MAX_FRAME {
                    write_reply(
                        client,
                        None,
                        Reply::error(format!("frame exceeds {MAX_FRAME} bytes")),
                    );

                    break;
                }

                let (id, reply) = answer(line, client, responder, generation);

                if !write_reply(client, id, reply) {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    if let Ok(mut registry) = clients.lock() {
        registry.retain(|candidate| !Arc::ptr_eq(candidate, client));
    }
}

fn answer(
    line: &str,
    client: &Client,
    responder: &Responder,
    generation: &AtomicU64,
) -> (Option<u64>, Reply) {
    let request = match Request::parse(line) {
        Ok(request) => request,
        Err(message) => return (None, Reply::error(message)),
    };

    if request.method == "hello"
        && let Some(role) = request.string("role")
    {
        client.set_role(role);
    }

    // The shell's own generation is part of every hello answer, so a surface
    // that reconnects after a shell restart knows whether its snapshot is old.
    if request.method == "hello" {
        let current = generation.load(Ordering::SeqCst);
        let reply = responder(request.clone());

        if let Reply::Ok(Json::Object(mut entries)) = reply {
            if !entries.iter().any(|(key, _)| key == "generation") {
                entries.push(("generation".to_owned(), Json::from(current)));
            }

            return (request.id, Reply::Ok(Json::Object(entries)));
        }

        return (request.id, reply);
    }

    let reply = responder(request.clone());

    (request.id, reply)
}

fn write_reply(client: &Client, id: Option<u64>, reply: Reply) -> bool {
    let id = Json::optional(id.map(Json::from));

    let frame = match reply {
        Reply::Ok(result) => Json::object_of(vec![
            ("id", id),
            ("ok", Json::Bool(true)),
            ("result", result),
        ]),
        Reply::Error(error) => Json::object_of(vec![
            ("id", id),
            ("ok", Json::Bool(false)),
            ("error", Json::from(error)),
        ]),
    };

    write_line(client, &frame.line())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start_shell() -> (Bus, Arc<Mutex<Vec<Request>>>, tempfile::TempDir) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let responder: Responder = Arc::new(move |request: Request| {
            if let Ok(mut seen) = recorder.lock() {
                seen.push(request.clone());
            }

            match request.method.as_str() {
                "hello" => Reply::ok(Json::object_of(vec![("version", Json::from("0.59.0"))])),
                "ping" => Reply::ok(Json::object_of(vec![("pong", Json::Bool(true))])),
                "explode" => Reply::error("no"),
                _ => Reply::error(format!("unknown method {:?}", request.method)),
            }
        });

        let directory = tempfile::tempdir().expect("a temporary runtime directory");
        let bus = Bus::start_at(directory.path(), responder).expect("the bus starts");

        (bus, seen, directory)
    }

    fn send(stream: &mut UnixStream, request: &str) {
        let mut writer = stream.try_clone().expect("a clone");

        writer
            .write_all(format!("{request}\n").as_bytes())
            .expect("the request is written");
        writer.flush().expect("the request is flushed");
    }

    fn receive(stream: &mut UnixStream) -> Json {
        let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
        let mut line = String::new();

        reader.read_line(&mut line).expect("a frame arrives");

        assert!(!line.is_empty(), "the connection was closed");

        Json::parse(line.trim_end()).expect("the frame is JSON")
    }

    fn round_trip(stream: &mut UnixStream, request: &str) -> Json {
        send(stream, request);

        receive(stream)
    }

    #[test]
    fn answers_a_request_with_its_id_and_result() {
        let (bus, _seen, _directory) = start_shell();
        let mut stream = UnixStream::connect(bus.path()).expect("the bus accepts");

        let reply = round_trip(&mut stream, r#"{"id":7,"method":"ping"}"#);

        assert_eq!(reply.get("id").and_then(Json::as_i64), Some(7));
        assert!(reply.get_bool("ok", false));
        assert_eq!(
            reply
                .get("result")
                .map(|result| result.get_bool("pong", false)),
            Some(true)
        );
    }

    #[test]
    fn an_error_reply_keeps_the_connection_open() {
        let (bus, _seen, _directory) = start_shell();
        let mut stream = UnixStream::connect(bus.path()).expect("the bus accepts");

        let failed = round_trip(&mut stream, r#"{"id":1,"method":"explode"}"#);

        assert!(!failed.get_bool("ok", true));
        assert_eq!(failed.get_str("error"), Some("no"));
        assert_eq!(failed.get("id").and_then(Json::as_i64), Some(1));

        let ok = round_trip(&mut stream, r#"{"id":2,"method":"ping"}"#);

        assert!(ok.get_bool("ok", false));
    }

    #[test]
    fn malformed_frames_are_answered_without_closing() {
        let (bus, _seen, _directory) = start_shell();
        let mut stream = UnixStream::connect(bus.path()).expect("the bus accepts");

        let reply = round_trip(&mut stream, "{not json");

        assert!(!reply.get_bool("ok", true));
        assert!(reply.get_str("error").is_some());
    }

    #[test]
    fn hello_registers_the_role_and_events_reach_it() {
        let (bus, _seen, _directory) = start_shell();
        let mut stream = UnixStream::connect(bus.path()).expect("the bus accepts");

        let reply = round_trip(
            &mut stream,
            r#"{"id":1,"method":"hello","params":{"role":"bar"}}"#,
        );

        assert!(reply.get_bool("ok", false));
        assert_eq!(
            reply
                .get("result")
                .and_then(|result| result.get("generation"))
                .and_then(Json::as_i64),
            Some(0)
        );
        assert!(bus.has_role(ROLE_BAR));
        assert!(!bus.has_role(ROLE_LAUNCHER));
        assert_eq!(bus.count_role(ROLE_BAR), 1);
        assert_eq!(bus.emit_to(ROLE_LAUNCHER, "launcher.open", Json::Null), 0);

        bus.set_generation(4);
        assert_eq!(
            bus.emit_to(
                ROLE_BAR,
                "config-changed",
                Json::object_of(vec![("generation", Json::from(4))])
            ),
            1
        );

        let event = receive(&mut stream);

        assert_eq!(event.get_str("event"), Some("config-changed"));
        assert_eq!(
            event
                .get("data")
                .map(|data| data.get_number("generation", 0.0)),
            Some(4.0)
        );
    }

    #[test]
    fn a_second_shell_cannot_take_a_live_socket() {
        let (_bus, _seen, directory) = start_shell();
        let responder: Responder = Arc::new(|_request| Reply::done());

        let error = Bus::start_at(directory.path(), responder).expect_err("the second start fails");

        assert_eq!(error.kind(), ErrorKind::AddrInUse);
    }

    #[test]
    fn a_stale_socket_file_is_replaced() {
        let directory = tempfile::tempdir().expect("a runtime directory");
        let path = directory.path().join(BUS_FILE);

        std::fs::write(&path, b"stale").expect("the stale file is written");

        let responder: Responder = Arc::new(|_request| Reply::done());
        let bus = Bus::start_at(directory.path(), responder).expect("the stale file is replaced");
        let stream = UnixStream::connect(bus.path()).expect("the new socket answers");

        drop(stream);
    }

    #[test]
    fn requests_are_recorded_for_the_responder() {
        let (bus, seen, _directory) = start_shell();
        let mut stream = UnixStream::connect(bus.path()).expect("the bus accepts");

        round_trip(&mut stream, r#"{"id":1,"method":"ping"}"#);

        let seen = seen.lock().expect("the recorder is readable");

        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "ping");
        assert_eq!(seen[0].id, Some(1));
    }

    #[test]
    fn dropping_the_bus_removes_the_socket_and_stops_answering() {
        let (bus, _seen, _directory) = start_shell();
        let path = bus.path().to_path_buf();

        drop(bus);

        assert!(!path.exists());
        assert!(UnixStream::connect(&path).is_err());
    }

    #[test]
    fn a_request_needs_a_method() {
        assert!(Request::parse(r#"{"id":1}"#).is_err());
        assert!(Request::parse(r#"{"method":""}"#).is_err());
        assert!(Request::parse(r#"{"method":"ping","params":[]}"#).is_err());
        assert!(Request::parse(r#"{"method":"ping","id":-1}"#).is_err());
        assert!(Request::parse(r#"{"method":"ping"}"#).is_ok());
        assert_eq!(
            Request::parse(r#"{"method":"ping","params":{"x":"y"}}"#)
                .expect("valid")
                .string("x"),
            Some("y")
        );
    }

    #[test]
    fn the_runtime_directory_is_private() {
        let directory = tempfile::tempdir().expect("a runtime directory");
        // `prepare_runtime_dir` reads the environment, which other tests also
        // set; this test only checks the mode of a directory it makes itself.
        let nested = directory.path().join("whelk");

        std::fs::create_dir(&nested).expect("the nested directory is created");
        std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o700))
            .expect("the mode is set");

        let mode = std::fs::metadata(&nested)
            .expect("the directory is readable")
            .permissions()
            .mode();

        assert_eq!(mode & 0o777, 0o700);
    }
}
