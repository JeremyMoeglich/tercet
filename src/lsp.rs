// One lazy local server. No source files or workspace settings are written.
use crate::{document::extension, git::Snapshot, search::Hit};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use url::Url;

pub struct Position {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub word: String,
    pub base: bool,
}
fn server(ext: &str) -> Option<(&'static str, &'static str)> {
    Some(match ext {
        "rs" => ("rust-analyzer", "rust"),
        "ts" => ("typescript-language-server", "typescript"),
        "tsx" => ("typescript-language-server", "typescriptreact"),
        "js" | "mjs" | "cjs" => ("typescript-language-server", "javascript"),
        "jsx" => ("typescript-language-server", "javascriptreact"),
        "py" => ("basedpyright-langserver", "python"),
        "go" => ("gopls", "go"),
        "c" => ("clangd", "c"),
        "cpp" | "cc" | "h" | "hpp" | "cxx" => ("clangd", "cpp"),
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

fn executable(name: &str) -> PathBuf {
    if let Some(program) =
        std::env::var_os("TERCET_LSP_".to_owned() + &name.to_uppercase().replace('-', "_"))
    {
        return program.into();
    }
    let zed = dirs::data_local_dir()
        .unwrap_or_default()
        .join("zed/languages");
    // Distributions may expose a rustup proxy with no installed component.
    if name == "rust-analyzer"
        && let Ok(entries) = std::fs::read_dir(zed.join(name))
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
        return p;
    }
    if let Some(path) = std::env::var_os("PATH")
        && let Some(program) = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .find_map(|dir| launcher(dir.join(name)))
    {
        return program;
    }
    let fallback = match name {
        "typescript-language-server" => zed.join("vtsls/node_modules/.bin/vtsls"),
        "basedpyright-langserver" => {
            zed.join("basedpyright/node_modules/.bin/basedpyright-langserver")
        }
        _ => return name.into(),
    };
    launcher(fallback).unwrap_or_else(|| name.into())
}

pub struct Server {
    root: PathBuf,
    name: String,
    child: Child,
    rx: mpsc::Receiver<Value>,
    id: u32,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start(root: &Path, name: &str) -> Result<Self> {
        let mut cmd = crate::command(executable(name));
        match name {
            "clangd" => {
                cmd.args(["--background-index=false", "--enable-config=false"]);
            }
            "rust-analyzer" => {
                cmd.env("CARGO_NET_OFFLINE", "true");
            }
            "gopls" => {
                cmd.env("GOPROXY", "off");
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
        let mut r = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or_default() == 0 {
                        return;
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(n) = line.strip_prefix("Content-Length:") {
                        len = n.trim().parse().unwrap_or_default();
                    }
                }
                if len == 0 || len > 64 << 20 {
                    return;
                }
                let mut data = vec![0; len];
                if r.read_exact(&mut data).is_err() {
                    return;
                }
                if let Ok(v) = serde_json::from_slice(&data)
                    && tx.send(v).is_err()
                {
                    return;
                }
            }
        });
        let mut s = Server {
            root: root.into(),
            name: name.into(),
            child,
            rx,
            id: 0,
        };
        let uri = Url::from_directory_path(root).unwrap().to_string();
        let init = if name == "rust-analyzer" {
            json!({"cargo":{"buildScripts":{"enable":false},"extraArgs":["--locked"]},"procMacro":{"enable":false},"checkOnSave":false,"diagnostics":{"enable":false}})
        } else {
            Value::Null
        };
        s.call("initialize",json!({"processId":std::process::id(),"rootUri":uri,"capabilities":{"textDocument":{"definition":{"linkSupport":true}}},"workspaceFolders":[{"name":"review","uri":uri}],"initializationOptions":init}))?;
        s.notify("initialized", json!({}))?;
        Ok(s)
    }
    fn send(&mut self, data: Value) -> Result<()> {
        let text = data.to_string();
        let stdin = self.child.stdin.as_mut().unwrap();
        write!(stdin, "Content-Length: {}\r\n\r\n{}", text.len(), text)?;
        stdin.flush()?;
        Ok(())
    }
    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params}))
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params,"id":self.id}))?;
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            let v = self
                .rx
                .recv_timeout(end.saturating_duration_since(Instant::now()))?;
            if !v["method"].is_null() {
                if !v["id"].is_null() {
                    let result = if v["method"] == "workspace/configuration" {
                        Value::Array(vec![
                            Value::Null;
                            v["params"]["items"].as_array().map_or(0, Vec::len)
                        ])
                    } else {
                        Value::Null
                    };
                    self.send(json!({"jsonrpc":"2.0","id":v["id"],"result":result}))?;
                }
            } else if v["id"] == self.id {
                if !v["error"].is_null() {
                    bail!("{}", v["error"])
                }
                return Ok(v["result"].clone());
            }
        }
    }
}
pub fn lookup(
    slot: &mut Option<Server>,
    s: &Snapshot,
    pos: &Position,
    cancel: impl Fn() -> bool,
) -> Result<Hit> {
    ensure!(!pos.base && s.right.is_none(), "Historical source");
    let (name, language) = server(&extension(&pos.path)).context("No server")?;
    if slot
        .as_ref()
        .is_none_or(|x| x.root != s.root || x.name != name)
    {
        *slot = Some(Server::start(&s.root, name)?);
    }
    let server = slot.as_mut().unwrap();
    let path = s.root.join(&pos.path);
    ensure!(!path.is_symlink(), "Symlink");
    let uri = Url::from_file_path(&path).unwrap().to_string();
    let text = std::fs::read_to_string(path)?;
    server.notify(
        "textDocument/didOpen",
        json!({"textDocument":{"uri":uri,"languageId":language,"version":1,"text":text}}),
    )?;
    let mut found = None;
    let mut target = (pos.line, pos.column);
    // Servers often acknowledge initialization before parsing the first file.
    for delay in [0, 140, 350, 700, 900, 1200] {
        std::thread::sleep(Duration::from_millis(delay));
        if cancel() {
            break;
        }
        let result = server.call(
            "textDocument/definition",
            json!({"textDocument":{"uri":uri},"position":{"line":target.0,"character":target.1}}),
        );
        if result.is_err() {
            break;
        }
        if let Ok(v) = result {
            let loc = if v.is_array() { &v[0] } else { &v };
            if let Some(url) = loc["uri"].as_str().or(loc["targetUri"].as_str()) {
                let path = Url::parse(url)?.to_file_path().ok().context("Not local")?;
                if let Ok(rel) = path.strip_prefix(&s.root) {
                    let line = loc
                        .pointer("/range/start/line")
                        .or_else(|| loc.pointer("/targetSelectionRange/start/line"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    // vtsls can first return the local import binding. Follow it once.
                    if name == "typescript-language-server"
                        && rel == Path::new(&pos.path)
                        && text
                            .lines()
                            .nth(line as usize)
                            .is_some_and(|l| l.trim_start().starts_with("import "))
                        && target.0 != line as usize
                    {
                        target = (
                            line as usize,
                            loc.pointer("/targetSelectionRange/start/character")
                                .or_else(|| loc.pointer("/range/start/character"))
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as usize,
                        );
                        continue;
                    }
                    found = Some(Hit {
                        line: Some(line as usize),
                        ..Hit::file(
                            rel.iter()
                                .map(|c| c.to_string_lossy())
                                .collect::<Vec<_>>()
                                .join("/"),
                        )
                    });
                    break;
                }
            }
        }
    }
    server.notify("textDocument/didClose", json!({"textDocument":{"uri":uri}}))?;
    found.context("No local definition")
}
