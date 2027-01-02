//! Local language servers, which read the project from disk. A worker owns the
//! processes. An answer also holds for a version from Git where both agree.
//! Their readers also handle server requests and progress while the UI is idle.
mod hover;
mod navigation;
mod symbols;
mod uses;
use crate::{
    files::{self, Files},
    git::Snapshot,
    host,
    language::Language,
    levels::{self, Level},
    process::{Running, launcher, on_path},
    sandbox::{self, rust::Toolchain},
    scratch::Scratch,
    search::Hit,
    watch::{Changes, TICK},
};
use anyhow::{Context, Result, bail, ensure};
pub use navigation::Target;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{ChildStdin, Stdio},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};
pub use symbols::Outline;
use url::Url;
pub use uses::{Use, Uses};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub language: Language,
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub word: String,
    pub base: bool,
    // In a comment, a string or a document. A server only knows about such a
    // name if it is part of a link or the like.
    pub prose: bool,
}

impl Position {
    /// A name in a document as it is shown, which has no place in the source.
    pub fn prose(path: &str, word: String, base: bool) -> Self {
        Self {
            language: Language::MARKDOWN,
            path: files::relative(path).into_owned(),
            line: 0,
            column: 0,
            word,
            base,
            prose: true,
        }
    }

    pub fn at(&self, hit: &Hit) -> bool {
        (hit.base, hit.line, hit.column) == (self.base, Some(self.line), self.column)
            && hit.relative() == self.path
    }
}

fn server(language: Language) -> Option<(&'static str, &'static str)> {
    Some(match language.0 {
        "Rust" => (RA, "rust"),
        "TypeScript" => (TS, "typescript"),
        "TSX" => (TS, "typescriptreact"),
        "JavaScript" => (TS, "javascript"),
        "JSX" => (TS, "javascriptreact"),
        "Python" => (PYTHON, "python"),
        "Go" => ("gopls", "go"),
        "Nix" => (NIX, "nix"),
        "C" => ("clangd", "c"),
        "C++" => ("clangd", "cpp"),
        _ => return None,
    })
}

const TS: &str = "typescript-language-server";
const RA: &str = "rust-analyzer";
const NIX: &str = "nil";
const PYTHON: &str = "basedpyright-langserver";

// Reuse the dialect groups for offline lookups (C/C++ and JS/TS).
pub fn compatible(from: Language, to: Language) -> bool {
    from == to
        || from.ibm_i() && to.ibm_i()
        || matches!((server(from), server(to)), (Some((a, _)), Some((b, _))) if a == b)
}

pub fn supported(language: Language) -> bool {
    server(language).is_some()
}

// Opening a working file starts these, so that the first question doesn't have
// to wait. Other languages and versions from Git may never be asked about.
fn unasked(files: &Files, language: Language) -> bool {
    files.live() && matches!(server(language), Some((RA | TS, _)))
}

// Settings that keep a server from running anything of the project. Python asks
// for them, and the others get them at the start.
fn settings(name: &str, project: &Path, program: &Path) -> Result<(Value, Value)> {
    let mut start = Value::Null;
    let mut asked = Value::Null;
    match name {
        TS if program.file_stem().is_some_and(|name| name == TS) => {
            // It would prefer the one in the project.
            let real = dunce::canonicalize(program)?;
            let beside = |path: &Path| path.join("node_modules/typescript/lib/tsserver.js");
            let global = || {
                let program = dunce::canonicalize(on_path("tsserver")?).ok()?;
                Some(program.parent()?.parent()?.join("lib/tsserver.js"))
            };
            let server = (real.ancestors().map(beside).find(|path| path.is_file()))
                .or_else(|| global().filter(|path| path.is_file() && !path.starts_with(project)))
                .context("typescript-language-server has no TypeScript of its own. Install it with npm install -g typescript, or use Host for this project")?;
            start = json!({"tsserver": {"path": server}});
        }
        PYTHON => {
            // It would run the one in the project to ask where its packages are.
            let path = std::env::var_os("PATH").unwrap_or_default();
            let python = std::env::split_paths(&path)
                .filter(|folder| folder.is_absolute() && !folder.starts_with(project))
                .flat_map(|folder| ["python3", "python"].map(|name| folder.join(name)))
                .find_map(launcher)
                .unwrap_or("no-python".into());
            let mut packages = vec![];
            for name in [".venv", "venv"] {
                let folder = project.join(name);
                packages.push(folder.join("Lib/site-packages"));
                let versions = std::fs::read_dir(folder.join("lib")).into_iter().flatten();
                packages.extend(
                    versions
                        .flatten()
                        .map(|dir| dir.path().join("site-packages")),
                );
            }
            packages.retain(|path| path.is_dir());
            let analysis = json!({"analysis": {"extraPaths": packages}});
            asked = json!({
                "python": {"pythonPath": python},
                "basedpyright": analysis,
                "pyright": analysis,
            });
        }
        _ => {}
    }
    Ok((start, asked))
}

