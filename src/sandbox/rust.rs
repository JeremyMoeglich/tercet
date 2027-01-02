//! rust-analyzer in two sandboxes. The first has network, as Cargo downloads
//! what is missing, and none of the user's logins. It only reads the project.
//! Macros and build scripts are code of the project and run in the second,
//! which has no network.
use super::{
    Changes, Layer, Sandbox, executable,
    relay::{self, Relay, Request},
};
use crate::{
    process::{self, launcher, on_path},
    scratch::Scratch,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, ExitStatus, Stdio},
};

pub const COLLECT: &str = "--collect-build";
const BUILD: &str = "build";
/// Has Cargo write it there instead of in the project.
const LOCK: &str = "CARGO_RESOLVER_LOCKFILE_PATH";

/// What the user has installed. A project can name a compiler, a wrapper for it
/// or a whole toolchain of its own.
pub struct Toolchain {
    /// Its name, if rustup has it.
    name: Option<OsString>,
    cargo: Option<PathBuf>,
    rustc: Option<PathBuf>,
    rustup: Option<PathBuf>,
}

fn said(command: &mut Command) -> Option<PathBuf> {
    let output = command
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim_end_matches(['\r', '\n']).into())
}

impl Toolchain {
    /// The one that the project asks for, as long as it is installed.
    pub fn find(root: &Path) -> Self {
        let [cargo, rustc, rustup] = ["cargo", "rustc", "rustup"].map(on_path);
        let Some(rustup) = rustup else {
            return Self {
                name: None,
                cargo,
                rustc,
                rustup,
            };
        };
        // This only looks up where a program is.
        let ask =
            |dir: &Path, args: &[&str]| said(crate::command(&rustup).current_dir(dir).args(args));
        let installed = ask(root, &["show", "home"]).map(|home| home.join("toolchains"));
        let chosen = |dir: &Path| {
            let cargo = ask(dir, &["which", "cargo"])?;
            let name = cargo.strip_prefix(installed.as_ref()?).ok()?;
            let name = name.components().next()?.as_os_str().to_owned();
            Some((name, cargo))
        };
        // Outside the project, it is the one that is used by default.
        let elsewhere = || chosen(&dirs::home_dir()?);
        let found = chosen(root).or_else(elsewhere);
        let (name, cargo) = found.unzip();
        Self {
            rustc: cargo
                .as_ref()
                .and_then(|cargo| launcher(cargo.with_file_name("rustc"))),
            name,
            cargo,
            rustup: Some(rustup),
        }
    }

    /// Cargo and rust-analyzer prefer these to what the project says.
    pub fn environment(&self) -> Vec<(&'static str, OsString)> {
        let mut found = vec![
            ("RUSTC_WRAPPER", "".into()),
            ("RUSTC_WORKSPACE_WRAPPER", "".into()),
        ];
        if let Some(name) = &self.name {
            found.push(("RUSTUP_TOOLCHAIN", name.clone()));
        } else if self.rustup.is_some() {
            // Without this, rustup would still ask the project.
            found.push(("RUSTUP_TOOLCHAIN", "stable".into()));
            found.push(("RUSTUP_AUTO_INSTALL", "0".into()));
        }
        for (name, program) in [("CARGO", &self.cargo), ("RUSTC", &self.rustc)] {
            found.extend(program.clone().map(|program| (name, program.into())));
        }
        found
    }

    fn sysroot(&self) -> Result<PathBuf> {
        let rustc = self
            .rustc
            .as_ref()
            .context("No Rust compiler is installed")?;
        let home = dirs::home_dir().context("No home folder")?;
        said(
            process::command(rustc)
                .current_dir(home)
                .args(["--print", "sysroot"]),
        )
        .context("The Rust compiler doesn’t say where its libraries are")
    }

    // rustup stands in for every program it can install.
    fn server(&self, program: &Path) -> Result<PathBuf> {
        let real = dunce::canonicalize(program)?;
        let Some(rustup) = &self.rustup else {
            return Ok(real);
        };
        // Its stand-ins are links of either kind, next to it.
        if real != dunce::canonicalize(rustup)? && program.parent() != rustup.parent() {
            return Ok(real);
        }
        let name = self
            .name
            .as_ref()
            .context("No Rust toolchain is installed")?;
        said(
            process::command(rustup)
                .arg("which")
                .arg("--toolchain")
                .arg(name)
                .arg("rust-analyzer"),
        )
        .context("rustup has no rust-analyzer. Add it with rustup component add rust-analyzer")
    }
}

