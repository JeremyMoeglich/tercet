//! rust-analyzer has to start programs that run code of the project. No system
//! lets a sandbox contain another, and that code shouldn't get near what
//! rust-analyzer can reach. So it starts Tercet, which passes the request out
//! to the window, and that one runs the program in a sandbox beside it.
use super::Sandbox;
use crate::process;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ExitCode, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

/// Tells Tercet in a sandbox where to ask.
pub const ADDRESS: &str = "TERCET_RELAY";

/// What one of them asks for. It decides nothing else about the program.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub args: Vec<String>,
    pub folder: PathBuf,
}

// Each direction has a connection of its own, as a pipe on Windows can't be
// read and written at the same time.
#[derive(Serialize, Deserialize)]
struct Hello {
    id: String,
    request: Option<Request>,
}

const INPUT: u8 = 0;
const OUTPUT: u8 = 1;
const ERRORS: u8 = 2;
// No more of the input, or how the program ended.
const END: u8 = 3;

fn write_part(out: &mut impl Write, kind: u8, data: &[u8]) -> io::Result<()> {
    let mut part = vec![kind];
    part.extend((data.len() as u32).to_le_bytes());
    part.extend(data);
    out.write_all(&part)?;
    out.flush()
}

fn read_part(input: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    input.read_exact(&mut head)?;
    let length = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if length > PART {
        return Err(io::Error::other("A message is too long"));
    }
    let mut data = vec![0; length];
    input.read_exact(&mut data)?;
    Ok((head[0], data))
}

const PART: usize = 1 << 16;
const PATIENCE: Duration = Duration::from_secs(10);

// Passes on all that comes until there is no more.
fn pump(mut from: impl Read, mut to: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut buffer = vec![0; PART];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => to(&buffer[..n])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// What Tercet does in the sandbox instead of what it was started for.
pub fn ask(address: &Path, args: &[OsString]) -> ExitCode {
    match forward(address, args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("Tercet does not answer: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn forward(address: &Path, args: &[OsString]) -> Result<u8> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let id = format!(
        "{}-{}",
        std::process::id(),
        LAST.fetch_add(1, Ordering::Relaxed)
    );
    let request = Request {
        args: (args.iter().map(|arg| arg.to_string_lossy().into_owned())).collect(),
        folder: std::env::current_dir()?,
    };
    let connect = |request| -> Result<Connection> {
        let mut connection = system::connect(address)?;
        let id = id.clone();
        writeln!(
            connection,
            "{}",
            serde_json::to_string(&Hello { id, request })?
        )?;
        Ok(connection)
    };
    let mut input = connect(Some(request))?;
    let mut output = connect(None)?;
    thread::spawn(move || {
        let _ = pump(io::stdin(), |data| write_part(&mut input, INPUT, data));
        let _ = write_part(&mut input, END, &[]);
    });
    loop {
        match read_part(&mut output)? {
            (OUTPUT, data) => {
                io::stdout().write_all(&data)?;
                io::stdout().flush()?;
            }
            (ERRORS, data) => io::stderr().write_all(&data)?,
            (END, data) => return Ok(data.first().copied().unwrap_or(1)),
            _ => bail!("Unknown message"),
        }
    }
}

type Answer = dyn Fn(&Request) -> Result<Sandbox> + Send + Sync;

/// Listens for as long as the sandbox runs that may ask.
pub struct Relay {
    shared: Arc<Shared>,
    // Where the sandboxes that it starts have their files.
    disk: PathBuf,
    address: PathBuf,
}

struct Shared {
    closed: AtomicBool,
    // What runs now, to end it along with this.
    running: Mutex<HashMap<u64, Child>>,
    waiting: Mutex<HashMap<String, (Request, BufReader<Connection>)>>,
    arrived: Condvar,
    answer: Box<Answer>,
}

impl Relay {
    /// The folder is one that only this user can open.
    pub fn listen(
        folder: &Path,
        disk: &Path,
        answer: impl Fn(&Request) -> Result<Sandbox> + Send + Sync + 'static,
    ) -> Result<Self> {
        let (listener, address) = system::listen(folder)?;
        let shared = Arc::new(Shared {
            closed: AtomicBool::new(false),
            running: Mutex::default(),
            waiting: Mutex::default(),
            arrived: Condvar::new(),
            answer: Box::new(answer),
        });
        let all = shared.clone();
        thread::spawn(move || {
            loop {
                let connection = listener.accept();
                if all.closed.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(connection) = connection else { continue };
                let shared = all.clone();
                thread::spawn(move || shared.serve(connection));
            }
        });
        Ok(Self {
            shared,
            disk: disk.to_owned(),
            address,
        })
    }

    pub fn address(&self) -> &Path {
        &self.address
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Relaxed);
        for (_, mut child) in self.shared.running.lock().unwrap().drain() {
            super::stop(&self.disk, &mut child);
        }
        // It waits for the next connection.
        let _ = system::connect(&self.address);
    }
}

impl Shared {
    fn serve(&self, connection: Connection) -> Result<()> {
        let mut connection = BufReader::new(connection);
        let mut hello = vec![];
        connection
            .by_ref()
            .take(PART as u64)
            .read_until(b'\n', &mut hello)?;
        let Hello { id, request } = serde_json::from_slice(&hello)?;
        if let Some(request) = request {
            self.waiting
                .lock()
                .unwrap()
                .insert(id, (request, connection));
            self.arrived.notify_all();
            return Ok(());
        }
        // Either of them can be read first.
        let missing = |all: &mut HashMap<_, _>| !all.contains_key(&id);
        let waiting = self.waiting.lock().unwrap();
        let waiting = self.arrived.wait_timeout_while(waiting, PATIENCE, missing);
        let first = waiting.unwrap().0.remove(&id);
        let (request, input) = first.context("No such request")?;
        let mut output = connection.into_inner();
        if let Err(error) = self.run(&request, input, &mut output) {
            if cfg!(test) {
                eprintln!("{request:?}: {error:#}");
            }
            write_part(&mut output, ERRORS, format!("{error:#}\n").as_bytes())?;
            write_part(&mut output, END, &[1])?;
        }
        Ok(())
    }

    fn run(
        &self,
        request: &Request,
        mut input: BufReader<Connection>,
        output: &mut Connection,
    ) -> Result<()> {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let mut command = (self.answer)(request)?.command()?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = process::spawn(&mut command)?;
        let mut stdin = child.stdin.take().unwrap();
        let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let number = LAST.fetch_add(1, Ordering::Relaxed);
        {
            let mut running = self.running.lock().unwrap();
            if self.closed.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                bail!("Closed");
            }
            running.insert(number, child);
        }
        // Ends with the connection, or with the program.
        thread::spawn(move || {
            while let Ok((INPUT, data)) = read_part(&mut input) {
                if stdin.write_all(&data).is_err() {
                    break;
                }
            }
        });
        let output = Mutex::new(output);
        let send = |kind, data: &[u8]| write_part(&mut **output.lock().unwrap(), kind, data);
        let sent = thread::scope(|scope| {
            let errors = scope.spawn(|| {
                pump(stderr, |data| {
                    if cfg!(test) {
                        eprint!("{}", String::from_utf8_lossy(data));
                    }
                    send(ERRORS, data)
                })
            });
            let sent = pump(stdout, |data| send(OUTPUT, data));
            if sent.is_err()
                && let Some(child) = self.running.lock().unwrap().get_mut(&number)
            {
                // Nobody listens any more.
                let _ = child.kill();
            }
            let _ = errors.join();
            sent
        });
        let child = self.running.lock().unwrap().remove(&number);
        let status = child.context("Closed")?.wait()?;
        sent?;
        send(END, &[status.code().map_or(1, |code| code as u8)])?;
        Ok(())
    }
}