fn executable(name: &str) -> Option<PathBuf> {
    if let Some(program) =
        std::env::var_os("TERCET_LSP_".to_owned() + &name.to_uppercase().replace('-', "_"))
    {
        return Some(program.into());
    }
    if name == TS {
        let tsrs = std::env::var_os("TERCET_LSP_TSRS")
            .map(PathBuf::from)
            .or_else(|| on_path("tsrs"))
            .or_else(|| {
                launcher(dirs::data_local_dir()?.join("tercet/languages/node_modules/.bin/tsrs"))
            });
        if tsrs.is_some() {
            return tsrs;
        }
    }
    let zed = dirs::data_local_dir().map(|dir| dir.join("zed/languages"));
    // Distributions may expose a rustup proxy with no installed component.
    if name == "rust-analyzer"
        && let Some(dir) = &zed
        && let Ok(entries) = std::fs::read_dir(dir.join(name))
        && let Some(p) = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().unwrap_or_default() == std::env::consts::EXE_EXTENSION
                    && p.is_file()
                    && p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("rust-analyzer-")
            })
            .max()
    {
        return Some(p);
    }
    if let Some(program) = on_path(name) {
        return Some(program);
    }
    if name == NIX {
        return on_path("nixd");
    }
    let zed = zed?;
    match name {
        TS => on_path("vtsls").or_else(|| launcher(zed.join("vtsls/node_modules/.bin/vtsls"))),
        PYTHON => launcher(zed.join("basedpyright/node_modules/.bin/basedpyright-langserver")),
        _ => None,
    }
}

pub type Report = Arc<dyn Fn(&str, Option<String>) + Send + Sync>;

struct Progress {
    name: String,
    report: Report,
    starting: bool,
    tasks: Vec<(Value, String, String)>,
    last: Option<String>,
}

impl Progress {
    fn update(&mut self, params: &Value) {
        let token = &params["token"];
        let v = &params["value"];
        match v["kind"].as_str() {
            Some("begin") => {
                self.tasks.retain(|(id, ..)| id != token);
                self.tasks.push((
                    token.clone(),
                    v["title"].as_str().unwrap_or("Loading").to_owned(),
                    String::new(),
                ));
            }
            Some("end") => self.tasks.retain(|(id, ..)| id != token),
            Some("report") => (),
            _ => return,
        }
        if let Some((_, _, detail)) = self.tasks.iter_mut().find(|(id, ..)| id == token) {
            if let Some(n) = v["percentage"].as_u64() {
                *detail = format!("  {n}%");
            } else if let Some(message) = v["message"].as_str() {
                *detail = format!("  ·  {}", message.lines().next().unwrap_or(""));
            }
        }
        self.publish();
    }

    fn publish(&mut self) {
        let status = self
            .tasks
            .last()
            .map(|(_, title, detail)| format!("{title}{detail}"))
            .or_else(|| self.starting.then(|| "Starting".into()));
        if self.last != status {
            (self.report)(&self.name, status.clone());
            self.last = status;
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if self.last.is_some() {
            (self.report)(&self.name, None);
        }
    }
}

// A server can stop reading before a didOpen fits in the pipe. Keep the
// session free to cancel queries and kill the child on shutdown. If we lose
// even one notification, discard that server before asking about its files.
struct Writer {
    tx: mpsc::SyncSender<Value>,
    failed: AtomicBool,
}

impl Writer {
    fn new(mut pipe: ChildStdin) -> Arc<Self> {
        let (tx, rx) = mpsc::sync_channel::<Value>(16);
        std::thread::spawn(move || {
            for message in rx {
                let text = message.to_string();
                if write!(pipe, "Content-Length: {}\r\n\r\n{}", text.len(), text).is_err() {
                    break;
                }
            }
        });
        Arc::new(Self {
            tx,
            failed: AtomicBool::new(false),
        })
    }

    fn send(&self, value: Value) -> Result<()> {
        if self.tx.try_send(value).is_err() {
            self.failed.store(true, Ordering::Relaxed);
            bail!("Language server is not reading requests");
        }
        Ok(())
    }
}

fn read_message(r: &mut impl BufRead) -> Result<Value> {
    let mut len = 0;
    let mut line = String::new();
    loop {
        line.clear();
        ensure!(r.read_line(&mut line)? > 0, "Language server closed stdout");
        if line.trim().is_empty() {
            break;
        }
        if let Some(n) = line.strip_prefix("Content-Length:") {
            len = n.trim().parse()?;
        }
    }
    ensure!((1..=64 << 20).contains(&len), "Invalid message length");
    let mut data = vec![0; len];
    r.read_exact(&mut data)?;
    Ok(serde_json::from_slice(&data)?)
}

enum Incoming {
    Response(Value),
    // Whether the project is loaded, or why it failed to.
    Settled { ready: bool, failed: Option<String> },
}

fn listen(
    mut r: impl BufRead,
    stdin: Weak<Writer>,
    tx: mpsc::Sender<Incoming>,
    mut progress: Progress,
    server: &str,
    settings: Value,
) -> Result<()> {
    loop {
        let v = read_message(&mut r)?;
        match v["method"].as_str() {
            Some("$/progress") => {
                let idle = progress.tasks.is_empty();
                progress.update(&v["params"]);
                // rust-analyzer reports its status instead. nixd evaluates
                // packages, independent of local bindings and their uses.
                if !matches!(server, RA | NIX) && idle != progress.tasks.is_empty() {
                    tx.send(Incoming::Settled {
                        ready: !idle,
                        failed: None,
                    })?;
                }
            }
            Some("experimental/serverStatus") => {
                progress.starting = v["params"]["quiescent"] == false;
                progress.publish();
                let status = &v["params"];
                let reason = || match status["message"].as_str() {
                    Some(message) => format!("{FAILED} · {message}"),
                    None => FAILED.into(),
                };
                tx.send(Incoming::Settled {
                    ready: !progress.starting,
                    failed: (status["health"] == "error").then(reason),
                })?;
            }
            Some(method) if !v["id"].is_null() => {
                let result = if method == "workspace/configuration" {
                    let items = v["params"]["items"].as_array().into_iter().flatten();
                    let section = |item: &Value| item["section"].as_str().unwrap_or("").to_owned();
                    items.map(|item| settings[section(item)].clone()).collect()
                } else {
                    Value::Null
                };
                let stdin = stdin.upgrade().context("Nobody needs this server")?;
                stdin.send(json!({"jsonrpc":"2.0","id":v["id"],"result":result}))?;
            }
            Some(_) => (),
            None => {
                if v["id"] == 1 && server != RA {
                    progress.starting = false;
                    progress.publish();
                }
                tx.send(Incoming::Response(v))?;
            }
        }
    }
}

struct OpenFile {
    language: &'static str,
    uri: String,
    text: String,
    version: i32,
    stamp: Stamp,
}

type Stamp = (u64, Option<SystemTime>);

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    (meta.len(), meta.modified().ok())
}