/// Keeps what the sandboxes need. Everything in it goes when it does.
pub struct Setup {
    pub command: Command,
    pub options: Value,
    pub kept: Kept,
}

// Dropped in this order.
pub struct Kept {
    _relay: Relay,
    _talk: Scratch,
    scratch: Scratch,
    places: Vec<(PathBuf, PathBuf)>,
}

impl Kept {
    /// End rust-analyzer, before the rest of this goes.
    pub fn stop(&self, server: &mut Child) {
        super::stop(self.scratch.path(), server);
    }

    /// Where the window finds a file that rust-analyzer names.
    pub fn outside(&self, path: &Path) -> Option<PathBuf> {
        self.places.iter().find_map(|(inside, outside)| {
            let rest = path.strip_prefix(inside).ok()?;
            Some(outside.join(rest)).filter(|path| path.exists())
        })
    }

    /// The reverse.
    pub fn inside(&self, path: &Path) -> Option<PathBuf> {
        self.places.iter().find_map(|(inside, outside)| {
            let rest = path.strip_prefix(outside).ok()?;
            Some(inside.join(rest))
        })
    }
}

/// The options that rust-analyzer starts with everywhere.
pub fn options(build: Value, macros: Value) -> Value {
    json!({
        "cargo": build,
        "procMacro": macros,
        "checkOnSave": false,
        "diagnostics": {"enable": false},
        "hover": {"memoryLayout": {"enable": false}, "dropGlue": {"enable": false}, "links": {"enable": false}}
    })
}

fn text(path: &Path) -> Result<String> {
    let text = path.to_str().map(str::to_owned);
    text.with_context(|| format!("This path is not valid Unicode: {}", path.display()))
}

