//! Paths on another computer. They look like `ssh://host/path` and are kept
//! wherever a path here would be. No file here has such a name, so whatever
//! doesn't know about them finds nothing instead of something else.
use std::path::{Component, Path, PathBuf};

pub const SCHEME: &str = "ssh://";

pub fn away(path: &Path) -> bool {
    path.components().next() == Some(Component::Normal("ssh:".as_ref()))
}

/// The computer, such as `me@host:22`, and the path there. None for a path
/// here.
pub fn split(path: &Path) -> Option<(&str, String)> {
    let mut parts = path.components();
    let mut name = || parts.next()?.as_os_str().to_str();
    let host = name().filter(|name| *name == "ssh:").and_then(|_| name())?;
    let mut there = String::new();
    while let Some(name) = name() {
        there.push('/');
        there.push_str(name);
    }
    // As in a web address, everything follows a slash, also a home folder.
    if there == "/~" || there.starts_with("/~/") {
        there.remove(0);
    } else if there.is_empty() {
        there.push('/');
    }
    Some((host, there))
}

/// How a path on that computer is written here.
pub fn join(host: &str, there: &str) -> PathBuf {
    let slash = if there.starts_with('/') { "" } else { "/" };
    format!("{SCHEME}{host}{slash}{there}").into()
}

/// What to call the computer, without who logs in there.
pub fn name(host: &str) -> &str {
    let host = host.rsplit('@').next().unwrap();
    let port = |port: &str| port.bytes().all(|b| b.is_ascii_digit());
    match host.rsplit_once(':') {
        Some((name, number)) if port(number) => name,
        _ => host,
    }
}

#[test]
fn a_path_elsewhere_stays_one_through_everything_done_to_it() {
    let root = join("me@pc:22", "/home/me/shop");
    assert!(away(&root) && !root.exists());
    let file = root.join("src/a b.rs");
    let there = "/home/me/shop/src/a b.rs".to_owned();
    assert_eq!(split(&file), Some(("me@pc:22", there)));
    assert_eq!(file.strip_prefix(&root).unwrap(), Path::new("src/a b.rs"));
    for path in ["/", "~", "~/shop"] {
        assert_eq!(split(&join("pc", path)), Some(("pc", path.into())));
    }
    assert_eq!(name("me@pc:22"), "pc");
    for here in ["/home/me", "ssh", "src/ssh:/pc", ""] {
        assert!(!away(Path::new(here)) && split(Path::new(here)).is_none());
    }
}