struct Server {
    name: &'static str,
    process: Running,
    stdin: Arc<Writer>,
    rx: mpsc::Receiver<Incoming>,
    id: u32,
    // Until it replies to initialize.
    starting: Option<Instant>,
    // A server answers early, before it has resolved everything.
    settled: bool,
    // It couldn't load the project, so it finds nothing outside this file.
    failed: Option<String>,
    incremental: bool,
    // The bit that marks a mutable method in semantic tokens.
    mutable: Option<usize>,
    file: Option<OpenFile>,
    used: Instant,
    // Whatever it leaves in its temporary folder goes when it does.
    _temp: Scratch,
    sandbox: Option<sandbox::rust::Kept>,
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(kept) = &self.sandbox {
            kept.stop(&mut self.process.child);
        }
    }
}

impl Server {
    fn start(
        root: &Path,
        name: &'static str,
        program: &Path,
        level: Level,
        report: Report,
    ) -> Result<Self> {
        let host = level == Level::Host;
        ensure!(
            host || !program.starts_with(root),
            "{} is part of the project. It only runs on the level Host",
            program.display()
        );
        let label = program.file_stem().unwrap_or_default().to_string_lossy();
        let temp = Scratch::new()?;
        let (mut init, settings) = match host {
            true => (Value::Null, Value::Null),
            false => settings(name, root, program)?,
        };
        let mut kept = None;
        let mut cmd = crate::command(program);
        if name == RA && level == Level::Sandboxed {
            let setup = sandbox::rust::prepare(root, program)?;
            (cmd, init, kept) = (setup.command, setup.options, Some(setup.kept));
        }
        for name in ["TMPDIR", "TMP", "TEMP"] {
            cmd.env(name, temp.path());
        }
        match name {
            "clangd" => {
                cmd.args([
                    "--background-index=false",
                    "--enable-config=false",
                    "--pch-storage=memory",
                ]);
            }
            RA if host => {
                init = sandbox::rust::options(
                    json!({"buildScripts": {"enable": true}, "targetDir": true}),
                    json!({"enable": true}),
                );
            }
            RA if kept.is_some() => {}
            RA => {
                cmd.env("CARGO_NET_OFFLINE", "true")
                    .envs(Toolchain::find(root).environment());
                init = sandbox::rust::options(
                    json!({"buildScripts": {"enable": false}, "metadataExtraArgs": ["--locked"]}),
                    json!({"enable": false}),
                );
            }
            // nil and nixd speak LSP on stdin by default.
            NIX => {
                if program.file_stem().is_some_and(|s| s != "nixd") {
                    init = json!({"nix":{"flake":{"autoArchive":false, "autoEvalInputs":false, "nixpkgsInputName":null}}});
                }
            }
            "gopls" if host => {}
            "gopls" => {
                // It could start a C compiler with options of the project, or
                // another Go that the project names.
                cmd.env("GOPROXY", "off")
                    .env("CGO_ENABLED", "0")
                    .env("GOTOOLCHAIN", "local");
            }
            TS if label.eq_ignore_ascii_case("tsrs") || label.eq_ignore_ascii_case("tsgo") => {
                cmd.args(["--lsp", "--stdio"]);
            }
            _ => {
                cmd.arg("--stdio");
            }
        }
        cmd.current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut process = Running::start(&mut cmd)?;
        let child = &mut process.child;
        let stdin = Writer::new(child.stdin.take().unwrap());
        // A launcher can leave its server behind. That one ends with its input,
        // which must not stay open for as long as someone reads the output.
        let writer = Arc::downgrade(&stdin);
        let r = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        let mut progress = Progress {
            name: if matches!(name, TS | NIX) {
                label.into_owned()
            } else {
                name.into()
            },
            report,
            starting: true,
            tasks: vec![],
            last: None,
        };
        progress.publish();
        std::thread::spawn(move || {
            let _ = listen(r, writer, tx, progress, name, settings);
        });
        let mut s = Server {
            name,
            process,
            stdin,
            rx,
            id: 0,
            starting: Some(Instant::now()),
            settled: name != RA,
            failed: None,
            incremental: false,
            mutable: None,
            file: None,
            used: Instant::now(),
            _temp: temp,
            sandbox: kept,
        };
        let uri = Url::from_directory_path(root).map_err(|_| anyhow::anyhow!("Invalid root"))?;
        // Windows keeps a program in a sandbox from watching files itself.
        let watched = name == TS || s.sandbox.is_some();
        s.request("initialize", &json!({
            "processId":std::process::id(), "rootUri":uri.as_str(),
            "capabilities":{
                "window":{"workDoneProgress":true},
                "workspace":{
                    "didChangeWatchedFiles":{"dynamicRegistration":watched},
                    "configuration":name==PYTHON
                },
                "experimental":{"serverStatusNotification":true},
                "textDocument":{
                    "documentSymbol":{"hierarchicalDocumentSymbolSupport":true},
                    "definition":{"linkSupport":true},
                    "hover":{"contentFormat":["markdown","plaintext"]},
                    "semanticTokens":{
                        "requests":{"full":true},"formats":["relative"],
                        "tokenTypes":["method"],"tokenModifiers":["mutable"]
                    }
                }
            },
            "workspaceFolders":[{"name":"review","uri":uri.as_str()}],"initializationOptions":init
        }))?;
        Ok(s)
    }

