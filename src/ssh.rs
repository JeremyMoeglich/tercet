//! Works with the files of another computer, where `ssh` starts a Tercet that
//! [answers](crate::stdio). Their paths look like `ssh://host/path`. Each
//! function here stands in for one that would read files or run Git, and is
//! called by it for such a path.
mod files;
mod follow;
mod questions;

#[cfg(test)]
mod tests;

pub use files::{Gone, Withheld, ahead, converts_endings, downloading, link, source, sources};
pub use follow::{News, Watch, follow, mark, tree, watch};
pub use questions::*;

use crate::{
    host,
    location::Location,
    process,
    stdio::{
        messages::{Ask, Call, Hello, PROTOCOL, Reply, Say},
        wire::{Receiver, START, Sender},
    },
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

type Message = (Reply, Vec<u8>);
type Cancel<'a> = &'a dyn Fn() -> bool;

// How soon somebody who no longer waits is noticed.
const PAUSE: Duration = Duration::from_millis(15);

/// How long to wait between attempts to connect again once many have failed.
pub const RARELY: Duration = Duration::from_secs(60);

pub struct Connection {
    host: String,
    out: Mutex<Option<Sender<Box<dyn Write + Send>>>>,
    waiting: Mutex<HashMap<u64, mpsc::Sender<Message>>>,
    alive: AtomicBool,
    // The language servers that said what they are doing.
    busy: Mutex<BTreeSet<String>>,
    received: Arc<AtomicU64>,
    files: Arc<files::Cache>,
    // Ends with the connection.
    process: Mutex<Option<Child>>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(process) = self.process.get_mut().unwrap() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

/// How a computer is reached right now.
#[derive(Clone)]
enum State {
    Connecting,
    Ready(Arc<Connection>),
    /// Why not. Nothing tries again before somebody asks for it.
    Failed(String),
}

static HOSTS: Mutex<BTreeMap<String, State>> = Mutex::new(BTreeMap::new());
static CHANGED: Condvar = Condvar::new();

type Report = Arc<dyn Fn(String, Option<String>) + Send + Sync>;
static REPORT: Mutex<Option<Report>> = Mutex::new(None);

/// Where to say what the language servers over there are busy with.
pub fn report(to: impl Fn(String, Option<String>) + Send + Sync + 'static) {
    *REPORT.lock().unwrap() = Some(Arc::new(to));
}

/// The connection, if there is one now. For what isn't worth waiting for.
pub fn ready(host: &str) -> Option<Arc<Connection>> {
    match HOSTS.lock().unwrap().get(host)? {
        State::Ready(connection) if connection.alive() => Some(connection.clone()),
        _ => None,
    }
}

/// Waits for a connection that is being made, or makes one. If that failed
/// before, it says so at once. Everything would wait for each attempt.
fn connection(host: &str, cancel: Cancel) -> Result<Arc<Connection>> {
    let mut hosts = HOSTS.lock().unwrap();
    loop {
        match hosts.get(host) {
            Some(State::Ready(connection)) if connection.alive() => return Ok(connection.clone()),
            None | Some(State::Ready(_)) => {
                drop(hosts);
                return connect(host, false, cancel);
            }
            Some(State::Connecting) => {}
            Some(State::Failed(e)) => bail!("{e}"),
        }
        ensure!(!cancel(), "Cancelled");
        hosts = CHANGED.wait_timeout(hosts, PAUSE).unwrap().0;
    }
}

/// The reader asks for another attempt.
pub fn retry(host: &str) {
    let mut hosts = HOSTS.lock().unwrap();
    if matches!(hosts.get(host), Some(State::Failed(_))) {
        hosts.remove(host);
    }
}

fn lost(host: &str) -> String {
    format!("Lost the connection to {}", host::name(host))
}

/// Connects unless there is a connection. SSH may ask for a password in a
/// terminal only if somebody looks at one.
pub fn connect(host: &str, terminal: bool, cancel: Cancel) -> Result<Arc<Connection>> {
    let mut hosts = HOSTS.lock().unwrap();
    let mut waited = false;
    loop {
        match hosts.get(host) {
            Some(State::Ready(connection)) if connection.alive() => return Ok(connection.clone()),
            Some(State::Connecting) => {
                ensure!(!cancel(), "Cancelled");
                waited = true;
                hosts = CHANGED.wait_timeout(hosts, PAUSE).unwrap().0;
            }
            // Another attempt right after it would only ask for a password again.
            Some(State::Failed(e)) if waited => bail!("{e}"),
            _ => break,
        }
    }
    hosts.insert(host.into(), State::Connecting);
    drop(hosts);
    let result = start(host, terminal, cancel);
    let mut hosts = HOSTS.lock().unwrap();
    match &result {
        Ok(connection) => hosts.insert(host.into(), State::Ready(connection.clone())),
        // Whoever cancelled this says nothing about the next one.
        Err(_) if cancel() => hosts.remove(host),
        Err(e) => hosts.insert(host.into(), State::Failed(format!("{e:#}"))),
    };
    CHANGED.notify_all();
    result
}

// What to run there. Commands over SSH often don't get the whole PATH.
const COMMAND: &str = "sh -c 'PATH=\"$PATH:$HOME/.local/bin:$HOME/.cargo/bin:/usr/local/bin:/opt/homebrew/bin\" exec tercet --stdio'";

fn start(host: &str, terminal: bool, cancel: Cancel) -> Result<Arc<Connection>> {
    ensure!(!cfg!(test), "No SSH in tests");
    let named = !host.is_empty() && !host.contains(|c: char| c.is_whitespace() || c.is_control());
    ensure!(named, "Expected a computer, as in ssh://host/path");
    let program = std::env::var_os("TERCET_SSH").unwrap_or("ssh".into());
    let mut command = process::command(program);
    if !terminal {
        // Ask in a dialog or not at all. The question would wait in a terminal
        // behind this window.
        command.env("SSH_ASKPASS_REQUIRE", "force");
    }
    // What is sent is already compressed. A computer that went to sleep is
    // noticed after half a minute.
    let options = [
        "Compression=no",
        "ClearAllForwardings=yes",
        "ConnectTimeout=15",
        "ServerAliveInterval=10",
        "ServerAliveCountMax=3",
    ];
    command
        .arg("-T")
        .args(options.iter().flat_map(|option| ["-o", option]))
        .args([&format!("{}{host}", host::SCHEME), COMMAND])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut process = process::spawn(&mut command)?;
    let output = process.stdout.take().unwrap();
    let input = process.stdin.take().unwrap();
    let said = listen(process.stderr.take().unwrap());
    let (send, greeting) = mpsc::channel();
    thread::spawn(move || {
        let mut output = BufReader::new(output);
        let hello = greet(&mut output);
        let _ = send.send(hello.map(|hello| (hello, output)));
    });
    let greeting = loop {
        match greeting.recv_timeout(PAUSE) {
            Err(RecvTimeoutError::Timeout) if cancel() => {
                let _ = process.kill();
                let _ = process.wait();
                bail!("Cancelled");
            }
            Err(RecvTimeoutError::Timeout) => {}
            greeting => break greeting.context("No answer").flatten(),
        }
    };
    let (hello, output) = match greeting {
        Ok(greeting) => greeting,
        Err(_) => {
            // Something else than expected may be waiting for more.
            drop(input);
            let code = process.wait().ok().and_then(|status| status.code());
            // The reason arrives on its own.
            thread::sleep(2 * PAUSE);
            bail!(refused(host, code, &said.lock().unwrap()));
        }
    };
    if hello.protocol != PROTOCOL {
        let _ = process.kill();
        let _ = process.wait();
        bail!(
            "Tercet {} on {} doesn’t fit Tercet {} here. Install the same version on both",
            hello.version,
            host::name(host),
            env!("CARGO_PKG_VERSION")
        );
    }
    Connection::over(host, output, Box::new(input), Some(process))
}

fn refused(host: &str, code: Option<i32>, said: &str) -> String {
    let name = host::name(host);
    if code == Some(127) || said.contains("tercet: not found") {
        return format!("Tercet isn’t installed on {name}. It has to be there as well");
    }
    if said.contains("Unknown option --stdio") {
        return format!("The Tercet on {name} is too old for this. Update it there");
    }
    let mut lines = said.lines().map(str::trim).filter(|line| !line.is_empty());
    let last = lines.next_back().unwrap_or("SSH ended without a reason");
    format!("Could not connect to {name} · {last}")
}

// The last of what SSH and the other end print, for when that is the reason.
fn listen(mut input: impl Read + Send + 'static) -> Arc<Mutex<String>> {
    let said = Arc::new(Mutex::new(String::new()));
    let kept = said.clone();
    thread::spawn(move || {
        let mut buffer = [0; 1024];
        while let Ok(n @ 1..) = input.read(&mut buffer) {
            let mut kept = kept.lock().unwrap();
            kept.push_str(&String::from_utf8_lossy(&buffer[..n]));
            let extra = kept.len().saturating_sub(4096);
            let extra = kept.ceil_char_boundary(extra);
            kept.drain(..extra);
        }
    });
    said
}

fn greet(input: &mut impl BufRead) -> Result<Hello> {
    // A login shell may greet as well, but not forever.
    let mut left = 1 << 20;
    let mut line = vec![];
    loop {
        line.clear();
        let read = input.take(left).read_until(b'\n', &mut line)?;
        ensure!(read > 0, "No answer");
        left -= read as u64;
        if let Some(hello) = line.strip_prefix(START.as_bytes()) {
            return Ok(serde_json::from_slice(hello)?);
        }
    }
}

struct Counted<R>(R, Arc<AtomicU64>);

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Connection {
    fn over(
        host: &str,
        input: impl Read + Send + 'static,
        out: Box<dyn Write + Send>,
        process: Option<Child>,
    ) -> Result<Arc<Self>> {
        let received = Arc::new(AtomicU64::new(0));
        let mut input = Receiver::new(Counted(input, received.clone()))?;
        let connection = Arc::new(Self {
            host: host.into(),
            out: Mutex::new(Some(Sender::new(out)?)),
            waiting: Default::default(),
            alive: AtomicBool::new(true),
            busy: Default::default(),
            received,
            files: files::cache(host),
            process: Mutex::new(process),
        });
        let reader = Arc::downgrade(&connection);
        thread::spawn(move || {
            while let Ok(Some(message)) = input.receive::<Reply>()
                && let Some(connection) = reader.upgrade()
            {
                connection.receive(message);
            }
            if let Some(connection) = reader.upgrade() {
                connection.end();
            }
        });
        Ok(connection)
    }

    fn report(&self, server: String, status: Option<String>) {
        let report = REPORT.lock().unwrap().clone();
        if let Some(report) = report {
            report(format!("{} · {server}", host::name(&self.host)), status);
        }
    }

    fn receive(&self, (reply, body): Message) {
        if let Say::Progress { server, status } = reply.say {
            let mut busy = self.busy.lock().unwrap();
            if status.is_some() {
                busy.insert(server.clone());
            } else {
                busy.remove(&server);
            }
            drop(busy);
            return self.report(server, status);
        }
        let mut waiting = self.waiting.lock().unwrap();
        let id = reply.id;
        let ended = !reply.open;
        if let Some(waiter) = waiting.get(&id) {
            let _ = waiter.send((reply, body));
        }
        if ended {
            waiting.remove(&id);
        }
    }

    // Everybody who waits hears about it, because their channel closes.
    fn end(&self) {
        self.alive.store(false, Ordering::Relaxed);
        self.waiting.lock().unwrap().clear();
        self.out.lock().unwrap().take();
        CHANGED.notify_all();
        for server in std::mem::take(&mut *self.busy.lock().unwrap()) {
            self.report(server, None);
        }
    }

    fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// Bytes, compressed as they arrive.
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    fn write(&self, id: u64, ask: &Ask) -> Result<()> {
        let call = Call {
            id,
            ask: serde_json::value::to_raw_value(ask)?,
        };
        let mut out = self.out.lock().unwrap();
        let sent = out.as_mut().map(|out| out.send(&call, &[]));
        let sent = sent.transpose()?.map(|_| ());
        sent.with_context(|| lost(&self.host))
    }

    fn ask(self: &Arc<Self>, ask: Ask) -> Result<Asked> {
        // A number is never used again, also not over a later connection.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (send, answers) = mpsc::channel();
        self.waiting.lock().unwrap().insert(id, send);
        let asked = Asked {
            connection: self.clone(),
            id,
            answers,
            open: true,
        };
        // It may have ended since whoever waits was told.
        ensure!(self.alive(), lost(&self.host));
        self.write(id, &ask)?;
        Ok(asked)
    }

    /// For a question with a single answer.
    fn get(self: &Arc<Self>, ask: Ask, cancel: Cancel) -> Result<(Say, Vec<u8>)> {
        self.ask(ask)?.next(cancel)
    }

    fn here(&self, there: &str) -> PathBuf {
        host::join(&self.host, there)
    }

    // Also a name that `files::display` gave to a full path there.
    fn here_path(&self, there: &Path) -> PathBuf {
        self.here(&there.to_string_lossy())
    }
}

/// A question that was asked. It is cancelled when this goes away.
pub struct Asked {
    connection: Arc<Connection>,
    id: u64,
    answers: mpsc::Receiver<Message>,
    open: bool,
}

impl Asked {
    /// Waits for the next answer. One that ends the question with a problem is
    /// an error.
    fn next(&mut self, cancel: Cancel) -> Result<(Say, Vec<u8>)> {
        loop {
            ensure!(!cancel(), "Cancelled");
            if let Some(answer) = self.within(PAUSE)? {
                return Ok(answer);
            }
        }
    }

    fn within(&mut self, time: Duration) -> Result<Option<(Say, Vec<u8>)>> {
        let (reply, body) = match self.answers.recv_timeout(time) {
            Ok(message) => message,
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                self.open = false;
                bail!(lost(&self.connection.host));
            }
        };
        self.open = reply.open;
        if reply.awaited {
            self.connection.write(self.id, &Ask::Go)?;
        }
        match reply.say {
            Say::Failed(e) if !reply.open => Err(anyhow!("{e}")),
            Say::Cancelled => Err(anyhow!("Cancelled")),
            say => Ok(Some((say, body))),
        }
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        if self.open {
            self.connection.waiting.lock().unwrap().remove(&self.id);
            let _ = self.connection.write(self.id, &Ask::Cancel);
        }
    }
}

/// The path there, and a connection to that computer.
fn reach(path: &Path, cancel: Cancel) -> Result<(Arc<Connection>, PathBuf)> {
    let (host, there) = host::split(path).context("This is not on another computer")?;
    Ok((connection(host, cancel)?, there.into()))
}

fn there(path: &Path) -> PathBuf {
    host::split(path).map_or(path.to_owned(), |(_, there)| there.into())
}

fn location_there(location: &Location) -> Location {
    location.with_paths(there)
}

fn unexpected() -> anyhow::Error {
    anyhow!("Unexpected answer")
}
