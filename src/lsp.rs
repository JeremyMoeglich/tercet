//! Local language servers for the working tree. A worker owns the processes.
//! Their readers also handle server requests and progress while the UI is idle.
use crate::{git::Snapshot, language::Language, search::Hit};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    pub language: Language,
    pub path: String,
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
        "C" => ("clangd", "c"),
        "C++" => ("clangd", "cpp"),
        _ => return None,
    })
}

// npm installs Windows language servers as .cmd launchers alongside a
// Unix shell script of the same name. Only choose a native launcher.
fn launcher(path: PathBuf) -> Option<PathBuf> {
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

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| launcher(dir.join(name)))
}

const TS: &str = "typescript-language-server";
const RA: &str = "rust-analyzer";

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

fn send(stdin: &Mutex<ChildStdin>, data: Value) -> Result<()> {
    let text = data.to_string();
    let mut pipe = stdin.lock().unwrap();
    write!(pipe, "Content-Length: {}\r\n\r\n{}", text.len(), text)?;
    pipe.flush()?;
    Ok(())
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
}

fn listen(
    mut r: impl BufRead,
    stdin: std::sync::Weak<Mutex<ChildStdin>>,
    tx: mpsc::Sender<Incoming>,
    mut progress: Progress,
    rust: bool,
) -> Result<()> {
    loop {
        let v = read_message(&mut r)?;
        let Some(stdin) = stdin.upgrade() else { break };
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
                send(
                    &stdin,
                    json!({"jsonrpc":"2.0","id":v["id"],"result":result}),
                )?;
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
    Ok(())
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
    stdin: Arc<Mutex<ChildStdin>>,
    rx: mpsc::Receiver<Incoming>,
    id: u32,
    indexing: bool,
    incremental: bool,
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
        let stdin = Arc::new(Mutex::new(child.stdin.take().unwrap()));
        let writer = Arc::downgrade(&stdin);
        let r = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        let mut progress = Progress {
            name: if name == TS {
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
            incremental: false,
            file: None,
        };
        let uri = Url::from_directory_path(root).map_err(|_| anyhow::anyhow!("Invalid root"))?;
        let init = if name == RA {
            json!({
                "cargo":{"buildScripts":{"enable":false},"metadataExtraArgs":["--locked"]},
                "procMacro":{"enable":false},"checkOnSave":false,"diagnostics":{"enable":false},
                "hover":{"memoryLayout":{"enable":false},"dropGlue":{"enable":false},"links":{"enable":false}}
            })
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
                    "definition":{"linkSupport":true},
                    "hover":{"contentFormat":["markdown","plaintext"]}
                }
            },
            "workspaceFolders":[{"name":"review","uri":uri.as_str()}],"initializationOptions":init
        }), cancel)?;
        let sync = &result["capabilities"]["textDocumentSync"];
        s.incremental = sync == 2 || sync["change"] == 2;
        s.notify("initialized", json!({}))?;
        Ok(s)
    }

    fn notify(&self, method: &str, params: Value) -> Result<()> {
        send(
            &self.stdin,
            json!({"jsonrpc":"2.0","method":method,"params":params}),
        )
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
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(_) => bail!("Language server stopped"),
            }
        }
    }

    fn call(&mut self, method: &str, params: Value, cancel: &impl Fn() -> bool) -> Result<Value> {
        let end = Instant::now() + Duration::from_secs(8);
        for attempt in 0..3 {
            ensure!(!cancel(), "Cancelled");
            self.id += 1;
            send(
                &self.stdin,
                json!({"jsonrpc":"2.0","method":method,"params":params,"id":self.id}),
            )?;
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
        let text = std::fs::read_to_string(path)?;
        if let Some(f) = self
            .file
            .as_mut()
            .filter(|f| f.uri == uri && f.language == language)
        {
            f.stamp = stamp;
            if f.text == text {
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
            if let Some(old) = self.file.take() {
                self.notify(
                    "textDocument/didClose",
                    json!({"textDocument":{"uri":old.uri}}),
                )?;
            }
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
        let params = json!({"textDocument":{"uri":self.file.as_ref().unwrap().uri},"position":{"line":line,"character":column}});
        let result = self.call(method, params.clone(), cancel)?;
        // During startup rust-analyzer can return nothing and vtsls
        // can resolve to the import itself or a provisional "any" type.
        if self.indexing
            && (self.name == TS || result.is_null() || result.as_array().is_some_and(Vec::is_empty))
        {
            let end = Instant::now() + Duration::from_secs(8);
            while self.indexing {
                self.receive(end, cancel)?;
            }
            return self.call(method, params, cancel);
        }
        Ok(result)
    }
}

fn end_position(text: &str) -> Value {
    json!({"line":text.matches('\n').count(),"character":text.rsplit('\n').next().unwrap().encode_utf16().count()})
}

pub struct Session {
    root: PathBuf,
    servers: Vec<Server>,
    report: Report,
}

impl Session {
    pub fn new(report: Report) -> Self {
        Self {
            root: PathBuf::new(),
            servers: vec![],
            report,
        }
    }

    pub fn clear(&mut self) {
        self.servers.clear();
    }

    pub fn changed(&mut self, root: &Path, changes: crate::watch::Changes) -> Result<()> {
        // tsrs relies on the client for file events on some platforms. Reuse
        // the worktree watcher so imported types stay live too.
        if self.root != root {
            return Ok(());
        }
        let crate::watch::Changes::Paths(paths) = changes else {
            self.servers.retain(|s| s.name != TS);
            return Ok(());
        };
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
        s: &Snapshot,
        path: &str,
        language: Language,
        force: bool,
        cancel: &impl Fn() -> bool,
    ) -> Result<&mut Server> {
        ensure!(s.right.is_none(), "Historical source");
        let (name, language) = server(language).context("No server")?;
        if self.root != s.root {
            self.clear();
            self.root.clone_from(&s.root);
        }
        let path = s.root.join(path);
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= 16 << 20,
            "Use snapshot search for large sources"
        );
        self.servers.retain_mut(|s| {
            (matches!(s.name, RA | TS) || s.name == name) && matches!(s.child.try_wait(), Ok(None))
        });
        if !self.servers.iter().any(|s| s.name == name) {
            self.servers
                .push(Server::start(&s.root, name, self.report.clone(), cancel)?);
        }
        let server = self.servers.iter_mut().find(|s| s.name == name).unwrap();
        server.open(&path, language, force)?;
        Ok(server)
    }

    pub fn prepare(
        &mut self,
        s: &Snapshot,
        path: &str,
        language: Language,
        cancel: impl Fn() -> bool,
    ) -> Result<()> {
        self.document(s, path, language, true, &cancel).map(|_| ())
    }

    pub fn hover(
        &mut self,
        s: &Snapshot,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<String> {
        ensure!(!pos.base, "Historical source");
        let server = self.document(s, &pos.path, pos.language, false, &cancel)?;
        let result = server.query("textDocument/hover", pos.line, pos.column, &cancel)?;
        hover_text(&result["contents"]).context("No hover")
    }

    pub fn lookup(
        &mut self,
        s: &Snapshot,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<Hit> {
        ensure!(!pos.base, "Historical source");
        let server = self.document(s, &pos.path, pos.language, false, &cancel)?;
        let mut target = (pos.line, pos.column);
        for attempt in 0..2 {
            let v = server.query("textDocument/definition", target.0, target.1, &cancel)?;
            let locations = v
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(&v));
            let mut import = None;
            for loc in locations {
                let Some(path) = loc["targetUri"]
                    .as_str()
                    .or(loc["uri"].as_str())
                    .and_then(|u| Url::parse(u).ok()?.to_file_path().ok())
                else {
                    continue;
                };
                let Ok(rel) = path.strip_prefix(&s.root) else {
                    continue;
                };
                let Some(start) = loc
                    .pointer("/targetSelectionRange/start")
                    .or_else(|| loc.pointer("/range/start"))
                else {
                    continue;
                };
                let line = start["line"].as_u64().unwrap_or(0) as usize;
                if attempt == 0
                    && server.name == TS
                    && rel == Path::new(&pos.path)
                    && line != pos.line
                    && server
                        .file
                        .as_ref()
                        .unwrap()
                        .text
                        .lines()
                        .nth(line)
                        .is_some_and(|l| l.trim_start().starts_with("import "))
                {
                    import = Some((line, start["character"].as_u64().unwrap_or(0) as usize));
                    continue;
                }
                return Ok(Hit {
                    line: Some(line),
                    column: start["character"].as_u64().unwrap_or(0) as usize,
                    ..Hit::file(
                        rel.iter()
                            .map(|c| c.to_string_lossy())
                            .collect::<Vec<_>>()
                            .join("/"),
                    )
                });
            }
            // Some TS servers resolve to the import first. Follow it immediately.
            target = import.context("No local definition")?;
        }
        bail!("No local definition")
    }
}

// MarkupContent and MarkedString can both carry fenced signatures. Treat
// documentation as inert text and keep the tooltip small even for huge types.
fn hover_text(contents: &Value) -> Option<String> {
    let parts = contents
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(contents));
    let mut out = String::new();
    for part in parts {
        let Some(text) = part.as_str().or(part["value"].as_str()) else {
            continue;
        };
        for line in text.lines() {
            let line = line.trim_end();
            if line.trim_start().starts_with("```") || line.trim() == "---" || line.is_empty() {
                continue;
            }
            if out.lines().count() >= 8 {
                out.push('…');
                return Some(out);
            }
            if out.len() + line.len() > 640 {
                out.push_str(
                    &line
                        .chars()
                        .take(640usize.saturating_sub(out.len()).min(120))
                        .collect::<String>(),
                );
                out.push('…');
                return Some(out);
            }
            out.push_str(line);
            out.push('\n');
        }
    }
    (!out.is_empty()).then(|| out.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_and_utf16() {
        let v = json!({"kind":"markdown","value":"\n```typescript\nconst count: number\n```\n\n---\n\nItems"});
        assert_eq!(
            hover_text(&v).as_deref(),
            Some("const count: number\nItems")
        );
        assert_eq!(
            hover_text(&json!([{"language":"rust","value":"let a: i32"},"Docs"])).as_deref(),
            Some("let a: i32\nDocs")
        );
        assert_eq!(hover_text(&Value::Null), None);
        assert!(hover_text(&json!("🪶".repeat(900))).unwrap().ends_with('…'));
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