    fn alive(&mut self) -> bool {
        !self.stdin.failed.load(Ordering::Relaxed)
            && matches!(self.process.child.try_wait(), Ok(None))
            && self.starting.is_none_or(|t| t.elapsed() < STARTUP)
    }

    fn stopped(&mut self) -> String {
        let late = (self.starting).is_some_and(|start| start.elapsed() >= STARTUP);
        let what = if late {
            "did not start in time"
        } else {
            "stopped"
        };
        format!("{} {what} · {}", self.name, self.process.stop().1)
    }

    // The start belongs to the project. A question that gives up waiting
    // leaves the server to the next one.
    fn ready(&mut self, cancel: &impl Fn() -> bool) -> Result<()> {
        if self.starting.is_none() {
            return Ok(());
        }
        let result = self.reply(Instant::now() + patience("initialize"), cancel)?;
        if !result["error"].is_null() {
            self.stdin.failed.store(true, Ordering::Relaxed);
            bail!("{}", result["error"]);
        }
        let result = &result["result"]["capabilities"];
        let sync = &result["textDocumentSync"];
        self.incremental = sync == 2 || sync["change"] == 2;
        self.mutable = result
            .pointer("/semanticTokensProvider/legend/tokenModifiers")
            .and_then(Value::as_array)
            .and_then(|names| names.iter().position(|n| n == "mutable"));
        self.starting = None;
        self.notify("initialized", json!({}))
    }

    fn request(&mut self, method: &str, params: &Value) -> Result<()> {
        self.id += 1;
        self.stdin
            .send(json!({"jsonrpc":"2.0","method":method,"params":params,"id":self.id}))
    }

    fn reply(&mut self, end: Instant, cancel: &impl Fn() -> bool) -> Result<Value> {
        loop {
            let v = self.receive(end, cancel)?;
            if v["id"] == self.id {
                return Ok(v);
            }
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.stdin
            .send(json!({"jsonrpc":"2.0","method":method,"params":params}))
    }

    fn receive(&mut self, end: Instant, cancel: &impl Fn() -> bool) -> Result<Value> {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            ensure!(!cancel(), "Cancelled");
            ensure!(!left.is_zero(), "{} did not answer in time", self.name);
            match self.rx.recv_timeout(left.min(Duration::from_millis(32))) {
                Ok(Incoming::Response(v)) => return Ok(v),
                Ok(Incoming::Settled { ready, failed }) => {
                    self.settled = ready;
                    self.failed = failed;
                    return Ok(Value::Null);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(_) => bail!("{}", self.stopped()),
            }
        }
    }

    fn call(&mut self, method: &str, params: Value, cancel: &impl Fn() -> bool) -> Result<Value> {
        let end = Instant::now() + patience(method);
        loop {
            self.request(method, &params)?;
            let v = match self.reply(end, cancel) {
                Ok(v) => v,
                Err(e) => {
                    let _ = self.notify("$/cancelRequest", json!({"id":self.id}));
                    return Err(e);
                }
            };
            // These two ask for the same request again. Something else than this
            // file changed meanwhile, as when the project is still loading.
            if matches!(v["error"]["code"].as_i64(), Some(-32801 | -32802)) {
                continue;
            }
            ensure!(v["error"].is_null(), "{}", v["error"]);
            let mut result = v["result"].clone();
            if let Some(kept) = &self.sandbox {
                rename(&mut result, kept);
            }
            return Ok(result);
        }
    }

    fn settle(&mut self, end: Instant, cancel: &impl Fn() -> bool) -> Result<()> {
        while !self.settled {
            self.receive(end, cancel)?;
        }
        Ok(())
    }

    fn close_file(&mut self) -> Result<()> {
        if let Some(old) = self.file.take() {
            self.notify(
                "textDocument/didClose",
                json!({"textDocument":{"uri":old.uri}}),
            )?;
        }
        Ok(())
    }

    fn open(&mut self, path: &Path, language: &'static str, force: bool) -> Result<()> {
        let inside = self.sandbox.as_ref().and_then(|kept| kept.inside(path));
        let uri = Url::from_file_path(inside.as_deref().unwrap_or(path))
            .map_err(|_| anyhow::anyhow!("Invalid file path"))?
            .to_string();
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file(), "Not a regular file");
        let stamp = stamp(&meta);
        if !force
            && self.file.as_ref().is_some_and(|f| {
                f.uri == uri && f.language == language && f.stamp == stamp && stamp.1.is_some()
            })
        {
            return Ok(());
        }
        let mut text = std::fs::read_to_string(path)?;
        if text.starts_with('\u{feff}') {
            text.remove(0);
        }
        if let Some(f) = self
            .file
            .as_mut()
            .filter(|f| f.uri == uri && f.language == language)
        {
            if f.text == text {
                f.stamp = stamp;
                return Ok(());
            }
            let mut change = json!({"text": text});
            if self.incremental {
                change["range"] =
                    json!({"start":{"line":0,"character":0},"end":end_position(&f.text)});
            }
            let version = f.version + 1;
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument":{"uri":uri,"version":version},"contentChanges":[change]
                }),
            )?;
            self.file = Some(OpenFile {
                language,
                uri,
                text,
                version,
                stamp,
            });
        } else {
            self.close_file()?;
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument":{"uri":uri,"languageId":language,"version":1,"text":text}
                }),
            )?;
            self.file = Some(OpenFile {
                language,
                uri,
                text,
                version: 1,
                stamp,
            });
        }
        Ok(())
    }

    fn query(
        &mut self,
        method: &str,
        line: usize,
        column: usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<Value> {
        let mut params = json!({"textDocument":{"uri":self.file.as_ref().unwrap().uri},"position":{"line":line,"character":column}});
        let references = method == "textDocument/references";
        if references {
            params["context"] = json!({"includeDeclaration":false});
        }
        let end = Instant::now() + patience(method);
        let whole = references || self.name == TS;
        loop {
            let result = self.call(method, params.clone(), cancel)?;
            // During startup rust-analyzer can return nothing and vtsls
            // can resolve to the import itself or a provisional "any" type.
            let empty = result.is_null() || result.as_array().is_some_and(Vec::is_empty);
            if self.settled || !(whole || empty) {
                return Ok(result);
            }
            if whole {
                self.settle(end, cancel)?;
            } else if let Err(e) = self.settle(Instant::now() + RETRY, cancel)
                && (cancel() || Instant::now() >= end)
            {
                return Err(e);
            }
        }
    }
}

