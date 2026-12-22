//! Resolve schema locations against the file as displayed, including the
//! original name on the left of a rename. Nothing here changes the checkout.
use super::{Index, Part, input};
use crate::{
    files::{self, Files},
    git,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    io::Read,
    path::{Component, Path},
    sync::{Arc, LazyLock},
};
use url::Url;

const LIMIT: u64 = 4 << 20;
type Schema = Arc<Value>;

fn bundled(bytes: &[u8]) -> Schema {
    Arc::new(serde_json::from_slice(bytes).expect("Invalid embedded schema"))
}

pub(super) fn implicit(name: &str) -> Option<&'static str> {
    match name.rsplit('/').next()? {
        "package.json" => Some("package.json"),
        n if n.starts_with("tsconfig.") && n.ends_with(".json") => Some("tsconfig.json"),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub(super) enum Location {
    Bundled(&'static str),
    Local(String),
    Web(String),
}

impl Location {
    pub fn from(root: &Path, path: &str, address: &str) -> Result<Self> {
        ensure!(
            !address.is_empty() && address.len() <= 4096 && !address.chars().any(char::is_control),
            "Invalid schema address"
        );
        let target = if let Ok(url) = Url::parse(address) {
            if matches!(
                url.host_str(),
                Some("json.schemastore.org" | "www.schemastore.org" | "schemastore.org")
            ) && matches!(url.scheme(), "http" | "https")
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
            {
                match url.path() {
                    "/package" | "/package.json" => return Ok(Self::Bundled("package.json")),
                    "/tsconfig" | "/tsconfig.json" => return Ok(Self::Bundled("tsconfig.json")),
                    _ => {}
                }
            }
            if url.scheme() != "file" {
                ensure!(
                    url.scheme() == "https"
                        && url.username().is_empty()
                        && url.password().is_none(),
                    "Use a project path or an HTTPS address without credentials"
                );
                return Ok(Self::Web(url.into()));
            }
            ensure!(
                url.host_str().is_none(),
                "Schema must be inside this project"
            );
            url.to_file_path().ok().context("Invalid file URL")?
        } else {
            ensure!(
                !address.starts_with("//") && !address.contains(['?', ':']),
                "Invalid project path"
            );
            let decoded = percent_encoding::percent_decode_str(address).decode_utf8()?;
            ensure!(!decoded.contains(['\\', '\0', ':']), "Invalid project path");
            files::relative(path)
                .parent()
                .unwrap_or(Path::new(""))
                .join(decoded.as_ref())
        };
        let mut relative = std::path::PathBuf::new();
        for part in target.strip_prefix(root).unwrap_or(&target).components() {
            match part {
                Component::Normal(name) if !name.eq_ignore_ascii_case(".git") => {
                    relative.push(name)
                }
                Component::CurDir => (),
                Component::ParentDir if relative.pop() => (),
                _ => bail!("Schema must be inside this project"),
            }
        }
        Ok(Self::Local(
            files::display(&relative)
                .context("Invalid schema path")?
                .into_owned(),
        ))
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Bundled(name) => name,
            Self::Web(url) | Self::Local(url) => url,
        }
    }

    pub fn read(
        &self,
        files: &Files,
        side: usize,
        archive: Option<&std::sync::Weak<crate::pages::archive::Directory>>,
        cancel: impl Fn() -> bool,
    ) -> Result<Schema> {
        let bytes = match self {
            Self::Bundled(name) => {
                static PACKAGE: LazyLock<Schema> = LazyLock::new(|| {
                    bundled(include_bytes!("../../../assets/package.schema.json"))
                });
                static TSCONFIG: LazyLock<Schema> = LazyLock::new(|| {
                    bundled(include_bytes!("../../../assets/tsconfig.schema.json"))
                });
                return Ok(if *name == "package.json" {
                    PACKAGE.clone()
                } else {
                    TSCONFIG.clone()
                });
            }
            Self::Local(path) if archive.is_some() => {
                let dir = archive
                    .and_then(std::sync::Weak::upgrade)
                    .context("Archive closed")?;
                dir.member(path, side, LIMIT, &cancel)?
                    .context("Schema file not found inside this archive")?
                    .all()?
            }
            Self::Local(path) => {
                let root = files.root();
                let rev = files.comparison().and_then(|s| {
                    if side == 0 {
                        Some(s.left.as_str())
                    } else {
                        s.right.as_deref()
                    }
                });
                if let Some(rev) = rev {
                    match git::blob(root, rev, path, LIMIT, cancel)? {
                        git::Blob::Bytes(bytes) => bytes,
                        git::Blob::Large { .. } => bail!("Schema exceeds 4 MiB"),
                    }
                } else {
                    let file = root
                        .join(files::relative(path))
                        .canonicalize()
                        .context("Schema file not found")?;
                    let rel = file
                        .strip_prefix(root.canonicalize()?)
                        .context("Schema must be inside this project")?;
                    ensure!(
                        !rel.components()
                            .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
                            && file.is_file(),
                        "Not a project file"
                    );
                    let mut bytes = Vec::new();
                    std::fs::File::open(file)?
                        .take(LIMIT + 1)
                        .read_to_end(&mut bytes)?;
                    ensure!(bytes.len() as u64 <= LIMIT, "Schema exceeds 4 MiB");
                    bytes
                }
            }
            // Only a click on this exact URL reaches this branch. Disable
            // curlrc, URL expansion and non-HTTPS redirects.
            Self::Web(url) => {
                let mut cmd = crate::command("curl");
                cmd.args([
                    "-q",
                    "--silent",
                    "--show-error",
                    "--fail",
                    "--globoff",
                    "--proto",
                    "=https",
                    "--location",
                    "--proto-redir",
                    "=https",
                    "--max-redirs",
                    "3",
                    "--connect-timeout",
                    "5",
                    "--max-time",
                    "14",
                    "--max-filesize",
                    &LIMIT.to_string(),
                    "--url",
                    url,
                ]);
                let result = crate::process::capture(&mut cmd, None, LIMIT, cancel)
                    .context("Could not run curl")?;
                match result.status.code() {
                    Some(0) => (),
                    Some(22) => bail!("Schema not available at this address"),
                    Some(28) => bail!("Schema request timed out"),
                    Some(63) => bail!("Schema exceeds 4 MiB"),
                    _ => bail!("Could not load schema · Check address and connection"),
                }
                result.stdout
            }
        };
        let raw = std::str::from_utf8(&bytes)?.trim_start_matches('\u{feff}');
        let value: Value = serde_json::from_str(&input::clean(raw)?)?;
        ensure!(
            value.is_object() || value.is_boolean(),
            "Expected a JSON schema"
        );
        Ok(Arc::new(value))
    }
}

pub(super) fn declared(data: &Index, side: usize) -> Option<&str> {
    if !data.raw(0, side).starts_with('{') {
        return None;
    }
    let field = data.child(0, &Part::Field("$schema".into()), side)?;
    let raw = data.raw(field, side);
    (!raw.is_empty()).then_some(raw)
}
