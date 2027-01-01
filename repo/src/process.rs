//! Process handling shared by Git, hosted requests and media previews.
use anyhow::{Context, Result, anyhow, ensure};
use std::{
    io::{ErrorKind, PipeWriter, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdout, Command, ExitStatus, Output, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

// Prevent console windows from flashing for background commands.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(Stdio::null());
    cmd
}

// npm installs Windows language servers as .cmd launchers alongside a
// Unix shell script of the same name. Only choose a native launcher.
pub fn launcher(path: PathBuf) -> Option<PathBuf> {
    #[cfg(windows)]
    return ["exe", "cmd", "bat"]
        .into_iter()
        .map(|ext| path.with_extension(ext))
        .find(|p| p.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = path.metadata().ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(path)
    }
}

#[cfg(all(test, windows))]
#[test]
fn npm_launcher_uses_windows_shim() -> Result<()> {
    let dir = tempfile::Builder::new().prefix("npm bin ").tempdir()?;
    let base = dir.path().join("vtsls");
    std::fs::write(&base, "#!/bin/sh\n")?;
    assert!(launcher(base.clone()).is_none());
    std::fs::write(base.with_extension("cmd"), "@echo %~1\r\n")?;
    let out = crate::command(launcher(base.clone()).unwrap())
        .arg("--stdio")
        .output()?;
    assert!(out.status.success());
    assert_eq!(std::str::from_utf8(&out.stdout)?.trim(), "--stdio");
    std::fs::write(base.with_extension("exe"), "")?;
    assert_eq!(launcher(base.clone()), Some(base.with_extension("exe")));
    Ok(())
}

/// An app opened from a dock or menu may get only the system's PATH. Add the
/// folders people install programs in, so it finds what a terminal would.
/// Call this before starting a thread.
#[cfg(unix)]
pub fn complete_path() {
    let Some(path) = std::env::var_os("PATH") else {
        return;
    };
    let home = std::env::home_dir().unwrap_or_default();
    let mut dirs: Vec<_> = std::env::split_paths(&path).collect();
    for name in [
        ".local/bin",
        ".cargo/bin",
        "go/bin",
        "/opt/homebrew/bin",
        "/usr/local/bin",
    ] {
        let dir = home.join(name);
        // Without a home this would be relative to the reviewed project.
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        unsafe { std::env::set_var("PATH", path) };
    }
}

pub fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| launcher(dir.join(name)))
}

#[derive(Debug)]
pub struct NotStarted(String);

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Start a program, or name the one that is missing. Git, curl and the media
/// tools all start here, so every view explains that the same way.
pub fn spawn(command: &mut Command) -> Result<Child> {
    command.spawn().map_err(|e| {
        if let Some(dir) = command.get_current_dir().filter(|dir| !dir.is_dir()) {
            return anyhow!("Not a folder · {}", dir.display());
        }
        let program = command.get_program().display();
        anyhow!(NotStarted(match e.kind() {
            ErrorKind::NotFound =>
                format!("Could not start {program}. Check that it is installed and on PATH"),
            _ => format!("Could not start {program} · {e}"),
        }))
    })
}