// Loading a large Rust project can take over ten seconds. What was asked for
// with a key is worth that wait. It has a spinner and Esc cancels it.
fn patience(method: &str) -> Duration {
    Duration::from_secs(match method {
        "textDocument/references" | "textDocument/definition" => 60,
        _ => 8,
    })
}

// A name can resolve long before the whole project is loaded.
const RETRY: Duration = Duration::from_millis(500);

const FAILED: &str = "The project did not load";

// A cold disk or a busy machine can hold up a server for a long time.
const STARTUP: Duration = Duration::from_secs(60);

// A server can hold gigabytes, but takes a while to load a project again.
const IDLE: Duration = Duration::from_secs(600);

// A server in a sandbox can have other names for files than the window.
fn rename(value: &mut Value, kept: &sandbox::rust::Kept) {
    match value {
        Value::Array(all) => all.iter_mut().for_each(|value| rename(value, kept)),
        Value::Object(fields) => {
            for (name, value) in fields {
                let path = || {
                    let uri = value
                        .as_str()
                        .filter(|_| matches!(&**name, "uri" | "targetUri"))?;
                    let path = Url::parse(uri).ok()?.to_file_path().ok()?;
                    Url::from_file_path(kept.outside(&path)?).ok()
                };
                match path() {
                    Some(uri) => *value = uri.as_str().into(),
                    None => rename(value, kept),
                }
            }
        }
        _ => {}
    }
}

fn end_position(text: &str) -> Value {
    json!({"line":text.matches('\n').count(),"character":text.rsplit('\n').next().unwrap().encode_utf16().count()})
}

// Which files on disk were not those of a version from Git, and as what.
struct Checked {
    version: Arc<Snapshot>,
    at: SystemTime,
    unlike: HashMap<String, Option<Stamp>>,
    // Whether more was written that no server has been told about.
    missed: bool,
}

impl Checked {
    fn new(version: &Arc<Snapshot>, cancel: &impl Fn() -> bool) -> Result<Self> {
        let mut new = Self {
            version: version.clone(),
            at: SystemTime::now(),
            unlike: HashMap::new(),
            missed: false,
        };
        for name in version.unlike_disk(cancel)? {
            let stamp = new.stamp(&name);
            new.unlike.insert(name, stamp);
        }
        Ok(new)
    }

    fn on_disk(&self, name: &str) -> PathBuf {
        self.version.root.join(files::relative(name))
    }

    fn stamp(&self, name: &str) -> Option<Stamp> {
        let meta = self.on_disk(name).symlink_metadata().ok()?;
        Some(stamp(&meta))
    }

    // Whether it still tells about this file without asking Git again.
    fn holds(&self, version: &Arc<Snapshot>, name: &str) -> bool {
        let now = self.stamp(name);
        Arc::ptr_eq(version, &self.version)
            && match self.unlike.get(name) {
                Some(then) => *then == now,
                None => now.is_some_and(|(_, time)| time.is_some_and(|t| t + TICK < self.at)),
            }
    }