#[cfg(windows)]
use std::fs::File as Connection;
#[cfg(unix)]
use std::os::unix::net::UnixStream as Connection;

#[cfg(unix)]
mod system {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};

    pub struct Listener(UnixListener);

    impl Listener {
        pub fn accept(&self) -> io::Result<Connection> {
            self.0.accept().map(|(connection, _)| connection)
        }
    }

    pub fn listen(folder: &Path) -> Result<(Listener, PathBuf)> {
        let address = folder.join("relay");
        let listener = UnixListener::bind(&address).context("Cannot listen for rust-analyzer")?;
        Ok((Listener(listener), address))
    }

    pub fn connect(address: &Path) -> io::Result<Connection> {
        UnixStream::connect(address)
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::{
        ffi::OsStr,
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{
            ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE, LocalFree,
        },
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::PIPE_ACCESS_DUPLEX,
        System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
        },
    };

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    pub struct Listener(PathBuf);

    impl Listener {
        pub fn accept(&self) -> io::Result<Connection> {
            // The owner, and every sandbox. Its name is only known to one.
            let rights = wide("D:(A;;GA;;;OW)(A;;GA;;;AC)S:(ML;;NW;;;LW)".as_ref());
            let name = wide(self.0.as_os_str());
            // SAFETY: both texts end with a zero and outlive the calls. The
            // descriptor is freed once the pipe has it.
            unsafe {
                let mut descriptor = ptr::null_mut();
                if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    rights.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    ptr::null_mut(),
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let attributes = SECURITY_ATTRIBUTES {
                    nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: descriptor,
                    bInheritHandle: 0,
                };
                let pipe = CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    PART as u32,
                    PART as u32,
                    0,
                    &attributes,
                );
                let error = io::Error::last_os_error();
                LocalFree(descriptor);
                if pipe == INVALID_HANDLE_VALUE {
                    return Err(error);
                }
                let connection = Connection::from_raw_handle(pipe);
                if ConnectNamedPipe(pipe, ptr::null_mut()) == 0
                    && GetLastError() != ERROR_PIPE_CONNECTED
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(connection)
            }
        }
    }

    pub fn listen(folder: &Path) -> Result<(Listener, PathBuf)> {
        let name = folder.file_name().context("No name")?.to_string_lossy();
        let address = PathBuf::from(format!(r"\\.\pipe\{name}"));
        Ok((Listener(address.clone()), address))
    }

    pub fn connect(address: &Path) -> io::Result<Connection> {
        // Between two connections, nobody waits for the next one.
        for _ in 0..500 {
            let pipe = Connection::options().read(true).write(true).open(address);
            match pipe {
                Err(error)
                    if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                        || error.kind() == io::ErrorKind::NotFound =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                pipe => return pipe,
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}

/// What a request may say about where it runs.
pub fn inside(project: &Path, folder: &Path) -> Result<PathBuf> {
    let folder = dunce::canonicalize(folder)?;
    ensure!(folder.starts_with(project), "Outside the project");
    Ok(folder)
}