pub fn prepare(project: &Path, program: &Path) -> Result<Setup> {
    let given = project.to_owned();
    let project = dunce::canonicalize(project)?;
    // Cargo could send what is in there.
    ensure!(
        !dirs::home_dir().is_some_and(|home| home.starts_with(&project)),
        "This file belongs to no project, so there is nothing to put in a sandbox"
    );
    let toolchain = Toolchain::find(&project);
    let cargo = toolchain.cargo.clone().context("Cargo is not installed")?;
    let program = toolchain.server(program)?;
    let sysroot = toolchain.sysroot()?;
    let itself = executable()?;
    let scratch = super::scratch()?;
    let at = |name: &str| -> Result<PathBuf> {
        let folder = scratch.path().join(name);
        fs::create_dir(&folder)?;
        Ok(folder)
    };
    // The only one that both get to see, apart from what was downloaded.
    let built = at("built")?;
    let target = at("target")?;
    // The path of a socket has to be short.
    let talk = Scratch::new()?;
    let meeting = dunce::canonicalize(talk.path())?;
    let lock = at("lock")?;
    let home = Home::new(&project, &scratch)?;

    let mut env = vec![
        ("CARGO_HOME".to_owned(), text(&home.at)?),
        ("PATH".to_owned(), search_path(&cargo)?),
    ];
    for (name, value) in toolchain.environment() {
        env.push((name.into(), value.to_string_lossy().into_owned()));
    }
    let mut read = vec![
        sysroot.clone(),
        program.clone(),
        itself.clone(),
        project.clone(),
    ];
    // The same files under the name that the window has for them.
    read.extend((given != project).then_some(given));
    read.extend(beyond(&project));
    read.extend(cargo.parent().map(Path::to_owned));
    if cfg!(target_os = "macos") {
        // Where Homebrew and others put what build scripts use.
        read.extend(["/opt/homebrew".into(), "/usr/local".into()]);
    }
    read.retain(|path| path.exists());
    #[cfg(windows)]
    linker(&mut env, &mut read)?;
    read.sort();
    read.dedup();
    let basis = Sandbox {
        folder: project.clone(),
        env,
        read,
        disk: scratch.path().to_owned(),
        ..Default::default()
    };

    let inner = {
        let (basis, home) = (basis.clone(), home.clone());
        let (built, lock, cargo) = (built.clone(), lock.clone(), cargo.clone());
        let (project, itself, scratch) =
            (project.clone(), itself.clone(), scratch.path().to_owned());
        let macros = sysroot.join("libexec").join(format!(
            "rust-analyzer-proc-macro-srv{}",
            std::env::consts::EXE_SUFFIX
        ));
        move |request: &Request| -> Result<Sandbox> {
            let mut sandbox = basis.clone();
            sandbox.folder = relay::inside(&project, &request.folder).unwrap_or(project.clone());
            sandbox
                .env
                .push(("CARGO_NET_OFFLINE".into(), "true".into()));
            home.show(&mut sandbox, false);
            // What is written to the project is gone afterwards.
            if cfg!(target_os = "linux") {
                sandbox.read.retain(|path| *path != project);
                sandbox.layers.push(Layer {
                    at: project.clone(),
                    below: vec![project.clone()],
                    changes: Changes::Forgotten,
                });
            }
            if request.args.first().is_none_or(|arg| arg != BUILD) {
                ensure!(
                    macros.is_file(),
                    "This toolchain has no program for macros: {}",
                    macros.display()
                );
                sandbox.program = macros.clone();
                sandbox.args = request.args.clone();
                // It only answers to those who know that it can change any time.
                let sure = ("RUST_ANALYZER_INTERNALS_DO_NOT_USE", "this is unstable");
                sandbox.env.push((sure.0.into(), sure.1.into()));
                sandbox.read.push(built.clone());
                return Ok(sandbox);
            }
            let own = share_target(&mut sandbox, &scratch, &target)?;
            if !cfg!(target_os = "linux") {
                // It may be out of date, and the project can't be changed.
                let to = lock.join("build");
                fs::create_dir_all(&to)?;
                let _ = fs::copy(sandbox.folder.join("Cargo.lock"), to.join("Cargo.lock"));
                sandbox
                    .env
                    .push((LOCK.into(), text(&to.join("Cargo.lock"))?));
                sandbox.write.push(to);
            }
            sandbox.write.push(built.clone());
            sandbox.program = itself.clone();
            sandbox.args = [
                COLLECT,
                &text(&built)?,
                &text(&cargo)?,
                "check",
                "--workspace",
            ]
            .map(str::to_owned)
            .to_vec();
            sandbox.args.extend(
                [
                    "--quiet",
                    "--all-targets",
                    "--keep-going",
                    "--message-format=json",
                    "--target-dir",
                    &text(&own)?,
                    // Only what macros and build scripts need.
                    "-Zunstable-options",
                    "--compile-time-deps",
                ]
                .map(str::to_owned),
            );
            for (name, value) in [
                ("__CARGO_TEST_CHANNEL_OVERRIDE_DO_NOT_USE_THIS", "nightly"),
                ("CARGO_INCREMENTAL", "0"),
            ] {
                sandbox.env.push((name.into(), value.into()));
            }
            Ok(sandbox)
        }
    };
    let relay = Relay::listen(&meeting, scratch.path(), inner)?;

    let mut outer = basis;
    outer.program = program;
    outer.network = true;
    outer.read.push(built);
    home.show(&mut outer, true);
    let missing = !outer.folder.join("Cargo.lock").exists();
    if missing {
        outer
            .env
            .push((LOCK.into(), text(&lock.join("Cargo.lock"))?));
    }
    if missing || cfg!(windows) {
        let folder = at("stand-in")?;
        let stand_in = folder.join(format!("cargo{}", std::env::consts::EXE_SUFFIX));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&itself, &stand_in)?;
        #[cfg(windows)]
        fs::hard_link(&itself, &stand_in).or_else(|_| fs::copy(&itself, &stand_in).map(|_| ()))?;
        outer.env.retain(|(name, _)| name != "CARGO");
        outer.env.push(("CARGO".into(), text(&stand_in)?));
        outer.env.push((CARGO.into(), text(&cargo)?));
        outer.env.push((LOCKS.into(), text(&lock)?));
        outer.read.push(folder);
        outer.write.push(lock);
    }
    let here = text(&itself)?;
    outer
        .env
        .push((relay::ADDRESS.into(), text(relay.address())?));
    outer.write.push(meeting);
    // Where a test should leave what rust-analyzer says.
    if cfg!(test)
        && let Some(log) = std::env::var_os("TERCET_TEST_LOG").map(PathBuf::from)
    {
        outer.write.extend(log.parent().map(Path::to_owned));
        outer.args = vec!["--log-file".into(), text(&log)?];
        let what = "project_model=debug,rust_analyzer=info,error";
        outer.env.push(("RA_LOG".into(), what.into()));
    }
    Ok(Setup {
        command: outer.command()?,
        options: options(
            json!({
                "buildScripts": {"enable": true, "overrideCommand": [here, BUILD], "useRustcWrapper": false}
            }),
            json!({"enable": true, "server": here}),
        ),
        kept: Kept {
            _relay: relay,
            _talk: talk,
            scratch,
            places: home.places,
        },
    })
}