    // Only files that differ from the version now, or did then. With each is
    // whether it is new.
    fn written_since(&self, before: Option<&Self>) -> HashMap<PathBuf, bool> {
        let then = |name| before.and_then(|c| c.unlike.get(name));
        before
            .into_iter()
            .flat_map(|c| c.unlike.keys())
            .chain(self.unlike.keys())
            .filter(|name| then(*name) != self.unlike.get(*name))
            .map(|name| {
                let absent = then(name).map_or_else(
                    || self.version.path_key(name, false).is_none(),
                    Option::is_none,
                );
                (self.on_disk(name), absent)
            })
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Question {
    // About this file alone, and not worth starting a server for.
    Here,
    // Leads to other files, so all of them are checked again.
    Elsewhere,
}

pub struct Session {
    root: PathBuf,
    // What the servers know of it, and what they may do there.
    project: PathBuf,
    level: Level,
    /// Instead of what the user has chosen.
    #[cfg(test)]
    pub forced: Option<Level>,
    servers: Vec<Server>,
    failed_start: Option<(&'static str, Instant, String)>,
    checked: Option<Checked>,
    report: Report,
}

impl Session {
    pub fn new(report: Report) -> Self {
        Self {
            root: PathBuf::new(),
            project: PathBuf::new(),
            level: Level::Safe,
            #[cfg(test)]
            forced: None,
            servers: vec![],
            failed_start: None,
            checked: None,
            report,
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new(self.report.clone());
    }

    fn level(&self, project: &Path) -> Level {
        #[cfg(test)]
        if let Some(level) = self.forced {
            return level;
        }
        levels::state(project).level
    }

    /// Why an answer can be missing that is there on another level.
    pub fn held_back(&self, language: Language) -> Option<&'static str> {
        let rust = matches!(server(language), Some((RA, _)));
        (rust && self.level == Level::Safe)
            .then_some("On the level Safe, what macros and build scripts generate is missing")
    }

    /// Lets go of servers that nobody asked lately. Returns how long the next
    /// one still has.
    pub fn retire(&mut self) -> Duration {
        self.servers.retain(|s| s.used.elapsed() < IDLE);
        if self.servers.is_empty() {
            self.checked = None;
        }
        let left = |s: &Server| IDLE.saturating_sub(s.used.elapsed());
        self.servers.iter().map(left).min().unwrap_or(IDLE)
    }

    pub fn changed(&mut self, root: &Path, changes: Changes) -> Result<()> {
        // tsrs relies on the client for file events on some platforms, and a
        // server in a sandbox always does. Reuse the worktree watcher so
        // imported types stay live too.
        if self.root != root {
            return Ok(());
        }
        let Changes::Paths(paths) = changes else {
            // The next check finds what was missed since the last one.
            if let Some(checked) = &mut self.checked {
                checked.missed = true;
                return Ok(());
            }
            // The watcher may have missed arbitrary changes. Rust Analyzer
            // watches its own workspace. clangd can reparse on demand.
            // One that is still starting hasn't read anything yet.
            self.servers.retain_mut(|s| {
                let own = s.name == RA && s.sandbox.is_none();
                own || s.starting.is_some() || s.name == "clangd" && s.close_file().is_ok()
            });
            return Ok(());
        };
        // clangd can keep an old preamble after a header changed on disk.
        // Reopen the source on the next query, preserving the process.
        if let Some(server) = self.servers.iter_mut().find(|s| s.name == "clangd")
            && let Some(file) = &server.file
            && let Ok(path) = Url::parse(&file.uri)?.to_file_path()
            && paths.keys().any(|other| {
                *other != path
                    && other
                        .strip_prefix(root)
                        .is_ok_and(|rel| !rel.starts_with(".git"))
            })
        {
            server.close_file()?;
        }
        let told = |s: &&Server| (s.name == TS || s.sandbox.is_some()) && s.starting.is_none();
        let servers: Vec<_> = self.servers.iter().filter(told).collect();
        if servers.is_empty() {
            return Ok(());
        }
        let files = paths
            .into_iter()
            .filter_map(|(path, created)| {
                if !path.starts_with(root) {
                    return None;
                }
                let uri = Url::from_file_path(&path).ok()?;
                let kind = if !path.exists() {
                    3
                } else if created {
                    1
                } else {
                    2
                };
                Some(json!({"uri":uri.as_str(),"type":kind}))
            })
            .collect::<Vec<_>>();
        if !files.is_empty() {
            for server in servers {
                server.notify("workspace/didChangeWatchedFiles", json!({"changes":&files}))?;
            }
        }
        Ok(())
    }

    // The one answer to whether a server may be asked about a file. What it
    // reads on disk has to be the version on screen.
    fn agree(
        &mut self,
        files: &Files,
        path: &Path,
        language: Language,
        base: bool,
        question: Question,
        cancel: &impl Fn() -> bool,
    ) -> Result<()> {
        let (server, _) = server(language).filter(|_| !base).context("No server")?;
        ensure!(
            !Language::set_aside(&path.to_string_lossy()),
            "This file is not part of the project"
        );
        let running = || {
            self.root == files.root()
                && self.servers.iter().any(|s| s.name == server)
                && self.project == levels::project(files.root(), path)
        };
        ensure!(
            question == Question::Elsewhere || unasked(files, language) || running(),
            "Language server is not running"
        );
        if let Some(s) = files.comparison()
            && s.right.is_some()
        {
            let name = files::display(path).context("Invalid file path")?;
            if question == Question::Elsewhere
                || !self.checked.as_ref().is_some_and(|c| c.holds(s, &name))
            {
                self.check(s, cancel)?;
            }
            let same = (self.checked.as_ref()).is_some_and(|c| !c.unlike.contains_key(&*name));
            ensure!(same, "This version is not on disk");
        } else if self.checked.take_if(|c| c.missed).is_some() {
            // Working files have no version to check against.
            self.changed(files.root(), Changes::All)?;
        }
        Ok(())
    }

    // Nothing watches the disk behind a fixed version. What was written there
    // since the last check only shows against the version checked then.
    fn check(&mut self, s: &Arc<Snapshot>, cancel: &impl Fn() -> bool) -> Result<()> {
        // What was staged then is gone once something else is.
        let moved = |c: &mut Checked| c.version.indexed() && !Arc::ptr_eq(&c.version, s);
        if self.checked.take_if(moved).is_some() {
            self.changed(&s.root, Changes::All)?;
        }
        let last = self.checked.as_ref().map_or(s, |c| &c.version).clone();
        let now = Checked::new(&last, cancel)?;
        let paths = now.written_since(self.checked.as_ref());
        self.checked = Some(now);
        if !paths.is_empty() {
            self.changed(&s.root, Changes::Paths(paths))?;
        }
        if !Arc::ptr_eq(&last, s) {
            self.checked = Some(Checked::new(s, cancel)?);
        }
        Ok(())
    }

    // A place a server names can also be in the version it was asked about.
    // Any other can only open from disk.
    fn place(&self, files: &Files, hit: &mut Hit) {
        hit.disk |= files.comparison().is_none_or(|s| {
            let unlike = |c: &Checked| c.unlike.contains_key(&hit.path);
            s.right.is_some()
                && (self.checked.as_ref().is_some_and(unlike)
                    || s.path_key(&hit.path, false).is_none())
        });
    }

    fn document(
        &mut self,
        root: &Path,
        path: &Path,
        language: Language,
        force: bool,
        cancel: &impl Fn() -> bool,
    ) -> Result<&mut Server> {
        let (name, language) = server(language).context("No server")?;
        let project = levels::project(root, path);
        let level = self.level(&project);
        if (&*self.root, &self.project, self.level) != (root, &project, level) {
            self.servers.clear();
            self.failed_start = None;
            self.root = root.to_owned();
            self.project = project;
            self.level = level;
        }
        let path = root.join(path);
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= 16 << 20,
            "Use snapshot search for large sources"
        );
        let failed_start = &mut self.failed_start;
        self.servers.retain_mut(|s| {
            let alive = s.alive();
            if !alive && s.starting.is_some() {
                *failed_start = Some((s.name, Instant::now(), s.stopped()));
            }
            alive && (matches!(s.name, RA | TS) || s.name == name)
        });
        if !self.servers.iter().any(|s| s.name == name) {
            // Prepare, hover and F12 often arrive together. Do not spend
            // another startup timeout on the same failed executable.
            if let Some((failed, when, reason)) = &self.failed_start
                && name == *failed
                && when.elapsed() < Duration::from_secs(10)
            {
                bail!("{reason}");
            }
            let started = executable(name)
                .with_context(|| format!("{name} is not installed or not on PATH"))
                .and_then(|program| {
                    let report = self.report.clone();
                    Server::start(&self.project, name, &program, self.level, report)
                });
            if let Err(e) = &started {
                self.failed_start = Some((name, Instant::now(), format!("{e:#}")));
            }
            self.servers.push(started?);
        }
        let server = self.servers.iter_mut().find(|s| s.name == name).unwrap();
        server.used = Instant::now();
        server.ready(cancel)?;
        server.open(&path, language, force)?;
        Ok(server)
    }

    pub fn prepare(
        &mut self,
        files: &Files,
        path: &Path,
        language: Language,
        cancel: impl Fn() -> bool,
    ) -> Result<()> {
        ensure!(unasked(files, language), "Nobody asked yet");
        self.agree(files, path, language, false, Question::Here, &cancel)?;
        self.document(files.root(), path, language, true, &cancel)
            .map(|_| ())
    }

    pub fn hover(
        &mut self,
        files: &Files,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<eframe::egui::text::LayoutJob> {
        let contents = self.describe(files, pos, cancel)?;
        hover::render(&contents, pos.language).context("No hover")
    }

    /// The same as the server has it.
    pub fn describe(
        &mut self,
        files: &Files,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<Value> {
        if host::away(files.root()) {
            return crate::ssh::hover(files, pos, &cancel);
        }
        let here = Question::Here;
        self.agree(files, &pos.path, pos.language, pos.base, here, &cancel)?;
        let server = self.document(files.root(), &pos.path, pos.language, false, &cancel)?;
        let mut result = server.query("textDocument/hover", pos.line, pos.column, &cancel)?;
        Ok(result["contents"].take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_servers_and_utf16() {
        assert_eq!(end_position("a\r\n🪶b"), json!({"line":1,"character":3}));
        assert_eq!(end_position("a\n"), json!({"line":1,"character":0}));
        for path in ["x.tsx", "x.mts", "x.cts", "x.jsx", "x.rs"] {
            let folder = Files::Folder(PathBuf::new());
            assert!(unasked(&folder, Language::detect(path, "")));
        }
    }

    // A stand-in that says everything at once, after a slow start.
    #[cfg(unix)]
    #[test]
    fn a_question_neither_ends_a_start_nor_trusts_an_early_empty_answer() -> Result<()> {
        use std::{cell::Cell, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir()?;
        let mut script = String::from("#!/bin/sh\nsleep 0.3\n");
        let progress =
            |kind| json!({"method":"$/progress","params":{"token":1,"value":{"kind":kind}}});
        for message in [
            json!({"id":1,"result":{}}),
            progress("begin"),
            json!({"id":2,"result":[]}),
            progress("end"),
            json!({"id":3,"error":{"code":-32801}}),
            json!({"id":4,"error":{"code":-32801}}),
            json!({"id":5,"error":{"code":-32802}}),
            json!({"id":6,"error":{"code":-32801}}),
            json!({"id":7,"result":["found"]}),
        ] {
            let text = message.to_string();
            let len = text.len();
            script += &format!("printf 'Content-Length: {len}\\r\\n\\r\\n%s' '{text}'\n");
        }
        script += "cat >/dev/null\n";
        let program = dir.path().join("server");
        std::fs::write(&program, script)?;
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o700))?;
        let mut s = Server::start(
            dir.path(),
            "gopls",
            &program,
            Level::Host,
            Arc::new(|_, _| {}),
        )?;
        let asked = Cell::new(0);
        let moved_on = || asked.replace(asked.get() + 1) > 0;
        assert!(s.ready(&moved_on).is_err() && s.alive());
        s.ready(&|| false)?;
        s.open(&program, "go", false)?;
        let found = s.query("textDocument/definition", 0, 0, &|| false)?;
        assert_eq!(found, json!(["found"]));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_server_that_ends_says_why() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let program = dir.path().join("broken");
        std::fs::write(&program, "#!/bin/sh\necho no toolchain >&2\nexit 3\n")?;
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o700))?;
        let mut server = Server::start(
            dir.path(),
            "gopls",
            &program,
            Level::Host,
            Arc::new(|_, _| {}),
        )?;
        let error = server.ready(&|| false).unwrap_err().to_string();
        assert_eq!(error, "gopls stopped · no toolchain (exit status: 3)");
        Ok(())
    }

    // As with the launchers that npm installs on Windows.
    #[cfg(unix)]
    #[test]
    fn a_server_behind_a_launcher_ends_with_it() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let program = dir.path().join("launcher");
        let script = "#!/bin/sh\n(mkdir started; cat >/dev/null; mkdir ended)\n:\n";
        std::fs::write(&program, script)?;
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o700))?;
        let wait_for = |name| {
            let end = Instant::now() + Duration::from_secs(10);
            while !dir.path().join(name).exists() {
                ensure!(Instant::now() < end, "It has not {name}");
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        };
        let server = Server::start(
            dir.path(),
            "gopls",
            &program,
            Level::Host,
            Arc::new(|_, _| {}),
        )?;
        wait_for("started")?;
        drop(server);
        wait_for("ended")
    }

    #[test]
    fn a_server_answers_for_a_commit_where_the_disk_agrees() -> Result<()> {
        use crate::git::{Compare, index};
        use tercet_repo::fixtures::{commit, init};
        let dir = init();
        let root = dir.path();
        for name in ["same.rs", "edited.rs", "gone.rs"] {
            std::fs::write(root.join(name), "one\n")?;
        }
        commit(root);
        let snapshot = index(root, &Compare::commit("HEAD".into()))?;
        std::fs::write(root.join("edited.rs"), "two\n")?;
        std::fs::remove_file(root.join("gone.rs"))?;
        std::fs::write(root.join("new.rs"), "new\n")?;
        // Long enough for these to be older than what is read next.
        std::thread::sleep(2 * TICK);
        let files = Files::Comparison(snapshot);
        let rust = Language::detect("a.rs", "");
        let mut session = Session::new(Arc::new(|_, _| {}));
        // Reading a commit asks neither Git nor a server.
        let pos = Position {
            language: rust,
            path: "same.rs".into(),
            line: 0,
            column: 0,
            word: "one".into(),
            base: false,
            prose: false,
        };
        assert!(session.prepare(&files, &pos.path, rust, || false).is_err());
        assert!(session.hover(&files, &pos, || false).is_err());
        assert!(session.checked.is_none() && session.failed_start.is_none());
        assert!(session.servers.is_empty());
        let mut ask = |name: &str, base| {
            let path = Path::new(name);
            let answer = session.agree(&files, path, rust, base, Question::Elsewhere, &|| false);
            answer.is_ok()
        };
        assert!(ask("same.rs", false));
        assert!(!ask("same.rs", true));
        assert!(!ask("edited.rs", false));
        assert!(!ask("gone.rs", false));
        let on_disk = ["same.rs", "edited.rs", "new.rs"].map(|name| {
            let mut hit = Hit::file(name);
            session.place(&files, &mut hit);
            hit.disk
        });
        assert_eq!(on_disk, [false, true, true]);

        // One check answers for each file until that file is written.
        let holds = |session: &Session, name| {
            let checked = session.checked.as_ref().unwrap();
            checked.holds(files.comparison().unwrap(), name)
        };
        let names = ["same.rs", "edited.rs", "gone.rs"];
        assert_eq!(names.map(|name| holds(&session, name)), [true; 3]);
        // The clock of the files can be behind.
        let same = std::fs::File::options()
            .write(true)
            .open(root.join("same.rs"))?;
        same.set_modified(session.checked.as_ref().unwrap().at - TICK / 2)?;
        assert!(!holds(&session, "same.rs"));
        for name in names {
            std::fs::write(root.join(name), "one\n")?;
        }
        assert_eq!(names.map(|name| holds(&session, name)), [false; 3]);
        let before = session.checked.take().unwrap();
        session.check(files.comparison().unwrap(), &|| false)?;
        let written = session.checked.unwrap().written_since(Some(&before));
        let expected = [("edited.rs", false), ("gone.rs", true)];
        assert_eq!(written, expected.map(|(n, new)| (root.join(n), new)).into());
        Ok(())
    }

    #[test]
    fn nested_progress_restores_earlier_task_and_clears() {
        let (tx, rx) = mpsc::channel();
        let mut p = Progress {
            name: "test".into(),
            report: Arc::new(move |_, v| tx.send(v).unwrap()),
            starting: false,
            tasks: vec![],
            last: None,
        };
        p.update(&json!({"token":"a","value":{"kind":"begin","title":"Indexing"}}));
        p.update(&json!({"token":"a","value":{"kind":"report","percentage":37}}));
        p.update(&json!({"token":1,"value":{"kind":"begin","title":"Reading"}}));
        p.update(&json!({"token":1,"value":{"kind":"end"}}));
        p.update(&json!({"token":"a","value":{"kind":"end"}}));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [
                Some("Indexing".into()),
                Some("Indexing  37%".into()),
                Some("Reading".into()),
                Some("Indexing  37%".into()),
                None
            ]
        );
    }
}
