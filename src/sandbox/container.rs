//! macOS and Windows have sandboxes of their own. Microsoft's library knows how
//! to ask for both.
use super::Sandbox;
use anyhow::{Context, Result, ensure};
use mxc_sdk::v1::{
    self, ContainerRequest, Containment, MxcProcess, SpawnExtendedOptions, SpawnStdio, WaitResult,
    policy::{
        FilesystemPolicy, NetworkAction, NetworkEgressPolicy, NetworkIngressPolicy, NetworkPolicy,
        UiPolicy,
    },
};
use std::path::{Path, PathBuf};

pub struct Running(MxcProcess);

impl Running {
    /// The code it ended with.
    pub fn ended(&mut self) -> Result<Option<i32>> {
        Ok(self.0.try_wait()?)
    }

    pub fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn text(path: &Path) -> Result<String> {
    let text = path.to_str().map(str::to_owned);
    text.with_context(|| format!("This path is not valid Unicode: {}", path.display()))
}

// One line for the shell, in which each of them stays what it is.
#[cfg(unix)]
fn quote(part: &str) -> String {
    format!("'{}'", part.replace('\'', r"'\''"))
}

// The reverse of what every C program does with it.
#[cfg(windows)]
fn quote(part: &str) -> String {
    let mut quoted = String::from('"');
    let mut slashes = 0;
    for c in part.chars() {
        // Those before a quote are doubled, and it gets one of its own.
        if c == '"' {
            quoted.extend(std::iter::repeat_n('\\', slashes + 1));
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
        quoted.push(c);
    }
    quoted.extend(std::iter::repeat_n('\\', slashes));
    quoted.push('"');
    quoted
}

fn request(sandbox: &Sandbox) -> Result<ContainerRequest> {
    ensure!(
        sandbox.layers.is_empty() && sandbox.shown.is_empty(),
        "This system has no layers of folders"
    );
    let parts = [text(&sandbox.program)?];
    let parts = parts.iter().chain(&sandbox.args).map(|part| quote(part));
    let command = parts.collect::<Vec<_>>().join(" ");
    let paths = |paths: &[PathBuf]| {
        paths
            .iter()
            .map(|path| text(path))
            .collect::<Result<Vec<_>>>()
    };
    let outward = match sandbox.network {
        true => NetworkAction::Allow,
        false => NetworkAction::Deny,
    };
    let mut environment = sandbox.env.clone();
    let own = text(&sandbox.disk.join("own"))?;
    std::fs::create_dir_all(&own)?;
    for name in ["HOME", "USERPROFILE", "APPDATA", "TMPDIR", "TMP", "TEMP"] {
        environment.push((name.into(), own.clone()));
    }
    // Windows makes a temporary folder in LOCALAPPDATA that is only for this
    // sandbox, and takes it away with it.
    #[cfg(windows)]
    for name in [
        "LOCALAPPDATA",
        "SystemRoot",
        "SystemDrive",
        "ComSpec",
        "PATHEXT",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
    ] {
        environment.extend(
            std::env::var(name)
                .ok()
                .map(|value| (name.to_owned(), value)),
        );
    }
    let mut write = paths(&sandbox.write)?;
    write.push(own);
    Ok(ContainerRequest {
        filesystem: Some(FilesystemPolicy {
            readonly_paths: paths(&sandbox.read)?,
            readwrite_paths: write,
            ..Default::default()
        }),
        network: Some(NetworkPolicy {
            egress: Some(NetworkEgressPolicy {
                default: Some(outward),
                ..Default::default()
            }),
            ingress: Some(NetworkIngressPolicy {
                default: Some(NetworkAction::Deny),
                host_loopback: Some(NetworkAction::Deny),
            }),
            runtime_config: None,
        }),
        // Rust's programs for Windows don't start without the library for it. They
        // still get no clipboard and no input of others.
        ui: Some(UiPolicy {
            disable: cfg!(not(windows)),
            ..Default::default()
        }),
        containment: Containment::Process,
        container_name: name(&sandbox.disk),
        working_directory: Some(text(&sandbox.folder)?),
        environment: Some(environment),
        inherit_default_environment: Some(false),
        ..ContainerRequest::new(command)
    })
}

// After the folder that its files are in, so that what Windows keeps for it can
// be found again. Its own names have signs that Cargo takes for variables.
fn name(disk: &Path) -> Option<String> {
    let folder = disk.file_name()?.to_str()?;
    Some(format!("{folder}.{}", std::process::id()).to_lowercase())
}

/// Remove what Windows keeps for the sandboxes with files in a folder, or for
/// all whose folder is gone.
#[cfg(windows)]
pub fn forget(disk: Option<&Path>) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::Isolation::DeleteAppContainerProfile;
    let Some(all) = dirs::data_local_dir().map(|local| local.join("Packages")) else {
        return;
    };
    let wanted = disk
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().to_lowercase());
    let used: Vec<_> = std::fs::read_dir(super::folder())
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    let used: Vec<_> = (used.iter())
        .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
        .collect();
    for entry in std::fs::read_dir(all).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let Some((folder, _)) = name
            .rsplit_once('.')
            .filter(|(name, _)| name.starts_with("tercet-"))
        else {
            continue;
        };
        let gone = match &wanted {
            Some(wanted) => wanted == folder,
            None => !used.iter().any(|used| used == folder),
        };
        if gone {
            let wide: Vec<_> = entry.file_name().encode_wide().chain([0]).collect();
            // SAFETY: the name ends with a zero and outlives the call.
            unsafe { DeleteAppContainerProfile(wide.as_ptr()) };
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub fn start(sandbox: &Sandbox) -> Result<Running> {
    let mut options = SpawnExtendedOptions::default();
    options.stdio = SpawnStdio::Inherit;
    Ok(Running(v1::spawn_with_extended_options(
        request(sandbox)?,
        options,
    )?))
}

/// It runs something once.
pub fn check() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let folder = dunce::canonicalize(folder.path())?;
    let program = match std::env::var_os("SystemRoot") {
        Some(system) if cfg!(windows) => Path::new(&system).join("System32/hostname.exe"),
        _ => "/usr/bin/true".into(),
    };
    let sandbox = Sandbox {
        program,
        folder: folder.clone(),
        disk: folder,
        ..Default::default()
    };
    let result = v1::run(request(&sandbox)?, Default::default());
    let result = result.context(match cfg!(windows) {
        true => "It needs Windows 11 24H2 with the update of August 2026 or a newer one",
        false => "It needs macOS 15 or newer",
    })?;
    ensure!(
        matches!(result.outcome, WaitResult::Exited(0)),
        "A test in it failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn programs_get_the_arguments_they_are_given() {
    for (part, quoted) in [
        ("a b", r#""a b""#),
        (r"C:\a b\", r#""C:\a b\\""#),
        (r#"say "hi""#, r#""say \"hi\"""#),
        (r#"a\"b"#, r#""a\\\"b""#),
    ] {
        assert_eq!(quote(part), quoted);
    }
}