/// A sandbox hides where Visual Studio is, and Rust needs its linker.
#[cfg(windows)]
fn linker(env: &mut Vec<(String, String)>, read: &mut Vec<PathBuf>) -> Result<()> {
    let target = format!("{}-pc-windows-msvc", std::env::consts::ARCH);
    let Some(tool) = find_msvc_tools::find_tool(&target, "link.exe") else {
        return Ok(());
    };
    let mut path = vec![tool.path().parent().unwrap().to_owned()];
    for (name, value) in tool.env() {
        let folders = std::env::split_paths(value).filter(|folder| folder.is_dir());
        if name.eq_ignore_ascii_case("PATH") {
            // What it adds comes before what was there.
            let before = std::env::var_os("PATH").unwrap_or_default();
            let before: BTreeSet<_> = std::env::split_paths(&before).collect();
            path.extend(folders.filter(|folder| !before.contains(folder)));
        } else {
            read.extend(folders);
            let value = value.to_str().context("This path is not valid Unicode")?;
            env.push((name.to_string_lossy().into_owned(), value.to_owned()));
        }
    }
    read.extend(path.iter().cloned());
    let (_, search) = env.iter_mut().find(|(name, _)| name == "PATH").unwrap();
    path.extend(std::env::split_paths(search));
    let all = std::env::join_paths(path)?.into_string();
    *search = all.ok().context("PATH is not valid Unicode")?;
    Ok(())
}

// Cargo itself and the tools that build scripts call, such as a C compiler.
fn search_path(cargo: &Path) -> Result<String> {
    let mut folders: Vec<PathBuf> = cargo.parent().map(Path::to_owned).into_iter().collect();
    if cfg!(windows) {
        let system = std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into());
        folders.extend([Path::new(&system).join("System32"), system.into()]);
    } else {
        folders.extend(
            [
                "/opt/homebrew/bin",
                "/usr/local/bin",
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/run/current-system/sw/bin",
            ]
            .map(Into::into),
        );
    }
    let path = std::env::join_paths(folders)?;
    path.into_string().ok().context("PATH is not valid Unicode")
}

/// Where Cargo keeps what it has downloaded. What the user has is there, and
/// what is new goes with the sandbox.
#[derive(Clone)]
struct Home {
    /// What Cargo takes for it.
    at: PathBuf,
    /// Its settings, unless they are in there.
    config: Option<PathBuf>,
    layers: Vec<LayerOf>,
    /// The same folder inside and outside.
    places: Vec<(PathBuf, PathBuf)>,
}

#[derive(Clone)]
struct LayerOf {
    at: PathBuf,
    below: PathBuf,
    changes: PathBuf,
    work: PathBuf,
}

impl Home {
    fn new(project: &Path, scratch: &Scratch) -> Result<Self> {
        let usual = || dirs::home_dir().map(|home| home.join(".cargo"));
        let real = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(usual);
        let real = real.context("No home folder")?;
        let here = scratch.path().join("cargo");
        fs::create_dir(&here)?;
        let config = here.join("config.toml");
        fs::write(&config, settings(&real).unwrap_or_default())?;
        if !cfg!(target_os = "linux") {
            fetched(project, &real, &here);
            return Ok(Self {
                places: vec![(here.clone(), real)],
                at: here,
                config: None,
                layers: vec![],
            });
        }
        let mut layers = vec![];
        let mut places = vec![];
        for name in ["registry", "git"] {
            let folder = |kind: &str| -> Result<PathBuf> {
                let folder = here.join(format!("{name}-{kind}"));
                fs::create_dir(&folder)?;
                Ok(folder)
            };
            let at = real.join(name);
            let changes = folder("changes")?;
            let below = match dunce::canonicalize(&at) {
                Ok(below) => below,
                Err(_) => folder("none")?,
            };
            places.push((at.clone(), changes.clone()));
            layers.push(LayerOf {
                at,
                below,
                changes,
                work: folder("work")?,
            });
        }
        Ok(Self {
            at: real,
            config: Some(config),
            layers,
            places,
        })
    }

