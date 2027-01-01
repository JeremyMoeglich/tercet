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
    io::{BufRead, BufReader, PipeWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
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

pub struct Connection {
    host: String,
    out: Mutex<Option<Sender<Box<dyn Write + Send>>>>,
    waiting: Mutex<HashMap<u64, mpsc::Sender<Message>>>,
    // Why it ended.
    lost: OnceLock<String>,
    // The language servers that said what they are doing.
    busy: Mutex<BTreeSet<String>>,
    received: Arc<AtomicU64>,
    files: Arc<files::Cache>,
    // Ends with the connection.
    process: Mutex<Option<Process>>,
}

/// How a computer is reached right now. Without one of these, nobody has asked
/// for it yet.
enum State {
    /// Until this is given up.
    Connecting(Arc<AtomicBool>),
    /// Also once it is lost.
    Ready(Arc<Connection>),
    /// Why not.
    Failed(String),
}

static HOSTS: Mutex<BTreeMap<String, State>> = Mutex::new(BTreeMap::new());
static CHANGED: Condvar = Condvar::new();

type Report = Arc<dyn Fn(String, Option<String>) + Send + Sync>;
static REPORT: Mutex<Option<Report>> = Mutex::new(None);

/// Where to say what a computer and the language servers there are busy with.
pub fn report(to: impl Fn(String, Option<String>) + Send + Sync + 'static) {
    *REPORT.lock().unwrap() = Some(Arc::new(to));
}

fn say(name: String, status: Option<String>) {
    let report = REPORT.lock().unwrap().clone();
    if let Some(report) = report {
        report(name, status);
    }
}

/// The connection, if there is one now. For what isn't worth waiting for.
pub fn ready(host: &str) -> Option<Arc<Connection>> {
    match HOSTS.lock().unwrap().get(host)? {
        State::Ready(connection) if connection.alive() => Some(connection.clone()),
        _ => None,
    }
}

pub fn connecting(host: &str) -> bool {
    matches!(HOSTS.lock().unwrap().get(host), Some(State::Connecting(_)))
}

/// Why there is no connection, unless one is being made.
pub fn problem(host: &str) -> Option<String> {
    match HOSTS.lock().unwrap().get(host)? {
        State::Ready(connection) => connection.lost.get().cloned(),
        State::Connecting(_) => None,
        State::Failed(e) => Some(e.clone()),
    }
}

/// Waits for a connection that is being made. Nothing that needs one makes it
/// by itself, because each attempt is a login that the reader has to know of.
fn connection(host: &str, cancel: Cancel) -> Result<Arc<Connection>> {
    let mut hosts = HOSTS.lock().unwrap();
    loop {
        match hosts.get(host) {
            Some(State::Ready(connection)) => {
                connection.check()?;
                return Ok(connection.clone());
            }
            Some(State::Connecting(_)) => {}
            Some(State::Failed(e)) => bail!("{e}"),
            None => bail!("Not connected to {}", host::name(host)),
        }
        ensure!(!cancel(), "Cancelled");
        // Nothing announces that somebody no longer waits.
        hosts = CHANGED.wait_timeout(hosts, PAUSE).unwrap().0;
    }
}

/// Makes one attempt to connect, because the reader asked for it. It goes on
/// whoever waits for it. SSH may ask for a password in a terminal only if
/// somebody looks at one.
pub fn connect(host: &str, terminal: bool) {
    let mut hosts = HOSTS.lock().unwrap();
    match hosts.get(host) {
        Some(State::Ready(connection)) if connection.alive() => return,
        Some(State::Connecting(_)) => return,
        _ => {}
    }
    let given_up = Arc::new(AtomicBool::new(false));
    hosts.insert(host.into(), State::Connecting(given_up.clone()));
    drop(hosts);
    say(host::name(host).into(), Some("Connecting".into()));
    let host = host.to_owned();
    thread::spawn(move || {
        let result = start(&host, terminal, &|| given_up.load(Ordering::Relaxed));
        let mut hosts = HOSTS.lock().unwrap();
        // There may be another attempt by now.
        if given_up.load(Ordering::Relaxed) {
            return;
        }
        let state = match result {
            Ok(connection) => State::Ready(connection),
            Err(e) => State::Failed(format!("{e:#}")),
        };
        hosts.insert(host.clone(), state);
        drop(hosts);
        CHANGED.notify_all();
        say(host::name(&host).into(), None);
    });
}

/// Ends an attempt that is being made, also one that waits for a password.
pub fn give_up(host: &str) {
    let mut hosts = HOSTS.lock().unwrap();
    if let Some(State::Connecting(given_up)) = hosts.get(host) {
        given_up.store(true, Ordering::Relaxed);
        hosts.remove(host);
        drop(hosts);
        CHANGED.notify_all();
        say(host::name(host).into(), None);
    }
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
    let (said, theirs) = Said::listen()?;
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
        .stderr(theirs);
    let child = process::spawn(&mut command)?;
    let mut process = Process { child, said };
    let output = process.child.stdout.take().unwrap();
    let input = process.child.stdin.take().unwrap();
    let (send, greeting) = mpsc::channel();
    thread::spawn(move || {
        let mut output = BufReader::new(output);
        let hello = greet(&mut output);
        let _ = send.send((hello, output));
    });
    let greeting = loop {
        match greeting.recv_timeout(PAUSE) {
            Err(RecvTimeoutError::Timeout) => ensure!(!cancel(), "Cancelled"),
            greeting => break greeting?,
        }
    };
    let (hello, output) = match greeting {
        (Ok(Some(hello)), output) => (hello, output),
        (Ok(None), _) => {
            // Something else than expected may be waiting for more.
            drop(input);
            let (code, reason) = process.end();
            bail!(refused(host, code, &reason));
        }
        (Err(e), _) => {
            let (_, reason) = process.stop();
            bail!(
                "Could not connect to {} · {e:#}\n{reason}",
                host::name(host)
            );
        }
    };
    if hello.protocol != PROTOCOL {
        bail!(
            "Tercet {} on {} doesn’t fit Tercet {} here. Install the same version on both",
            hello.version,
            host::name(host),
            env!("CARGO_PKG_VERSION")
        );
    }
    Connection::over(host, output, Box::new(input), Some(process))
}

fn refused(host: &str, code: Option<i32>, reason: &str) -> String {
    let name = host::name(host);
    if code == Some(127) || reason.contains("tercet: not found") {
        return format!("Tercet isn’t installed on {name}. It has to be there as well\n{reason}");
    }
    if reason.contains("Unknown option --stdio") {
        return format!("The Tercet on {name} is too old for this. Update it there\n{reason}");
    }
    format!("Could not connect to {name} · {reason}")
}

/// SSH, which ends when this goes away.
struct Process {
    child: Child,
    said: Said,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Process {
    /// Waits until it has ended and returns why.
    fn end(mut self) -> (Option<i32>, String) {
        let status = self.child.wait();
        let code = status.as_ref().ok().and_then(ExitStatus::code);
        let status = status.map_or_else(|e| e.to_string(), |status| status.to_string());
        let said = self.said.all();
        let lines = said.lines().map(str::trim).filter(|line| !line.is_empty());
        let said = lines.collect::<Vec<_>>().join("\n");
        let said = if said.is_empty() {
            "SSH gave no reason"
        } else {
            &said
        };
        (code, format!("{said} ({status})"))
    }

    fn stop(mut self) -> (Option<i32>, String) {
        let _ = self.child.kill();
        self.end()
    }
}

/// What SSH and the other end print, for when that is the reason.
struct Said {
    text: Arc<Mutex<String>>,
    // For a last byte of our own.
    end: PipeWriter,
    ended: mpsc::Receiver<()>,
}

// A connection can last for days.
const SAID: usize = 4096;

impl Said {
    fn listen() -> Result<(Self, PipeWriter)> {
        let (mut input, theirs) = std::io::pipe()?;
        let end = theirs.try_clone()?;
        let text = Arc::new(Mutex::new(String::new()));
        let kept = text.clone();
        let (send, ended) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0; 1024];
            while let Ok(n @ 1..) = input.read(&mut buffer) {
                let mut kept = kept.lock().unwrap();
                kept.push_str(&String::from_utf8_lossy(&buffer[..n]));
                if kept.len() > SAID {
                    let extra = kept.ceil_char_boundary(kept.len() - SAID);
                    kept.replace_range(..extra, "…");
                }
                if let Some(end) = kept.find('\0') {
                    kept.truncate(end);
                    let _ = send.send(());
                    break;
                }
            }
        });
        Ok((Self { text, end, ended }, theirs))
    }

    /// All of it, once SSH is gone. Its own end of the pipe can stay open in
    /// another process that it has left behind to share the connection.
    fn all(&mut self) -> String {
        if self.end.write_all(b"\0").is_ok() {
            let _ = self.ended.recv();
        }
        std::mem::take(&mut self.text.lock().unwrap())
    }
}

