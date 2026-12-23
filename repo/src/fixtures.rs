use crate::git;
use std::{fs, path::Path};
use tempfile::TempDir;

pub fn run(root: &Path, args: &[&str]) {
    let out = git::git(root)
        .args([
            "-c",
            "user.email=test@example.org",
            "-c",
            "user.name=Tercet",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
pub fn current_branch(root: &Path) -> String {
    git::line(root, &["branch", "--show-current"]).unwrap()
}

pub fn init() -> TempDir {
    let t = tempfile::tempdir().unwrap();
    run(t.path(), &["init", "-b", "main"]);
    run(t.path(), &["config", "core.autocrlf", "false"]);
    t
}
pub fn commit(root: &Path) {
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "fixture"]);
}
// Windows rejects control characters in file names.
pub const RENAMED: &str = if cfg!(windows) {
    "moved [1].txt"
} else {
    "moved \t[1].txt"
};

pub fn sample() -> TempDir {
    let t = init();
    let dir = t.path();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn alpha() {}\nfn main(){alpha();}\n",
    )
    .unwrap();
    fs::write(dir.join("src/same.rs"), "// unchanged\n").unwrap();
    fs::write(dir.join("former.txt"), "move me\n").unwrap();
    fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
    fs::write(
        dir.join(".gitattributes"),
        "*.bulk linguist-generated=true\n",
    )
    .unwrap();
    commit(dir);
    run(dir, &["switch", "-qc", "feature"]);
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn beta() {}\nfn main(){beta();}\n",
    )
    .unwrap();
    commit(dir);
    fs::write(dir.join("src/new.rs"), "// staged\n").unwrap();
    run(dir, &["add", "src/new.rs"]);
    fs::write(dir.join("src/new.rs"), "// staged\n// unstaged\n").unwrap();
    fs::rename(dir.join("former.txt"), dir.join(RENAMED)).unwrap();
    fs::write(dir.join("src/data.bulk"), "data").unwrap();
    fs::create_dir(dir.join("ignored")).unwrap();
    fs::write(dir.join("ignored/secret"), "ignored").unwrap();
    t
}