    fn show(&self, sandbox: &mut Sandbox, change: bool) {
        if let Some(config) = &self.config {
            let at = self.at.join("config.toml");
            sandbox.shown.push((config.clone(), at));
        } else if change {
            sandbox.write.push(self.at.clone());
        } else {
            sandbox.read.push(self.at.clone());
        }
        for layer in &self.layers {
            let (at, below) = (layer.at.clone(), layer.below.clone());
            sandbox.layers.push(match change {
                true => Layer {
                    at,
                    below: vec![below],
                    changes: Changes::Kept(layer.changes.clone(), layer.work.clone()),
                },
                false => Layer {
                    at,
                    below: vec![below, layer.changes.clone()],
                    changes: Changes::None,
                },
            });
        }
    }
}

// Mirrors and the addresses of registries, without what logs in there.
fn settings(home: &Path) -> Option<String> {
    let text = fs::read_to_string(home.join("config.toml")).ok()?;
    let all: toml::Table = toml::from_str(&text).ok()?;
    let mut kept = toml::Table::new();
    for name in ["source", "net"] {
        kept.extend(all.get(name).map(|value| (name.to_owned(), value.clone())));
    }
    let registries = all.get("registries").and_then(toml::Value::as_table);
    let addresses: toml::Table = registries
        .into_iter()
        .flatten()
        .filter_map(|(name, registry)| {
            let index = registry.get("index")?.clone();
            let only = toml::Table::from_iter([("index".to_owned(), index)]);
            Some((name.clone(), toml::Value::Table(only)))
        })
        .collect();
    if !addresses.is_empty() {
        kept.insert("registries".into(), toml::Value::Table(addresses));
    }
    toml::to_string(&kept).ok()
}

// Without layers, copy what the project needs of it. Anything that is missing
// is only downloaded again.
fn fetched(project: &Path, real: &Path, here: &Path) {
    let Ok(text) = fs::read_to_string(project.join("Cargo.lock")) else {
        return;
    };
    let Ok(lock) = toml::from_str::<toml::Table>(&text) else {
        return;
    };
    let packages = lock.get("package").and_then(toml::Value::as_array);
    let field = |package: &toml::Value, name: &str| -> Option<String> {
        Some(package.get(name)?.as_str()?.to_owned())
    };
    let copy = |path: &Path| {
        let to = here.join(path);
        let _ = fs::create_dir_all(to.parent().unwrap());
        let _ = fs::copy(real.join(path), to);
    };
    let registries = |kind: &str| {
        let folder = Path::new("registry").join(kind);
        let entries = fs::read_dir(real.join(&folder))
            .into_iter()
            .flatten()
            .flatten();
        entries
            .map(move |entry| folder.join(entry.file_name()))
            .collect::<Vec<_>>()
    };
    let (caches, indexes) = (registries("cache"), registries("index"));
    for index in &indexes {
        copy(&index.join("config.json"));
    }
    let mut repositories = BTreeSet::new();
    for package in packages.into_iter().flatten() {
        let (Some(name), Some(version), Some(source)) = (
            field(package, "name"),
            field(package, "version"),
            field(package, "source"),
        ) else {
            continue;
        };
        if let Some(url) = source.strip_prefix("git+") {
            let url = url
                .split(['?', '#'])
                .next()
                .unwrap_or(url)
                .trim_end_matches('/');
            let last = url.rsplit('/').next().unwrap_or(url);
            repositories.insert(last.trim_end_matches(".git").to_lowercase());
            continue;
        }
        for cache in &caches {
            copy(&cache.join(format!("{name}-{version}.crate")));
        }
        for index in &indexes {
            copy(&index.join(".cache").join(listed(&name.to_lowercase())));
        }
    }
    let stored = fs::read_dir(real.join("git/db"))
        .into_iter()
        .flatten()
        .flatten();
    for entry in stored {
        let name = entry.file_name().to_string_lossy().into_owned();
        // The rest is a hash of the address.
        if name
            .rsplit_once('-')
            .is_some_and(|(name, _)| repositories.contains(&name.to_lowercase()))
        {
            let _ = copy_all(&entry.path(), &here.join("git/db").join(name));
        }
    }
}