// None if it ended first.
fn greet(input: &mut impl BufRead) -> Result<Option<Hello>> {
    // A login shell may greet as well, but not forever.
    let mut left = 1 << 20;
    let mut line = vec![];
    loop {
        line.clear();
        ensure!(left > 0, "It printed 1 MiB and nothing from Tercet");
        let read = input.take(left).read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(None);
        }
        left -= read as u64;
        if let Some(hello) = line.strip_prefix(START.as_bytes()) {
            return Ok(Some(serde_json::from_slice(hello)?));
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
        process: Option<Process>,
    ) -> Result<Arc<Self>> {
        let received = Arc::new(AtomicU64::new(0));
        let mut input = Receiver::new(Counted(input, received.clone()))?;
        let connection = Arc::new(Self {
            host: host.into(),
            out: Mutex::new(Some(Sender::new(out)?)),
            waiting: Default::default(),
            lost: OnceLock::new(),
            busy: Default::default(),
            received,
            files: files::cache(host),
            process: Mutex::new(process),
        });
        let reader = Arc::downgrade(&connection);
        thread::spawn(move || {
            let broken = loop {
                match input.receive::<Reply>() {
                    Ok(Some(message)) => {
                        let Some(connection) = reader.upgrade() else {
                            return;
                        };
                        connection.receive(message);
                    }
                    Ok(None) => break None,
                    Err(e) => break Some(e),
                }
            };
            if let Some(connection) = reader.upgrade() {
                connection.end(broken);
            }
        });
        Ok(connection)
    }

    fn report(&self, server: String, status: Option<String>) {
        say(format!("{} · {server}", host::name(&self.host)), status);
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
    fn end(&self, broken: Option<anyhow::Error>) {
        let name = host::name(&self.host);
        let mut why = format!("Lost the connection to {name}");
        let process = self.process.lock().unwrap().take();
        if let Some(e) = broken {
            why += &format!(" · {e:#}");
            if let Some(process) = process {
                why += &format!("\n{}", process.stop().1);
            }
        } else if let Some(process) = process {
            self.out.lock().unwrap().take();
            why += &format!(" · {}", process.end().1);
        }
        let _ = self.lost.set(why);
        self.waiting.lock().unwrap().clear();
        self.out.lock().unwrap().take();
        for server in std::mem::take(&mut *self.busy.lock().unwrap()) {
            self.report(server, None);
        }
        // The window shows it even if nothing was waiting.
        say(name.into(), None);
    }

    fn alive(&self) -> bool {
        self.lost.get().is_none()
    }

    fn check(&self) -> Result<()> {
        match self.lost.get() {
            Some(why) => bail!("{why}"),
            None => Ok(()),
        }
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
        let Some(out) = out.as_mut() else {
            drop(out);
            self.check()?;
            bail!("The connection to {} is ending", host::name(&self.host));
        };
        let sent = out.send(&call, &[]);
        sent.with_context(|| format!("Could not ask {}", host::name(&self.host)))?;
        Ok(())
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
        self.check()?;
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
                self.connection.check()?;
                bail!("No answer");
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