/// A program that runs along and ends when this goes away. What it prints for
/// people is kept for when it ends too early.
pub struct Running {
    pub child: Child,
    said: Said,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Running {
    pub fn start(command: &mut Command) -> Result<Self> {
        let (said, theirs) = Said::listen()?;
        let child = spawn(command.stderr(theirs));
        // Keep no end of the pipe with the command.
        command.stderr(Stdio::null());
        Ok(Self {
            child: child?,
            said,
        })
    }

    /// Waits until it has ended and returns why.
    pub fn end(&mut self) -> (Option<i32>, String) {
        let status = self.child.wait();
        let code = status.as_ref().ok().and_then(ExitStatus::code);
        let status = status.map_or_else(|e| e.to_string(), |status| status.to_string());
        let said = self.said.all();
        let lines = said.lines().map(str::trim).filter(|line| !line.is_empty());
        let said = lines.collect::<Vec<_>>().join("\n");
        let said = if said.is_empty() {
            "It gave no reason"
        } else {
            &said
        };
        (code, format!("{said} ({status})"))
    }

    /// The same for one that may still run.
    pub fn stop(&mut self) -> (Option<i32>, String) {
        let _ = self.child.kill();
        self.end()
    }
}

/// The last of what a program prints, for when that is the reason.
struct Said {
    text: Arc<Mutex<String>>,
    // For a last byte of our own.
    end: PipeWriter,
    ended: mpsc::Receiver<()>,
}

// It can run for days.
const SAID: usize = 4096;

impl Said {
    fn listen() -> Result<(Self, PipeWriter)> {
        let (mut input, theirs) = std::io::pipe()?;
        let end = theirs.try_clone()?;
        let text = Arc::new(Mutex::new(String::new()));
        let kept = text.clone();
        let (send, ended) = mpsc::channel();
        std::thread::spawn(move || {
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

    /// All of it, once the program is gone. Its own end of the pipe can stay open in
    /// another process that it has left behind.
    fn all(&mut self) -> String {
        if self.end.write_all(b"\0").is_ok() {
            let _ = self.ended.recv();
        }
        std::mem::take(&mut self.text.lock().unwrap())
    }
}

#[test]
fn a_missing_program_is_named_unless_the_folder_is_gone() {
    let mut missing = command("tercet-no-such-program");
    let error = spawn(&mut missing).unwrap_err();
    assert!(error.is::<NotStarted>() && error.to_string().contains("tercet-no-such-program"));
    let error = spawn(missing.current_dir("no such folder")).unwrap_err();
    assert_eq!(error.to_string(), "Not a folder · no such folder");
}

/// Collect bounded output and interrupt even when waiting for the first byte.
pub fn collect(
    command: &mut Command,
    input: Option<Vec<u8>>,
    limit: u64,
    cancel: impl Fn() -> bool,
) -> Result<Output> {
    let (stdout, _, status, stderr) = pipe(command, input, cancel, all(limit))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// For a server that may never answer. Git waits for one without an end.
pub fn within<T>(
    limit: Duration,
    cancel: &impl Fn() -> bool,
    run: impl FnOnce(&dyn Fn() -> bool) -> Result<T>,
) -> Result<T> {
    let start = Instant::now();
    let late = || start.elapsed() > limit;
    let result = run(&|| cancel() || late());
    match result {
        Err(_) if late() && !cancel() => {
            Err(anyhow!("No answer within {} seconds", limit.as_secs()))
        }
        result => result,
    }
}

/// A reader for [`pipe`] that keeps everything.
pub fn all(limit: u64) -> impl FnOnce(ChildStdout) -> Result<(Vec<u8>, bool)> {
    move |out| {
        let mut bytes = vec![];
        out.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= limit,
            "Response larger than {limit} bytes"
        );
        Ok((bytes, false))
    }
}

pub fn pipe<T: Send>(
    command: &mut Command,
    input: Option<Vec<u8>>,
    cancel: impl Fn() -> bool,
    read: impl FnOnce(ChildStdout) -> Result<(T, bool)> + Send,
) -> Result<(T, bool, ExitStatus, Vec<u8>)> {
    ensure!(!cancel(), "Cancelled");
    // Git's HTTPS transport and pack helpers inherit its pipes. Cancel
    // them with the parent so readers can finish even during a stalled fetch.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    let out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    std::thread::scope(|scope| {
        // EOF on stdout doesn't mean the command or its helpers have exited.
        // Keep cancellation active until all pipes close and the child exits.
        let (tx, rx) = mpsc::channel();
        if let Some(data) = input {
            let writing = tx.clone();
            let mut stdin = child.stdin.take().unwrap();
            scope.spawn(move || {
                let _ = stdin.write_all(&data);
                drop(writing);
            });
        }
        let draining = tx.clone();
        let error = scope.spawn(move || {
            let mut buf = vec![];
            let _ = err.by_ref().take(64 << 10).read_to_end(&mut buf);
            let rest = std::io::copy(&mut err, &mut std::io::sink()).unwrap_or_default();
            if rest > 0 {
                buf.extend(format!("\n… and {rest} more bytes").bytes());
            }
            drop(draining);
            buf
        });
        scope.spawn(move || {
            let _ = tx.send(read(out));
        });
        let mut complete = None;
        let mut delay = Duration::from_micros(25);
        let result = loop {
            if cancel() {
                break Err(anyhow!("Cancelled"));
            }
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(Ok((value, false))) => complete = Some(value),
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if child.try_wait()?.is_some() {
                        break complete
                            .map(|value| (value, false))
                            .context("Command reader stopped");
                    }
                    // Rarely, a command closes all its descriptors early.
                    std::thread::sleep(delay);
                    delay = (delay * 4).min(Duration::from_millis(40));
                }
                Err(_) => {}
            }
        };
        if !matches!(result, Ok((_, false))) {
            #[cfg(unix)]
            {
                use rustix::process::{Pid, Signal, kill_process_group};
                let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
            }
            #[cfg(not(unix))]
            let _ = child.kill();
        }
        let status = child.wait()?;
        let (value, stopped) = result?;
        Ok((value, stopped, status, error.join().unwrap_or_default()))
    })
}

#[cfg(unix)]
#[test]
fn a_command_without_an_answer_says_how_long_it_had() {
    let run = |stop: bool| {
        let limit = Duration::from_millis(if stop { 60_000 } else { 30 });
        within(limit, &|| stop, |cancel| {
            collect(command("sleep").arg("20"), None, 1, cancel)
        })
    };
    let error = run(false).err().unwrap().to_string();
    assert_eq!(error, "No answer within 0 seconds");
    assert_eq!(run(true).err().unwrap().to_string(), "Cancelled");
}

#[cfg(unix)]
#[test]
fn a_process_that_ends_has_said_everything() -> Result<()> {
    // Something that it leaves behind can go on holding its output.
    let script =
        "(while sleep .01; do echo more >&2; done) >/dev/null & echo one >&2; echo two >&2; exit 3";
    for _ in 0..3 {
        let (code, reason) = Running::start(command("sh").args(["-c", script]))?.end();
        assert_eq!(code, Some(3));
        assert!(
            reason.starts_with("one\n") && reason.contains("two"),
            "{reason}"
        );
        assert!(reason.ends_with(" (exit status: 3)"), "{reason}");
    }
    Ok(())
}
