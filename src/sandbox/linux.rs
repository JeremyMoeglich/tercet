//! Bubblewrap builds the surroundings out of namespaces of the kernel.
use super::{Changes, Sandbox};
use crate::process::{self, on_path};
use anyhow::{Context, Result, bail};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
};

// Names and addresses, and whom to trust for HTTPS. The rest of /etc is nobody's
// business.
const ETC: [&str; 12] = [
    "ld.so.cache",
    "ld.so.conf",
    "ld.so.conf.d",
    "alternatives",
    "ssl",
    "pki",
    "ca-certificates",
    "crypto-policies",
    "localtime",
    "hosts",
    "nsswitch.conf",
    "resolv.conf",
];

/// A home that is empty and gone afterwards.
const HOME: &str = "/tmp/home";

fn bubblewrap(sandbox: &Sandbox) -> Result<Command> {
    let program = on_path("bwrap").context(
        "Bubblewrap is not installed. Most distributions have it in a package named bubblewrap",
    )?;
    let mut command = process::command(program);
    let mut add = |args: &[&dyn AsRef<std::ffi::OsStr>]| {
        for arg in args {
            command.arg(arg);
        }
    };
    add(&[
        &"--unshare-all",
        &"--die-with-parent",
        &"--new-session",
        &"--clearenv",
    ]);
    if sandbox.network {
        add(&[&"--share-net"]);
    }
    add(&[
        &"--dev", &"/dev", &"--proc", &"/proc", &"--tmpfs", &"/tmp", &"--dir", &HOME,
    ]);
    for folder in ["/usr", "/nix/store", "/run/current-system/sw"] {
        add(&[&"--ro-bind-try", &folder, &folder]);
    }
    for name in ["bin", "sbin", "lib", "lib32", "lib64"] {
        let path = Path::new("/").join(name);
        match path.read_link() {
            Ok(target) => add(&[&"--symlink", &target, &path]),
            Err(_) => add(&[&"--ro-bind-try", &path, &path]),
        }
    }
    for name in ETC {
        let path = Path::new("/etc").join(name);
        // Some lead out of the folder.
        if let Ok(real) = path.canonicalize() {
            add(&[&"--ro-bind", &real, &path]);
        }
    }
    for path in &sandbox.read {
        add(&[&"--ro-bind", path, path]);
    }
    for path in &sandbox.write {
        add(&[&"--bind", path, path]);
    }
    for (from, at) in &sandbox.shown {
        add(&[&"--ro-bind", from, at]);
    }
    for layer in &sandbox.layers {
        for below in &layer.below {
            add(&[&"--overlay-src", below]);
        }
        match &layer.changes {
            Changes::None if layer.below.len() > 1 => add(&[&"--ro-overlay", &layer.at]),
            Changes::None => bail!("A layer that never changes needs two folders"),
            Changes::Forgotten => add(&[&"--tmp-overlay", &layer.at]),
            Changes::Kept(changes, work) => add(&[&"--overlay", changes, work, &layer.at]),
        }
    }
    add(&[&"--setenv", &"HOME", &HOME, &"--chdir", &sandbox.folder]);
    for (name, value) in &sandbox.env {
        add(&[&"--setenv", name, value]);
    }
    add(&[&"--", &sandbox.program]);
    command.args(&sandbox.args);
    Ok(command)
}

// A sandbox with network shares it with the whole system. The desktop listens
// there as well, at addresses that are no files.
fn restrict() -> Result<()> {
    use landlock::{CompatLevel, Compatible, Ruleset, RulesetAttr, Scope};
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .scope(Scope::AbstractUnixSocket)
        .context("Linux 6.12 or newer is needed to keep it from the desktop")?
        .create()?
        .restrict_self()?;
    Ok(())
}

pub struct Running(Child);

impl Running {
    /// The code it ended with.
    pub fn ended(&mut self) -> Result<Option<i32>> {
        let status = self.0.try_wait()?;
        Ok(status.map(|status| status.code().unwrap_or(1)))
    }

    pub fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn start(sandbox: &Sandbox) -> Result<Running> {
    restrict()?;
    let mut command = bubblewrap(sandbox)?;
    command.stdin(Stdio::inherit());
    Ok(Running(process::spawn(&mut command)?))
}

/// Everything that is needed works once.
pub fn check() -> Result<()> {
    let test = tempfile::tempdir()?;
    let folder = dunce::canonicalize(test.path())?;
    for name in ["below", "changes", "work"] {
        std::fs::create_dir(folder.join(name))?;
    }
    let sandbox = Sandbox {
        program: "true".into(),
        folder: "/".into(),
        layers: vec![super::Layer {
            at: folder.join("below"),
            below: vec![folder.join("below")],
            changes: Changes::Kept(folder.join("changes"), folder.join("work")),
        }],
        ..Default::default()
    };
    let mut command = bubblewrap(&sandbox)?;
    command.env("LC_ALL", "C");
    let output = process::collect(&mut command, None, 1 << 16, || false)?;
    crate::scratch::open_up(&folder);
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.trim();
        let hint = if said.contains("uid map") || said.contains("namespace") {
            ". This system keeps programs from creating namespaces. On Ubuntu, AppArmor needs a profile for bwrap"
        } else {
            ""
        };
        bail!("Bubblewrap does not work here: {said}{hint}");
    }
    Ok(())
}