// Where the index of a registry has a package.
fn listed(name: &str) -> PathBuf {
    let part = |from: usize, to: usize| name.get(from..to).unwrap_or(name);
    match name.len() {
        1 => Path::new("1").join(name),
        2 => Path::new("2").join(name),
        3 => Path::new("3").join(part(0, 1)).join(name),
        _ => Path::new(part(0, 2)).join(part(2, 4)).join(name),
    }
}

fn copy_all(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        match entry.file_type()? {
            kind if kind.is_dir() => copy_all(&entry.path(), &to)?,
            kind if kind.is_file() => _ = fs::copy(entry.path(), to)?,
            _ => {}
        }
    }
    Ok(())
}

// What a terminal has compiled is not compiled again. None of what happens here
// reaches it, as it would run there without a sandbox.
fn share_target(sandbox: &mut Sandbox, scratch: &Path, own: &Path) -> Result<PathBuf> {
    let theirs = sandbox.folder.join("target");
    if !cfg!(target_os = "linux") || !theirs.join("debug").is_dir() {
        sandbox.write.push(own.to_owned());
        return Ok(own.to_owned());
    }
    // A terminal can have compiled something since the last time, so this
    // starts with what is there now.
    let [changes, work] = ["target-changes", "target-work"].map(|name| scratch.join(name));
    for folder in [&changes, &work] {
        #[cfg(unix)]
        crate::scratch::open_up(folder);
        let _ = fs::remove_dir_all(folder);
        fs::create_dir(folder)?;
    }
    sandbox.layers.push(Layer {
        at: theirs.clone(),
        below: vec![theirs.clone()],
        changes: Changes::Kept(changes, work),
    });
    Ok(theirs)
}

/// The folders of packages outside the project that it builds on.
fn beyond(project: &Path) -> Vec<PathBuf> {
    let home = dirs::home_dir();
    let mut found = BTreeSet::new();
    let mut manifests = vec![];
    let skipped = ["target", "node_modules"];
    crate::files::walk_levels(
        project,
        || false,
        |path, kind, file| {
            let name = path.rsplit('/').next().unwrap_or(path);
            if name == "Cargo.toml" && kind.is_file() {
                manifests.push(file.to_owned());
            }
            match name.starts_with('.') || skipped.contains(&name) {
                true => crate::files::Walk::Skip,
                false => crate::files::Walk::Descend,
            }
        },
    );
    let mut seen = BTreeSet::new();
    while let Some(manifest) = manifests.pop() {
        if !seen.insert(manifest.clone()) {
            continue;
        }
        let Ok(text) = fs::read_to_string(&manifest) else {
            continue;
        };
        let Ok(table) = toml::from_str::<toml::Table>(&text) else {
            continue;
        };
        let mut paths = vec![];
        dependencies(&toml::Value::Table(table), false, &mut paths);
        let folder = manifest.parent().unwrap();
        for path in paths {
            let Ok(package) = dunce::canonicalize(folder.join(path)) else {
                continue;
            };
            let manifest = package.join("Cargo.toml");
            if package.starts_with(project) || !manifest.is_file() {
                continue;
            }
            manifests.push(manifest);
            // It may inherit from the workspace around it.
            let workspace = package.ancestors().skip(1).find(|folder| {
                let text = fs::read_to_string(folder.join("Cargo.toml")).unwrap_or_default();
                toml::from_str::<toml::Table>(&text)
                    .is_ok_and(|table| table.contains_key("workspace"))
            });
            let folder = workspace.map_or(package.clone(), Path::to_owned);
            // Nobody keeps one package around everything else.
            if !home.as_ref().is_some_and(|home| home.starts_with(&folder)) {
                found.insert(folder);
            }
        }
    }
    found.into_iter().collect()
}

