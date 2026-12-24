//! Local language servers for the working tree. A worker owns the processes.
//! Their readers also handle server requests and progress while the UI is idle.
mod hover;
mod navigation;
mod symbols;
mod uses;
use crate::language::Language;
use crate::process::{launcher, on_path};
use anyhow::{Context, Result, bail, ensure};
pub use navigation::Target;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
pub use symbols::Outline;
use url::Url;
pub use uses::{Use, Uses};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub language: Language,
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub word: String,
    pub base: bool,
}
fn server(language: Language) -> Option<(&'static str, &'static str)> {
    Some(match language.0 {
        "Rust" => (RA, "rust"),
        "TypeScript" => (TS, "typescript"),
        "TSX" => (TS, "typescriptreact"),
        "JavaScript" => (TS, "javascript"),
        "JSX" => (TS, "javascriptreact"),
        "Python" => ("basedpyright-langserver", "python"),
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

// Reuse the dialect groups for offline lookups (C/C++ and JS/TS).
// Plain text has no reliable language information.
pub fn compatible(from: Language, to: Language) -> bool {
    from == to
        || from == Language::PLAIN
        || matches!((server(from), server(to)), (Some((a, _)), Some((b, _))) if a == b)
}

pub fn supported(language: Language) -> bool {
    server(language).is_some()
}

pub fn primary(language: Language) -> bool {
    matches!(server(language), Some((RA | TS, _)))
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
        "basedpyright-langserver" => {
            launcher(zed.join("basedpyright/node_modules/.bin/basedpyright-langserver"))
        }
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
                *detail = format!(
                    "  ·  {}",
                    message
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(80)
                        .collect::<String>()
                );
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
    Indexing(bool),
    Settled { ready: bool, failed: bool },
}

fn listen(
    mut r: impl BufRead,
    stdin: Arc<Writer>,
    tx: mpsc::Sender<Incoming>,
    mut progress: Progress,
    rust: bool,
) -> Result<()> {
    loop {
        let v = read_message(&mut r)?;
        match v["method"].as_str() {
            Some("$/progress") => {
                let idle = progress.tasks.is_empty();
                progress.update(&v["params"]);
                if !rust && idle != progress.tasks.is_empty() {
                    tx.send(Incoming::Indexing(!progress.tasks.is_empty()))?;
                }
                // rust-analyzer can answer local queries as soon as the
                // source roots are loaded, before the larger indexing pass.
                if rust
                    && v["params"]["token"] == "rustAnalyzer/Roots Scanned"
                    && v["params"]["value"]["kind"] == "end"
                {
                    tx.send(Incoming::Indexing(false))?;
                }
            }
            Some("experimental/serverStatus") => {
                progress.starting = v["params"]["quiescent"] == false;
                progress.publish();
                tx.send(Incoming::Indexing(progress.starting))?;
                tx.send(Incoming::Settled {
                    ready: !progress.starting,
                    failed: v["params"]["health"] == "error",
                })?;
            }
            Some(method) if !v["id"].is_null() => {
                let result = if method == "workspace/configuration" {
                    Value::Array(vec![
                        Value::Null;
                        v["params"]["items"].as_array().map_or(0, Vec::len)
                    ])
                } else {
                    Value::Null
                };
                stdin.send(json!({"jsonrpc":"2.0","id":v["id"],"result":result}))?;
            }
            Some(_) => (),
            None => {
                if v["id"] == 1 && !rust {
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
    stamp: (u64, Option<std::time::SystemTime>),
}

struct Server {
    name: &'static str,
    child: Child,
    stdin: Arc<Writer>,
    rx: mpsc::Receiver<Incoming>,
    id: u32,
    indexing: bool,
    // rust-analyzer answers early, before it has resolved everything.
    settled: bool,
    // It couldn't load the project, so it finds nothing outside this file.
    failed: bool,
    incremental: bool,
    // The bit that marks a mutable method in semantic tokens.
    mutable: Option<usize>,
    file: Option<OpenFile>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(
        root: &Path,
        name: &'static str,
        report: Report,
        cancel: &impl Fn() -> bool,
    ) -> Result<Self> {
        let program = executable(name).context("No installed server")?;
        let label = program.file_stem().unwrap_or_default().to_string_lossy();
        let mut cmd = crate::command(&program);
        match name {
            "clangd" => {
                cmd.args(["--background-index=false", "--enable-config=false"]);
            }
            RA => {
                cmd.env("CARGO_NET_OFFLINE", "true");
            }
            NIX => {} // nil and nixd speak LSP on stdin by default.
            "gopls" => {
                cmd.env("GOPROXY", "off");
            }
            TS if label.eq_ignore_ascii_case("tsrs") || label.eq_ignore_ascii_case("tsgo") => {
                cmd.args(["--lsp", "--stdio"]);
            }
            _ => {
                cmd.arg("--stdio");
            }
        }
        let mut child = cmd
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = Writer::new(child.stdin.take().unwrap());
        let writer = stdin.clone();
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
            let _ = listen(r, writer, tx, progress, name == RA);
        });
        let mut s = Server {
            name,
            child,
            stdin,
            rx,
            id: 0,
            indexing: false,
            settled: name != RA,
            failed: false,
            incremental: false,
            mutable: None,
            file: None,
        };
        let uri = Url::from_directory_path(root).map_err(|_| anyhow::anyhow!("Invalid root"))?;
        let init = if name == RA {
            json!({
                "cargo":{"buildScripts":{"enable":false},"metadataExtraArgs":["--locked"]},
                "procMacro":{"enable":false},"checkOnSave":false,"diagnostics":{"enable":false},
                "hover":{"memoryLayout":{"enable":false},"dropGlue":{"enable":false},"links":{"enable":false}}
            })
        } else if name == NIX && program.file_stem().is_some_and(|s| s != "nixd") {
            json!({"nix":{"flake":{"autoArchive":false, "autoEvalInputs":false, "nixpkgsInputName":null}}})
        } else {
            Value::Null
        };
        let result = s.call("initialize",json!({
            "processId":std::process::id(), "rootUri":uri.as_str(),
            "capabilities":{
                "window":{"workDoneProgress":true},
                "workspace":{"didChangeWatchedFiles":{"dynamicRegistration":name==TS}},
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
        }), cancel)?;
        let sync = &result["capabilities"]["textDocumentSync"];
        s.incremental = sync == 2 || sync["change"] == 2;
        s.mutable = result
            .pointer("/capabilities/semanticTokensProvider/legend/tokenModifiers")
            .and_then(Value::as_array)
            .and_then(|names| names.iter().position(|n| n == "mutable"));
        s.notify("initialized", json!({}))?;
        Ok(s)
    }

    fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.stdin
            .send(json!({"jsonrpc":"2.0","method":method,"params":params}))
    }

    fn receive(&mut self, end: Instant, cancel: &impl Fn() -> bool) -> Result<Value> {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || cancel() {
                let _ = self.notify("$/cancelRequest", json!({"id":self.id}));
                bail!("Cancelled or timed out")
            }
            match self.rx.recv_timeout(left.min(Duration::from_millis(32))) {
                Ok(Incoming::Response(v)) => return Ok(v),
                Ok(Incoming::Indexing(active)) => {
                    self.indexing = active;
                    return Ok(Value::Null);
                }
                Ok(Incoming::Settled { ready, failed }) => {
                    self.settled = ready;
                    self.failed = failed;
                    return Ok(Value::Null);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(_) => bail!("Language server stopped"),
            }
        }
    }

    fn call(&mut self, method: &str, params: Value, cancel: &impl Fn() -> bool) -> Result<Value> {
        let end = Instant::now() + patience(method);
        for attempt in 0..3 {
            ensure!(!cancel(), "Cancelled");
            self.id += 1;
            self.stdin
                .send(json!({"jsonrpc":"2.0","method":method,"params":params,"id":self.id}))?;
            loop {
                let v = self.receive(end, cancel)?;
                if v["id"] != self.id {
                    continue;
                }
                // Rust's initial project reload can invalidate a request
                // already in flight, even when the file itself didn't change.
                if method != "initialize"
                    && attempt < 2
                    && matches!(v["error"]["code"].as_i64(), Some(-32801 | -32802))
                {
                    break;
                }
                ensure!(v["error"].is_null(), "{}", v["error"]);
                return Ok(v["result"].clone());
            }
        }
        bail!("Language server busy")
    }

    fn settle(&mut self, cancel: &impl Fn() -> bool) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(60);
        while !self.settled {
            self.receive(end, cancel)?;
        }
        ensure!(!self.failed, "The project did not load");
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
        let uri = Url::from_file_path(path)
            .map_err(|_| anyhow::anyhow!("Invalid file path"))?
            .to_string();
        let meta = path.symlink_metadata()?;
        ensure!(meta.is_file(), "Not a regular file");
        let stamp = (meta.len(), meta.modified().ok());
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
        let result = self.call(method, params.clone(), cancel)?;
        // During startup rust-analyzer can return nothing and vtsls
        // can resolve to the import itself or a provisional "any" type.
        // nixd reports package evaluation as progress, independent
        // of local bindings and their references.
        if self.indexing
            && self.name != NIX
            && (references
                || self.name == TS
                || result.is_null()
                || result.as_array().is_some_and(Vec::is_empty))
        {
            let end = Instant::now() + patience(method);
            while self.indexing {
                self.receive(end, cancel)?;
            }
            return self.call(method, params, cancel);
        }
        Ok(result)
    }
}

// The first search in a large Rust project can take over ten seconds. It has
// a spinner and Esc cancels it, unlike a hover or a jump.
fn patience(method: &str) -> Duration {
    Duration::from_secs(if method == "textDocument/references" {
        60
    } else {
        8
    })
}

fn end_position(text: &str) -> Value {
    json!({"line":text.matches('\n').count(),"character":text.rsplit('\n').next().unwrap().encode_utf16().count()})
}

pub struct Session {
    root: PathBuf,
    servers: Vec<Server>,
    failed_start: Option<(&'static str, Instant)>,
    report: Report,
}

impl Session {
    pub fn new(report: Report) -> Self {
        Self {
            root: PathBuf::new(),
            servers: vec![],
            failed_start: None,
            report,
        }
    }

    pub fn clear(&mut self) {
        self.servers.clear();
        self.failed_start = None;
    }

    pub fn changed(&mut self, root: &Path, changes: crate::watch::Changes) -> Result<()> {
        // tsrs relies on the client for file events on some platforms. Reuse
        // the worktree watcher so imported types stay live too.
        if self.root != root {
            return Ok(());
        }
        let crate::watch::Changes::Paths(paths) = changes else {
            // The watcher may have missed arbitrary changes. Rust Analyzer
            // watches its own workspace. clangd can reparse on demand.
            self.servers
                .retain_mut(|s| s.name == RA || s.name == "clangd" && s.close_file().is_ok());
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
        let Some(server) = self.servers.iter().find(|s| s.name == TS) else {
            return Ok(());
        };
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
            server.notify("workspace/didChangeWatchedFiles", json!({"changes":files}))?;
        }
        Ok(())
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
        if self.root != root {
            self.clear();
            self.root = root.to_owned();
        }
        let path = root.join(path);
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= 16 << 20,
            "Use snapshot search for large sources"
        );
        self.servers.retain_mut(|s| {
            (matches!(s.name, RA | TS) || s.name == name)
                && !s.stdin.failed.load(Ordering::Relaxed)
                && matches!(s.child.try_wait(), Ok(None))
        });
        if !self.servers.iter().any(|s| s.name == name) {
            // Prepare, hover and F12 often arrive together. Do not spend
            // another startup timeout on the same failed executable.
            if let Some((failed, when)) = self.failed_start
                && name == failed
                && when.elapsed() < Duration::from_secs(10)
            {
                bail!("Language server failed to start");
            }
            let started = Server::start(root, name, self.report.clone(), cancel);
            if started.is_err() && !cancel() {
                self.failed_start = Some((name, Instant::now()));
            }
            self.servers.push(started?);
        }
        let server = self.servers.iter_mut().find(|s| s.name == name).unwrap();
        server.open(&path, language, force)?;
        Ok(server)
    }

    pub fn prepare(
        &mut self,
        root: &Path,
        path: &Path,
        language: Language,
        cancel: impl Fn() -> bool,
    ) -> Result<()> {
        self.document(root, path, language, true, &cancel)
            .map(|_| ())
    }

    pub fn hover(
        &mut self,
        root: &Path,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<eframe::egui::text::LayoutJob> {
        ensure!(!pos.base, "Historical source");
        // Auxiliary servers start only on an explicit navigation request.
        if !primary(pos.language) {
            let (name, _) = server(pos.language).context("No server")?;
            ensure!(
                self.root == root && self.servers.iter().any(|s| s.name == name),
                "Language server is not running"
            );
        }
        let server = self.document(root, &pos.path, pos.language, false, &cancel)?;
        let result = server.query("textDocument/hover", pos.line, pos.column, &cancel)?;
        hover::render(&result["contents"], pos.language).context("No hover")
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
            assert!(primary(Language::detect(path, "")));
        }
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