// Every path in a table of dependencies, wherever that is.
fn dependencies(value: &toml::Value, inside: bool, found: &mut Vec<String>) {
    let Some(table) = value.as_table() else {
        return;
    };
    if inside && let Some(path) = table.get("path").and_then(toml::Value::as_str) {
        found.push(path.to_owned());
    }
    for (name, value) in table {
        let inside =
            inside || name.ends_with("dependencies") || name == "patch" || name == "replace";
        dependencies(value, inside, found);
    }
}

/// Says which Cargo this program stands in for.
const CARGO: &str = "TERCET_CARGO";
/// And where it can put a file with the versions of packages.
const LOCKS: &str = "TERCET_LOCKS";

/// What Tercet does when rust-analyzer takes it for Cargo. That one insists on a
/// Cargo.lock in the project. If there is one, it makes a copy that Cargo may
/// change, in a folder whose name on Windows has signs that Cargo takes for
/// variables.
pub fn stand_in(args: &[OsString]) -> Option<ExitCode> {
    let called = std::env::args_os().next()?;
    let cargo = std::env::var_os(CARGO)?;
    if Path::new(&called).file_stem()? != "cargo" {
        return None;
    }
    let run = || -> Result<ExitStatus> {
        let mut command = process::command(&cargo);
        command.env("CARGO", &cargo).stdin(Stdio::inherit());
        if let Some(copy) = std::env::var_os(LOCK).map(PathBuf::from) {
            command.args(args.iter().filter(|arg| *arg != "--locked"));
            if copy.to_string_lossy().contains('{') {
                let folder = std::env::var_os(LOCKS).context("No folder for Cargo.lock")?;
                let folder = tempfile::tempdir_in(folder)?.keep();
                let better = folder.join("Cargo.lock");
                fs::copy(&copy, &better)?;
                command.env(LOCK, better);
            }
        } else {
            command.args(args);
        }
        Ok(command.status()?)
    };
    Some(match run() {
        Ok(status) => ExitCode::from(status.code().map_or(1, |code| code as u8)),
        Err(error) => {
            eprintln!("Cannot start Cargo: {error:#}");
            ExitCode::FAILURE
        }
    })
}

/// Runs Cargo and copies what rust-analyzer needs of the result to a folder of
/// its own, as it can't see the one that Cargo writes to.
pub fn collect(to: &Path, cargo: &[OsString]) -> ExitCode {
    match run(to, cargo) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(to: &Path, cargo: &[OsString]) -> Result<u8> {
    let (program, args) = cargo.split_first().context("No command")?;
    let mut child = process::command(program)
        .args(args)
        .stdout(Stdio::piped())
        .spawn()?;
    // A new build doesn't change what the last one left, which may be in use.
    let to = tempfile::Builder::new().prefix("").tempdir_in(to)?.keep();
    let mut out = io::stdout().lock();
    for (number, line) in BufReader::new(child.stdout.take().unwrap())
        .lines()
        .enumerate()
    {
        let line = line?;
        match serde_json::from_str::<Value>(&line) {
            Ok(mut message) => {
                keep(&mut message, &to.join(number.to_string()));
                writeln!(out, "{message}")?;
            }
            Err(_) => writeln!(out, "{line}")?,
        }
        out.flush()?;
    }
    Ok(child.wait()?.code().map_or(1, |code| code as u8))
}

fn keep(message: &mut Value, to: &Path) {
    match message["reason"].as_str() {
        Some("build-script-executed") => {
            if let Some(from) = message["out_dir"].as_str()
                && copy_all(Path::new(from), to).is_ok()
            {
                message["out_dir"] = to.to_string_lossy().into();
            }
        }
        Some("compiler-artifact") => {
            let kinds = message["target"]["kind"].as_array();
            if !kinds.is_some_and(|kinds| kinds.iter().any(|kind| kind == "proc-macro")) {
                return;
            }
            for name in message["filenames"].as_array_mut().into_iter().flatten() {
                let Some(from) = name.as_str().map(PathBuf::from) else {
                    continue;
                };
                let _ = fs::create_dir_all(to);
                let to = to.join(from.file_name().unwrap_or_default());
                if fs::copy(&from, &to).is_ok() {
                    *name = to.to_string_lossy().into();
                }
            }
        }
        _ => {}
    }
}
