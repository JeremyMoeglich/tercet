use crate::{
    document::Text,
    git::{self, Compare},
    lsp, search,
    tree::Filter,
    view::TextInput,
    watch::{Changes, Watch},
};
use anyhow::Result;
use std::{fs, path::Path};
use tempfile::TempDir;

fn run(root: &Path, args: &[&str]) {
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
fn init() -> TempDir {
    let t = tempfile::tempdir().unwrap();
    run(t.path(), &["init", "-b", "main"]);
    run(t.path(), &["config", "core.autocrlf", "false"]);
    t
}
fn commit(root: &Path) {
    run(root, &["add", "."]);
    run(root, &["commit", "-qm", "fixture"]);
}
// Windows rejects control characters in file names.
const RENAMED: &str = if cfg!(windows) {
    "moved [1].txt"
} else {
    "moved \t[1].txt"
};

fn sample() -> TempDir {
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

#[test]
fn live_tree_rename_stats_and_index_integrity() -> Result<()> {
    let t = sample();
    let root = t.path();
    let index = fs::read(root.join(".git/index"))?;
    let s = git::index(root, &Compare::branch())?;
    assert_eq!(s.changes.len(), 4);
    let renamed = &s.changes[RENAMED];
    assert_eq!(renamed.kind, 'R');
    assert_eq!(renamed.old.as_deref(), Some("former.txt"));
    assert!(s.changes["src/data.bulk"].deferred);
    assert!(
        !s.files
            .iter()
            .any(|p| p == "former.txt" || p.starts_with("ignored"))
    );
    let stats = git::stats(&s)?;
    assert_eq!(stats["src/new.rs"].plus, 2);
    assert_eq!(stats["src/lib.rs"].minus, 2);
    assert_eq!(stats[RENAMED].minus, 0);
    assert!(!stats.contains_key("src/data.bulk"));
    assert_eq!(index, fs::read(root.join(".git/index"))?);
    Ok(())
}
#[test]
fn rewriting_identical_bytes_does_not_refresh_the_real_index() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let file = root.join("tracked");
    fs::write(&file, "identical")?;
    commit(root);
    // No new paths, just a stale stat record with unchanged contents.
    let index = fs::read(root.join(".git/index"))?;
    fs::OpenOptions::new()
        .write(true)
        .open(&file)?
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))?;
    let s = git::index(root, &Compare::branch())?;
    assert!(s.changes.is_empty());
    assert_eq!(index, fs::read(root.join(".git/index"))?);
    Ok(())
}

#[test]
fn rename_index_preserves_gits_racy_timestamp_check() -> Result<()> {
    let dir = init();
    let root = dir.path();
    run(root, &["config", "core.checkStat", "minimal"]);
    run(root, &["config", "core.trustctime", "false"]);
    let tracked = root.join("tracked");
    let index = root.join(".git/index");
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let touch = |path: &Path| {
        fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .set_modified(time)
    };
    fs::write(&tracked, "old\n")?;
    touch(&tracked)?;
    commit(root);
    fs::write(&tracked, "new\n")?;
    touch(&tracked)?;
    touch(&index)?;
    fs::write(root.join("untracked"), "new file")?;
    let s = git::index(root, &Compare::branch())?;
    assert!(!s.bulk);
    assert_eq!(s.changes["tracked"].kind, 'M');
    let stats = git::stats(&s)?;
    assert_eq!((stats["tracked"].plus, stats["tracked"].minus), (1, 1));
    assert_eq!(index.metadata()?.modified()?, time);
    Ok(())
}

#[test]
fn the_index_can_be_either_endpoint_without_touching_the_checkout() -> Result<()> {
    use crate::{
        git::Local,
        history::{self, Request},
        search::{Area, Options},
    };
    let dir = init();
    let root = dir.path();
    let staged = Local::Staged.comparison();
    let unstaged = Local::Unstaged.comparison();
    fs::write(root.join("both"), "keep\nold\n")?;
    run(root, &["add", "both"]);
    assert_eq!(git::index(root, &staged)?.changes["both"].kind, 'A');
    commit(root);
    fs::write(root.join("both"), "keep\nindexed\n")?;
    fs::write(root.join("gone"), "added\n")?;
    run(root, &["add", "."]);
    fs::remove_file(root.join("gone"))?;
    fs::write(root.join("both"), "keep\nworking\n")?;
    fs::write(root.join("untracked"), "new\n")?;
    fs::write(root.join("intent"), "future\n")?;
    run(root, &["add", "-N", "intent"]);
    let index = || fs::read(root.join(".git/index"));
    let before = index()?;
    let combined = git::index(root, &Local::All.comparison())?;
    assert_eq!(combined.partial, ["both".into(), "gone".into()].into());
    assert!(!combined.changes.contains_key("gone"));
    for (cmp, base, expected, other) in [
        (&staged, false, "old", "working"),
        (&unstaged, true, "working", "old"),
    ] {
        cmp.check(root)?;
        let s = git::index(root, cmp)?;
        assert_eq!(s.changes["gone"].kind, if base { 'D' } else { 'A' });
        assert_eq!(s.files.iter().any(|p| p == "gone"), !base);
        assert_eq!(s.changes.contains_key("untracked"), base);
        assert_eq!(s.files.iter().any(|p| p == "intent"), base);
        assert_eq!(s.changes.contains_key("intent"), base);
        assert_eq!(
            git::contents(root, s.revision(base), "both")?,
            b"keep\nindexed\n"
        );
        assert_eq!(git::stats(&s)?["both"], git::Counts { plus: 1, minus: 1 });
        let options = Options {
            area: Area::ChangedLines,
            ..Default::default()
        };
        let hits = search::grep(&s, "indexed", base, &options, || false)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "both");
        assert_eq!(hits[0].line, Some(1));
        assert!(search::grep(&s, other, base, &options, || false)?.is_empty());
        let mut bytes = vec![];
        git::patch::write(&s, "both", None, &mut bytes, || false)?;
        let patch = String::from_utf8(bytes)?;
        assert!(patch.contains(expected) && !patch.contains(other));
        assert!(patch.contains(if base { "-indexed" } else { "+indexed" }));
        let blame = |line| {
            history::load(
                &s,
                Request::Line {
                    path: "both".into(),
                    base,
                    line,
                },
                1,
                || false,
            )
        };
        assert_eq!(blame(0)?.rows[0].id, git::resolve(root, "HEAD")?);
        assert!(blame(1).is_err());
    }
    assert_eq!(index()?, before);
    assert_eq!(fs::read(root.join("both"))?, b"keep\nworking\n");
    let old = git::index(root, &staged)?;
    run(root, &["add", "both"]);
    assert_ne!(
        old.changes["both"],
        git::index(root, &staged)?.changes["both"]
    );
    Ok(())
}

#[test]
fn definition_fallback_skips_calls_before_the_limit_and_selects_the_identifier() -> Result<()> {
    let dir = init();
    let root = dir.path();
    fs::write(
        root.join("bindings.ts"),
        "export function f(x: number) {}\n".repeat(search::LIMIT + 1),
    )?;
    fs::write(
        root.join("calls.py"),
        "    return f(item)\n".repeat(search::LIMIT + 1),
    )?;
    fs::write(
        root.join("math.py"),
        "\u{feff}# def f(item):\r\ndef f(item):\r\n",
    )?;
    commit(root);
    let s = git::index(root, &Compare::snapshot("HEAD".into()))?;
    let options = &search::Options::definition(crate::language::Language("Python"));
    for mut hits in [
        search::disk_grep(root, "f", options, || false)?,
        search::grep(&s, "f", false, options, || false)?,
    ] {
        assert_eq!(hits.len(), 1);
        let h = &mut hits[0];
        assert_eq!((h.path.as_str(), h.line, h.column), ("math.py", Some(1), 4));
        assert_eq!(h.take_match().as_deref(), Some("f"));
    }
    Ok(())
}

#[test]
fn comparison_and_search_do_not_switch_checkout() -> Result<()> {
    let t = sample();
    let root = t.path();
    let cmp = Compare {
        base: "HEAD".into(),
        target: "main".into(),
    };
    let s = git::index(root, &cmp)?;
    assert_eq!(s.changes.len(), 1);
    assert!(!s.files.iter().any(|p| p == "src/new.rs"));
    let definitions = search::Options::definition(crate::language::Language("Rust"));
    let hits = search::grep(&s, "alpha", false, &definitions, || false)?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "src/lib.rs");
    assert_eq!(hits[0].line, Some(0));
    let old = search::grep(&s, "beta", true, &definitions, || false)?;
    assert!(old[0].base);
    assert_eq!(git::line(root, &["branch", "--show-current"])?, "feature");
    assert!(fs::read_to_string(root.join("src/lib.rs"))?.contains("beta"));
    assert_eq!(
        search::paths::files(&s, "srs:2", true, || false)[0].line,
        Some(1)
    );
    Ok(())
}
#[test]
fn changed_search_respects_rename_side_and_unicode_columns() -> Result<()> {
    use search::{Kind, Options, grep};
    let t = sample();
    let prefix = format!("éled catα {}\t", "Å😺".repeat(2200));
    let text = format!("{prefix}cat 123\ncatfish CAT λcat caté\n");
    fs::write(t.path().join("src/long.txt"), format!("\u{feff}{text}"))?;
    let s = git::index(t.path(), &Compare::branch())?;
    let mut options = Options {
        area: search::Area::ChangedFiles,
        ..Default::default()
    };
    assert!(grep(&s, "unchanged", false, &options, || false)?.is_empty());
    assert_eq!(
        grep(&s, "move me", false, &options, || false)?[0].path,
        RENAMED
    );
    assert_eq!(
        grep(&s, "move me", true, &options, || false)?[0].path,
        "former.txt"
    );
    options.case = true;
    options.word = true;
    let mut hits = grep(&s, "cat", false, &options, || false)?;
    assert_eq!(hits.len(), 1);
    let hit = &mut hits[0];
    assert_eq!(hit.column, prefix.encode_utf16().count());
    let jump = crate::document::Jump::Line {
        side: 1,
        line: hit.line.unwrap(),
        column: hit.column,
    };
    let t = Text::single(&text, "txt", 1);
    let mut view = crate::view::View::default();
    view.land(&t, jump, hit.take_match().as_deref());
    let found = view.selection.unwrap();
    assert_eq!(found.text(&t), "cat");
    assert!(found.editable_range(&t).is_none());
    let mut reading = found;
    reading.move_key(
        &t,
        eframe::egui::Key::ArrowRight,
        Default::default(),
        (10, &Default::default()),
        &mut None,
    );
    assert!(reading.empty());
    assert!(reading.editable_range(&t).is_none());
    view.land(&t, jump, Some("stale"));
    assert!(view.selection.is_none());
    options.kind = Kind::Regex;
    assert_eq!(grep(&s, "cat [0-9]+", false, &options, || false)?.len(), 1);
    assert!(grep(&s, "[", false, &options, || false).is_err());
    Ok(())
}

#[test]
fn changed_lines_filter_before_capping_and_follow_each_revision() -> Result<()> {
    let dir = init();
    let root = dir.path();
    // Force paged comparison, with more unchanged matches than the result limit.
    let mut body = (0..51000)
        .map(|i| format!("item {i}\n"))
        .collect::<String>();
    body.push_str("item removed");
    fs::write(root.join("old.txt"), &body)?;
    fs::write(root.join("gone"), "item deleted")?;
    fs::write(root.join("single"), "item kept\nitem A\n")?;
    commit(root);
    fs::rename(root.join("old.txt"), root.join(RENAMED))?;
    fs::write(
        root.join(RENAMED),
        body.replace("item 2049\n", "item inserted\nitem 2049\n")
            .replace("item removed", "item added"),
    )?;
    fs::remove_file(root.join("gone"))?;
    fs::write(root.join("new"), "item new")?;
    fs::write(root.join("single"), "item kept\nitem B\n")?;
    let cmp = Compare {
        base: "main".into(),
        target: String::new(),
    };
    let check = |cmp: &Compare| -> Result<()> {
        let s = git::index(root, cmp)?;
        let hits = |base| -> Result<Vec<_>> {
            let options = search::Options {
                area: search::Area::ChangedLines,
                ..Default::default()
            };
            let mut list = search::grep(&s, "item", base, &options, || false)?
                .into_iter()
                .map(|hit| (hit.path, hit.line.unwrap()))
                .collect::<Vec<_>>();
            list.sort();
            Ok(list)
        };
        assert_eq!(
            hits(false)?,
            [
                (RENAMED.into(), 2049),
                (RENAMED.into(), 51001),
                ("new".into(), 0),
                ("single".into(), 1)
            ]
        );
        assert_eq!(
            hits(true)?,
            [
                ("gone".into(), 0),
                ("old.txt".into(), 51000),
                ("single".into(), 1)
            ]
        );
        Ok(())
    };
    check(&cmp)?;
    run(root, &["switch", "-qc", "feature"]);
    commit(root);
    fs::write(root.join("single"), "unrelated")?;
    check(&Compare {
        target: "feature".into(),
        ..cmp
    })
}

#[test]
fn copied_patches_apply_in_isolation_and_leave_the_index_alone() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let original = (0..35).map(|i| format!("item {i}\r\n")).collect::<String>() + "old";
    fs::write(root.join("old.txt"), &original)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("old.txt", root.join("link"))?;
    commit(root);
    let index = || fs::read(root.join(".git/index"));
    let before = index()?;
    fs::remove_file(root.join("old.txt"))?;
    fs::write(
        root.join(RENAMED),
        original
            .replace("item 3\r", "changed early\r")
            .replace("old", "new"),
    )?;
    fs::write(root.join("untracked"), "new")?;
    fs::write(root.join("binary"), [0, 1, 200, 3])?;
    #[cfg(unix)]
    {
        fs::remove_file(root.join("link"))?;
        fs::write(root.join("link"), "plain\ntext\n")?;
    }
    let s = git::index(root, &Compare::branch())?;
    let patch = |path, hunk| -> Result<_> {
        let mut data = vec![];
        git::patch::write(&s, path, hunk, &mut data, || false)?;
        git::run(
            git::git(root).args(["apply", "--cached", "--check", "-"]),
            Some(data.clone()),
        )?;
        Ok(String::from_utf8(data)?)
    };
    let early = patch(RENAMED, Some((1, 3)))?;
    assert!(early.contains("+changed early\r\n") && !early.contains("+new"));
    let late = patch(RENAMED, Some((0, 35)))?;
    assert!(late.contains("+new\n") && !late.contains("changed early"));
    assert!(patch(RENAMED, Some((1, 18))).is_err());
    assert!(patch("untracked", Some((1, 0)))?.contains("+new"));
    assert!(patch("binary", None)?.contains("GIT binary patch"));
    #[cfg(unix)]
    {
        assert!(patch("link", None)?.contains("deleted file mode 120000"));
        let mut out = vec![];
        assert!(git::patch::write(&s, "link", Some((0, 0)), &mut out, || false).is_err());
        assert!(out.is_empty());
    }
    assert_eq!(before, index()?);
    Ok(())
}

#[test]
fn a_shallow_tip_is_not_an_initial_commit() -> Result<()> {
    use crate::history::{Request, load};
    let t = init();
    let root = t.path();
    fs::write(root.join("old"), "old\n")?;
    commit(root);
    fs::write(root.join("added"), "new\n")?;
    commit(root);
    let id = git::resolve(root, "HEAD")?;
    // The parent can be present as a separate fetch even when log stops here.
    fs::write(root.join(".git/shallow"), format!("{id}\n"))?;
    let s = git::index(root, &Compare::commit(id.clone()))?;
    assert!(!s.changes.contains_key("old"));
    assert_eq!(
        load(&s, Request::Commit(id), 10, || false)?.rows[0].parent_count,
        1
    );
    let file = load(&s, Request::File("old".into(), false), 10, || false)?;
    assert!(file.shallow && file.rows.is_empty());
    let log = load(&s, Request::History, 10, || false)?;
    assert!(log.shallow && log.rows.len() == 1);
    assert!(Request::History.deepen(&s, || false).is_err());
    let incomplete = load(
        &s,
        Request::Line {
            path: "old".into(),
            base: false,
            line: 0,
        },
        10,
        || false,
    )?;
    assert!(incomplete.shallow && incomplete.rows.is_empty());
    Ok(())
}

#[test]
fn unstaged_history_crosses_a_staged_rename() -> Result<()> {
    use crate::{
        git::Local,
        history::{self, Request},
    };
    let t = init();
    let root = t.path();
    let old = if cfg!(windows) {
        "résumé.txt"
    } else {
        "résumé\x1b.txt"
    };
    fs::write(root.join(old), "original\n")?;
    commit(root);
    run(root, &["mv", old, RENAMED]);
    fs::write(root.join(RENAMED), "edit\noriginal\n")?;
    let s = git::index(root, &Local::Unstaged.comparison())?;
    for base in [true, false] {
        let path = RENAMED.to_string();
        let file = history::load(&s, Request::File(path.clone(), base), 10, || false)?;
        assert_eq!(file.rows[0].path.as_deref(), Some(old));
        let req = Request::Line {
            path,
            base,
            line: usize::from(!base),
        };
        let line = history::load(&s, req, 10, || false)?;
        assert_eq!(line.rows[0].path.as_deref(), Some(old));
        assert_eq!(line.rows[0].line, Some(0));
    }
    Ok(())
}

#[test]
fn history_follows_local_and_committed_renames_to_the_initial_diff() -> Result<()> {
    use crate::history::{Request, load};
    let t = sample();
    let root = t.path();
    let cmp = Compare::branch();
    let s = git::index(root, &cmp)?;
    let line = || Request::Line {
        path: RENAMED.into(),
        line: 0,
        base: false,
    };
    let original = load(&s, line(), 10, || false)?.rows;
    assert_eq!(original[0].path.as_deref(), Some("former.txt"));
    assert_eq!(original[0].line, Some(0));
    assert_eq!(original[0].parent_count, 0);
    let root_diff = git::index(root, &Compare::commit(original[0].id.clone()))?;
    assert_eq!(root_diff.changes["former.txt"].kind, 'A');
    commit(root);
    let s = git::index(root, &cmp)?;
    let request = Request::File(RENAMED.into(), false);
    let first = load(&s, request.clone(), 1, || false)?;
    assert!(first.more && first.rows.len() == 1);
    let complete = load(&s, request, 2, || false)?;
    assert!(!complete.more);
    let history = complete.rows;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].path.as_deref(), Some(RENAMED));
    assert_eq!(history[1].id, original[0].id);
    assert_eq!(load(&s, line(), 10, || false)?.rows[0].id, original[0].id);
    let range = load(&s, Request::Range, 10, || false)?.rows;
    assert_eq!(range.len(), 2);
    assert_eq!(range[0].base, range[1].id);
    assert_eq!(range[1].base, s.left);
    // A commit that races a request belongs to the next scan.
    fs::write(root.join(RENAMED), "other contents")?;
    commit(root);
    let earlier = load(&s, Request::History, 1, || false)?;
    assert_eq!(earlier.rows[0].id, range[0].id);
    Ok(())
}

#[test]
fn filter_file_folder_and_path_across_modes() -> Result<()> {
    let t = sample();
    let root = t.path();
    let s = git::index(root, &Compare::branch())?;
    for (all, q, count) in [
        (false, "Src", 3),
        (true, "SRC", 4),
        (true, "sRc/NE", 1),
        (true, "src rs !same", 2),
        (false, "src, rs, !new", 1),
        (true, "same", 1),
        (false, "same", 0),
        (true, ".bulk", 1),
    ] {
        let filter = Filter {
            all,
            query: q.into(),
            ..Default::default()
        };
        let tree = if all {
            filter.folder(root, &Default::default(), || false, |_| {})
        } else {
            filter.build(&s, &Default::default(), &Default::default())
        };
        let rows = tree.rows(&Default::default(), all);
        assert_eq!(tree.files.len(), count);
        assert_eq!(rows.iter().filter(|r| !r.folder).count(), count);
        if count > 0 {
            assert!(rows[0].open);
        }
    }
    let fuzzy = search::grep(
        &s,
        "sagD",
        false,
        &search::Options {
            kind: search::Kind::Fuzzy,
            ..Default::default()
        },
        || false,
    )?;
    assert!(fuzzy.iter().any(|hit| hit.path == "src/new.rs"));
    Ok(())
}
#[test]
fn diverged_branch_and_worktree() -> Result<()> {
    let t = sample();
    let root = t.path();
    let other = tempfile::tempdir()?;
    run(
        root,
        &["worktree", "add", other.path().to_str().unwrap(), "main"],
    );
    fs::write(other.path().join("unrelated"), "only main")?;
    commit(other.path());
    let mut cmp = Compare::branch();
    let s = git::index(root, &cmp)?;
    assert!(!s.changes.contains_key("unrelated"));
    cmp.base = git::resolve(root, "main")?;
    assert_eq!(git::index(root, &cmp)?.changes["unrelated"].kind, 'D');
    assert_eq!(git::worktrees(root, &|| false)?.len(), 2);
    assert_eq!(
        git::index(other.path(), &Compare::branch())?.changes.len(),
        0
    );
    run(root, &["switch", "--orphan", "separate"]);
    assert_eq!(git::working_base(root, &|| false), None);
    fs::write(root.join("file"), "first")?;
    commit(root);
    assert_eq!(git::working_base(root, &|| false), None);
    Ok(())
}
#[test]
fn default_comparison_follows_the_nearest_local_or_fetched_fork() -> Result<()> {
    let dir = init();
    let root = dir.path();
    fs::write(root.join("base"), "start")?;
    commit(root);
    assert_eq!(git::working_base(root, &|| false), None);
    let remote = "refs/remotes/origin/main";
    run(root, &["update-ref", remote, "HEAD"]);
    fs::write(root.join("local"), "new")?;
    commit(root);
    assert_eq!(git::working_base(root, &|| false).unwrap().0, remote);
    run(root, &["switch", "-qc", "feature"]);
    assert_eq!(
        git::working_base(root, &|| false).unwrap().0,
        "refs/heads/main"
    );
    run(root, &["update-ref", remote, "HEAD"]);
    run(root, &["branch", "-f", "main", "HEAD^"]);
    assert_eq!(git::working_base(root, &|| false).unwrap().0, remote);

    // Updating from a newer upstream must not turn its additions into
    // ours until the merge is committed. A named base remains exact.
    run(root, &["switch", "-qc", "upstream"]);
    fs::write(root.join("upstream"), "incoming")?;
    commit(root);
    run(root, &["update-ref", remote, "HEAD"]);
    run(root, &["switch", "-q", "feature"]);
    fs::write(root.join("topic"), "mine")?;
    commit(root);
    let branch = Compare::branch();
    let before = git::index(root, &branch)?.left.clone();
    run(root, &["merge", "--no-commit", remote]);
    let pending = git::index(root, &branch)?;
    // Viewing a named branch ignores the worktree's pending merge.
    let preview = git::index(root, &Compare::through("refs/heads/feature".into()))?;
    assert_eq!(preview.left, before);
    assert_eq!(preview.right, Some(git::resolve(root, "feature")?));
    assert_eq!(pending.left, git::resolve(root, remote)?);
    assert_eq!(pending.changes.keys().collect::<Vec<_>>(), ["topic"]);
    assert_eq!(
        git::index(root, &Compare::since("refs/heads/main"))?.left,
        git::resolve(root, "main")?
    );
    let historical = Compare {
        base: remote.into(),
        target: "HEAD".into(),
    };
    assert_eq!(git::index(root, &historical)?.left, before);
    commit(root);
    assert_eq!(pending.changes, git::index(root, &branch)?.changes);
    Ok(())
}
#[test]
fn picker_distinguishes_a_branch_from_its_tip_and_checks_both_ends() -> Result<()> {
    use crate::revisions::{History, Kind};
    let dir = init();
    let root = dir.path();
    fs::write(root.join("base"), "start")?;
    commit(root);
    let start = git::resolve(root, "HEAD")?;
    run(root, &["switch", "-qc", "feature"]);
    fs::write(root.join("feature"), "first")?;
    commit(root);
    let first = git::resolve(root, "HEAD")?;
    fs::write(root.join("feature"), "second")?;
    commit(root);
    run(root, &["switch", "-q", "main"]);
    fs::write(root.join("main"), "unrelated edit")?;
    commit(root);
    let main = git::resolve(root, "main")?;
    run(root, &["tag", "-am", "release", "v1"]);
    run(root, &["update-ref", "refs/remotes/origin/main", &main]);
    run(root, &["switch", "--orphan", "separate"]);
    fs::write(root.join("other"), "other root")?;
    commit(root);
    run(root, &["switch", "-q", "feature"]);

    let mut cmp: Compare =
        serde_json::from_str(r#"{"base":"main","target":"feature~1","merge":false}"#)?;
    cmp.qualify(root);
    assert_eq!(cmp.base, "refs/heads/main");
    assert_eq!(cmp.target, "refs/heads/feature~1");
    cmp.check(root)?;
    let index = git::index(root, &cmp)?;
    assert_eq!(index.left, start);
    assert_eq!(index.right.as_ref(), Some(&first));
    assert_eq!(index.changes.keys().collect::<Vec<_>>(), ["feature"]);
    let mut sources = History::load(root, &cmp, true, &|| false)?;
    sources.choose(&cmp, crate::revisions::Pick::After);
    let get = |name: &str| sources.rows.iter().find(|r| r.name == name).unwrap();
    assert!(get("refs/heads/main").disabled.is_none());
    assert_eq!(
        sources.rows[get("refs/heads/main").split.unwrap()].oid,
        start
    );
    assert!(get("refs/remotes/origin/main").disabled.is_none());
    assert!(get(&main).disabled.is_some());
    assert!(get("refs/tags/v1").disabled.is_some());
    assert!(get("refs/heads/separate").disabled.is_some());
    assert!(get(&first).disabled.is_some());
    assert!(get("HEAD").disabled.is_some());
    assert!(get(&start).disabled.is_none());
    assert!(get("").disabled.is_some());
    assert!(
        get(&main)
            .labels
            .iter()
            .any(|&i| sources.rows[i].name == "refs/heads/main")
    );
    let mut targets = sources;
    targets.choose(&cmp, crate::revisions::Pick::Through);
    // Hovering Working tree includes both live layers, but neither
    // the fork nor a commit unique to the other branch.
    let mask = targets
        .included(
            crate::revisions::Pick::Through,
            &cmp,
            (Some(&start), None),
            Some(0),
        )
        .unwrap();
    let included = |name: &str| {
        mask[targets
            .rows
            .iter()
            .position(|row| row.name == name)
            .unwrap()]
    };
    assert!(included("") && included(git::INDEX) && included(&first));
    assert!(!included(&main) && !included(&start));
    assert!(
        targets
            .rows
            .iter()
            .find(|r| r.name == first)
            .unwrap()
            .disabled
            .is_none()
    );
    assert!(
        targets
            .rows
            .iter()
            .find(|r| r.name == start)
            .unwrap()
            .disabled
            .is_some()
    );
    // The corresponding exact commit can't be used across the fork.
    cmp.base = main;
    assert!(cmp.check(root).is_err());
    cmp.base = first;
    let mut targets = History::load(root, &cmp, true, &|| false)?;
    targets.choose(&cmp, crate::revisions::Pick::Through);
    for row in &targets.rows {
        cmp.target.clone_from(&row.name);
        assert_eq!(
            cmp.check(root).is_ok(),
            row.disabled.is_none(),
            "{}",
            row.name
        );
        if row.kind == Kind::Worktree || row.name == "refs/heads/feature" {
            assert!(row.disabled.is_none());
        }
    }
    assert_eq!(git::line(root, &["branch", "--show-current"])?, "feature");
    Ok(())
}

#[test]
fn graph_follows_both_merge_parents_and_allows_head_to_worktree() -> Result<()> {
    use crate::revisions::History;
    let dir = init();
    let root = dir.path();
    let mut cmp = git::Local::All.comparison();
    cmp.check(root)?;
    assert_eq!(History::load(root, &cmp, true, &|| false)?.graph_len(), 2);
    fs::write(root.join("a"), "base")?;
    commit(root);
    run(root, &["switch", "-qc", "topic"]);
    fs::write(root.join("b"), "branch")?;
    commit(root);
    run(root, &["switch", "-q", "main"]);
    fs::write(root.join("c"), "trunk")?;
    commit(root);
    run(root, &["merge", "--no-ff", "-m", "Merge topic", "topic"]);
    cmp.check(root)?;
    let mut graph = History::load(root, &cmp, true, &|| false)?;
    graph.choose(&cmp, crate::revisions::Pick::After);
    assert_eq!(graph.graph_len(), 6);
    assert_eq!(graph.lanes, 2);
    assert!(graph.rows[2].node.merge);
    assert_eq!(graph.rows[2].node.lines.len(), 2);
    assert!(graph.rows[1..].iter().all(|r| r.disabled.is_none()));
    cmp.base = "HEAD^2".into();
    cmp.target = "HEAD".into();
    cmp.check(root)?;
    cmp.base = "HEAD".into();
    assert!(cmp.check(root).is_err());
    Ok(())
}

#[test]
fn initial_commit_and_empty_files() -> Result<()> {
    let t = init();
    let root = t.path();
    fs::write(root.join("blank"), "")?;
    let s = git::index(root, &Compare::branch())?;
    assert_eq!(s.changes["blank"].kind, 'A');
    assert_eq!(git::stats(&s)?["blank"].plus, 0);
    Ok(())
}
#[test]
fn split_and_unified_keep_line_numbers() {
    let t = Text::new(
        "one\nfoo_bar == x\nthree\n",
        "one\nfoo_baz != x\nextra\nthree\n",
        "txt",
    );
    assert_eq!(t.unified.len(), 5);
    assert_eq!(t.split.len(), 4);
    assert_eq!(&*t.lines[1][1].highlights, &[0..7, 8..10]);
    let pair = Text::new("\tlet a = foo(x) + 99;", "\tlet b = foo(y) + 10;", "rs");
    assert_eq!(&*pair.lines[1][0].highlights, &[8..9, 16..17, 21..23]);
    assert_eq!(t.split[2].a, None);
    assert_eq!(t.split[2].b, Some(2));
    assert_eq!(t.split[3].a, Some(2));
    assert_eq!(t.split[3].b, Some(3));
    assert_eq!(
        crate::language::Language::PLAIN.identifier("\t𐐒 hello", 8),
        Some((4, "hello".into()))
    );
}

#[test]
fn change_navigation_reaches_edits_inside_a_long_line() {
    let prefix = "\t🚲e\u{301}".repeat(900);
    let middle = ", value".repeat(512);
    let doc =
        |a: &str, b: &str, more: &str| format!("{prefix}{a}{middle}, {b}\nsame\n{prefix}{more}!\n");
    let t = Text::new(&doc("red", "old", ""), &doc("blue", "new", "added"), "txt");
    let start = crate::selection::columns(&prefix);
    let last = start + 4 + middle.len() + 2;
    assert_eq!(
        &*t.lines[1][0].highlights,
        &[start..start + 4, last..last + 3]
    );
    for split in [false, true] {
        let mut view = crate::view::View {
            split,
            ..Default::default()
        };
        view.jump(&t, None, false, 0);
        assert_eq!(view.anchor.column, start);
        assert!(view.step(&t, false, false));
        assert_eq!((view.anchor.side, view.anchor.column), (1, start));
        assert!(view.step(&t, true, false));
        assert_eq!(view.anchor.row, 0);
    }
}

#[test]
fn split_aligns_wrapped_statements_and_only_emphasizes_the_edit() {
    let t = Text::new(
        "\tlog_order();\n\tlet 总和 = 1;\n\tfinish();\nend\n    sleep(5);\n",
        "if ready {\n\t\tlog_order();\n\t\tlet 总和 = 2;\n\t\tfinish();\n}\nend\n    let key = map.first_key_value()?;\n",
        "rs",
    );
    assert_eq!(
        t.split.iter().map(|r| r.a).collect::<Vec<_>>(),
        [None, Some(0), Some(1), Some(2), None, Some(3), Some(4)]
    );
    assert!(t.split.iter().enumerate().all(|(i, r)| r.b == Some(i)));
    for (side, (line, start)) in [(1, 13), (2, 17)].into_iter().enumerate() {
        let marks: Vec<_> = t.lines[side]
            .iter()
            .enumerate()
            .flat_map(|(i, l)| l.highlights.iter().map(move |span| (i, span.clone())))
            .collect();
        assert_eq!(marks, [(line, start..start + 1)]);
    }
}

#[test]
#[ignore = "uses locally installed clangd"]
fn semantic_navigation() -> Result<()> {
    let t = init();
    let root = t.path();
    fs::write(root.join("sum.h"), "int sum(int a,int b){return a+b;}\n")?;
    fs::write(
        root.join("main.cpp"),
        "#include \"sum.h\"\nint main(){return sum(3,4);}\n",
    )?;
    commit(root);
    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    let pos = lsp::Position {
        language: crate::language::Language::detect("main.cpp", ""),
        path: "main.cpp".into(),
        line: 1,
        column: 19,
        word: "sum".into(),
        base: false,
    };
    let jump = client.lookup(root, &pos, || false)?.unwrap();
    let hover = client.hover(root, &pos, || false)?;
    assert!(hover.text.contains("sum"), "{}", hover.text);
    assert_eq!(jump.path, "sum.h");
    assert_eq!(jump.line, Some(0));
    Ok(())
}

#[test]
#[ignore = "uses locally installed rust-analyzer"]
fn rust_definition_across_modules() -> Result<()> {
    let dir = init();
    let root = dir.path();
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )?;
    fs::write(
        root.join("src/lib.rs"),
        "mod math;\npub fn result() -> i32 { let n = math::sum(3, 5); n }\n",
    )?;
    fs::write(
        root.join("src/math.rs"),
        "pub fn sum(a:i32,b:i32)->i32 { a+b }\n",
    )?;
    commit(root);
    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    let pos = lsp::Position {
        language: crate::language::Language::detect("src/lib.rs", ""),
        path: "src/lib.rs".into(),
        line: 1,
        column: 39,
        word: "sum".into(),
        base: false,
    };
    let start = std::time::Instant::now();
    client.prepare(root, &pos.path, pos.language, || false)?;
    let jump = client.lookup(root, &pos, || false)?.unwrap();
    eprintln!("rust cold definition {:?}", start.elapsed());
    let refs = client.references(root, &pos, || false)?;
    assert!(refs.iter().any(|hit| hit.path == "src/math.rs"));
    assert!(
        refs.iter()
            .any(|hit| hit.path == "src/lib.rs" && &hit.preview[hit.mark.clone().unwrap()] == "sum")
    );
    assert_eq!(jump.path, "src/math.rs");
    assert_eq!(jump.line, Some(0));
    let start = std::time::Instant::now();
    assert_eq!(client.lookup(root, &pos, || false)?.unwrap(), jump);
    eprintln!("rust warm definition {:?}", start.elapsed());
    let var = lsp::Position {
        word: "n".into(),
        column: 29,
        ..pos
    };
    let hint = client.hover(root, &var, || false)?.text;
    assert!(hint.contains("i32"), "{hint}");
    assert!(!root.join("Cargo.lock").exists());
    Ok(())
}

#[test]
#[ignore = "uses locally installed typescript language server"]
fn ts_definition_across_modules() -> Result<()> {
    let dir = init();
    let root = dir.path();
    fs::write(root.join("tsconfig.json"), "{}")?;
    fs::write(
        root.join("main.ts"),
        "import {sum} from './math';\nconst n = sum(3, 5); console.log(n);\n",
    )?;
    fs::write(
        root.join("math.ts"),
        "export function sum(a:number,b:number) { return a+b; }\n",
    )?;
    commit(root);
    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    let pos = lsp::Position {
        language: crate::language::Language::detect("main.ts", ""),
        path: "main.ts".into(),
        line: 1,
        column: 10,
        word: "sum".into(),
        base: false,
    };
    let start = std::time::Instant::now();
    client.prepare(root, &pos.path, pos.language, || false)?;
    let jump = client.lookup(root, &pos, || false)?.unwrap();
    eprintln!("ts cold definition {:?}", start.elapsed());
    assert_eq!(jump.path, "math.ts");
    assert_eq!(jump.line, Some(0));
    let start = std::time::Instant::now();
    assert_eq!(client.lookup(root, &pos, || false)?.unwrap(), jump);
    eprintln!("ts warm definition {:?}", start.elapsed());
    let var = lsp::Position {
        word: "n".into(),
        column: 6,
        ..pos
    };
    let hint = client.hover(root, &var, || false)?.text;
    assert!(hint.contains("number"), "{hint}");
    let dependency = root.join("math.ts");
    fs::write(
        &dependency,
        "export function sum(a:number,b:number) { return String(a+b); }\n",
    )?;
    client.changed(
        root,
        crate::watch::Changes::Paths([(dependency, false)].into()),
    )?;
    let hint = client.hover(root, &var, || false)?.text;
    assert!(hint.contains("string"), "{hint}");
    fs::write(
        root.join(&var.path),
        "import {sum} from './math';\nconst n = 'changed';\n",
    )?;
    client.prepare(root, &var.path, var.language, || false)?;
    let hint = client.hover(root, &var, || false)?.text;
    assert!(
        hint.contains("changed") || hint.contains("string"),
        "{hint}"
    );
    Ok(())
}

#[test]
fn live_notifications_coalesce_writes() -> Result<()> {
    let t = sample();
    let root = t.path();
    let cmp = Compare::branch();
    let s = git::index(root, &cmp)?;
    fs::create_dir_all(root.join("empty/nested"))?;
    let mut watch = None;
    Watch::sync(&mut watch, &s, &cmp, &|| false)?;
    let mut watch = watch.unwrap();
    for _ in 0..15 {
        fs::write(root.join("empty/nested/Cargo.lock"), "x")?;
    }
    assert!(watch.due(&s).is_none());
    // Native notification delivery is asynchronous, especially on macOS.
    let start = std::time::Instant::now();
    while watch.due(&s).is_none() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(start.elapsed() >= std::time::Duration::from_millis(200));
    assert!(watch.due(&s).is_none());
    Ok(())
}

#[test]
fn branch_comparisons_follow_both_refs_without_watching_the_checkout() -> Result<()> {
    let dir = sample();
    let root = dir.path();
    let cmp = Compare {
        base: "refs/heads/main".into(),
        target: "refs/heads/feature".into(),
    };
    let s = git::index(root, &cmp)?;
    let mut watch = None;
    Watch::sync(&mut watch, &s, &cmp, &|| false)?;
    let mut watch = watch.unwrap();
    let mut changed = |path: &str| {
        watch
            .relevant(&s, Changes::Paths([(root.join(path), true)].into()))
            .is_some()
    };
    assert!(changed(".git/refs/heads/feature"));
    assert!(changed(".git/refs/heads/main"));
    assert!(!changed(".git/refs/heads/unrelated"));
    assert!(!changed(".git/index"));
    assert!(!changed("src/lib.rs"));
    let fixed = Compare {
        base: s.left.clone(),
        target: s.right.clone().unwrap(),
    };
    let mut watch = None;
    Watch::sync(&mut watch, &s, &fixed, &|| false)?;
    assert!(watch.is_none());
    Ok(())
}

#[test]
fn live_notifications_filter_detached_worktree_noise() -> Result<()> {
    let t = sample();
    let linked = tempfile::tempdir()?;
    let root = linked.path();
    run(
        t.path(),
        &[
            "worktree",
            "add",
            "--detach",
            root.to_str().unwrap(),
            "HEAD",
        ],
    );
    let cmp = Compare::branch();
    let s = git::index(root, &cmp)?;
    let mut watch = None;
    Watch::sync(&mut watch, &s, &cmp, &|| false)?;
    let mut watch = watch.unwrap();
    let common = root.join(git::line(root, &["rev-parse", "--git-common-dir"])?);
    let private = root.join(git::line(root, &["rev-parse", "--git-dir"])?);
    assert_ne!(common, private);
    fs::create_dir(root.join("ignored"))?;
    fs::write(root.join("ignored/build.log"), "log")?;
    let noise = [
        (private.join("index.lock"), true),
        (common.join("index"), false),
        (common.join("FETCH_HEAD"), true),
        (common.join("logs/HEAD"), false),
        (common.join("refs/heads/feature"), false),
        (root.join("src"), false),
        (root.join("src/.temp-gone"), true),
        (root.join("ignored/build.log"), true),
    ];
    let mut batch = noise
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>();
    assert!(watch.relevant(&s, Changes::Paths(batch.clone())).is_none());
    for path in [
        private.join("HEAD"),
        private.join("index"),
        common.join("refs/heads/main"),
        common.join("packed-refs"),
    ] {
        let changes = watch
            .relevant(&s, Changes::Paths([(path, true)].into()))
            .unwrap();
        assert!(matches!(changes, Changes::Paths(p) if p.is_empty()));
    }
    let edit = root.join("src/lib.rs");
    batch.insert(edit.clone(), false);
    let changes = watch.relevant(&s, Changes::Paths(batch)).unwrap();
    assert!(changes.affects(&s, &s, "src/lib.rs"));
    assert!(!changes.affects(&s, &s, "src/same.rs"));
    assert!(matches!(changes, Changes::Paths(p) if p.len() == 1 && p.contains_key(&edit)));
    fs::rename(root.join("src"), root.join("moved"))?;
    let paths = [(root.join("src"), false), (root.join("moved"), true)];
    let changes = watch.relevant(&s, Changes::Paths(paths.into())).unwrap();
    assert!(changes.affects(&s, &s, "src/lib.rs"));
    assert!(changes.affects(&s, &s, "moved/lib.rs"));
    assert!(matches!(
        watch.relevant(&s, Changes::All),
        Some(Changes::All)
    ));
    Ok(())
}

#[test]
fn live_notifications_distinguish_edits_from_tree_changes() -> Result<()> {
    let t = sample();
    let root = t.path();
    let cmp = Compare::branch();
    let before = git::index(root, &cmp)?;
    fs::write(
        root.join("src/lib.rs"),
        "pub fn zeta() {}\nfn main(){zeta();}\n",
    )?;
    let after = git::index(root, &cmp)?;
    assert_eq!(before.changes, after.changes);
    let edit = Changes::Paths([(root.join("src/lib.rs"), false)].into());
    assert!(edit.affects(&before, &after, "src/lib.rs"));
    assert!(!edit.affects(&before, &after, "src/new.rs"));
    let metadata = Changes::Paths(Default::default());
    fs::remove_file(root.join("src/lib.rs"))?;
    let deleted = git::index(root, &cmp)?;
    assert!(metadata.affects(&after, &deleted, "src/lib.rs"));
    let head = git::index(
        root,
        &Compare {
            base: "HEAD".into(),
            target: String::new(),
        },
    )?;
    assert!(metadata.affects(&deleted, &head, "src/same.rs"));
    assert!(Changes::All.affects(&after, &after, "src/same.rs"));
    Ok(())
}

#[test]
fn bulk_import_lists_paths_and_skips_generated_counts() -> Result<()> {
    let dir = init();
    let root = dir.path();
    fs::write(root.join(".gitattributes"), "*.data generated\n")?;
    fs::write(root.join("old.data"), "first\n")?;
    commit(root);
    fs::create_dir(root.join("gen"))?;
    fs::rename(root.join("old.data"), root.join("gen/new.data"))?;
    for i in 0..4096 {
        fs::write(root.join(format!("gen/{i}.data")), "")?;
    }
    fs::write(root.join("source.txt"), "count me\n")?;
    let s = git::index(root, &Compare::branch())?;
    assert!(s.bulk);
    assert_eq!(s.changes.len(), 4099);
    assert_eq!(s.changes["gen/new.data"].kind, 'A');
    assert_eq!(s.changes["old.data"].kind, 'D');
    let stats = git::stats(&s)?;
    assert_eq!(stats.len(), 1);
    assert_eq!(stats["source.txt"].plus, 1);
    let summary = crate::app::change_summary(&s, &stats);
    assert!(summary.contains("Line totals for 1 of 4099 changed files"));
    assert!(summary.contains("excluded from rename detection"));
    let unavailable = crate::app::change_summary(&s, &Default::default());
    assert!(unavailable.contains("Line counts unavailable"));
    assert!(!unavailable.contains("Added"));
    let tree = Filter::default().build(&s, &Default::default(), &stats);
    assert!(!tree.rows(&Default::default(), false)[0].open);
    assert_eq!(
        Filter {
            query: "gen/4095".into(),
            ..Default::default()
        }
        .build(&s, &Default::default(), &stats)
        .files
        .len(),
        1
    );
    Ok(())
}

#[test]
fn common_rows_can_have_different_syntax() {
    let line = "let total = 31;";
    let tail = format!("{line}\n// {} */\n{line}", "λ".repeat(4_000));
    let t = Text::new(&format!("/*\n{tail}"), &tail, "rs");
    let rust = t.file_info.language;
    t.colorize(rust, || false, || {});
    let styles = t.styles(rust).unwrap();
    assert_ne!(styles.get(0, 1), styles.get(1, 0));
    assert_eq!(styles.get(0, 3).unwrap(), styles.get(1, 2).unwrap());
    assert!(styles.get(0, 3).unwrap().len() > 1);
}

#[test]
fn autosave_keeps_visible_colors_but_reparses_past_a_new_comment() {
    use crate::document::Mode;
    use std::sync::Arc;
    let src = "let total = 31;\n".repeat(150);
    let mut t = Text::new(&src, &src, "rs");
    t.allow_input(Mode::Compare);
    let rust = t.file_info.language;
    t.colorize(rust, || false, || {});
    let original = t.styles(rust).unwrap();
    let data = src.replacen("let total", "/* 食品", 1);
    let t = Arc::new(t).edited(&data, Mode::Compare, false, 1);
    let early = t.styles(rust).unwrap();
    assert_eq!(early.get(1, 120), original.get(1, 120));
    t.colorize(rust, || false, || {});
    let ready = t.styles(rust).unwrap();
    assert_eq!(ready.get(0, 120), original.get(0, 120));
    assert_ne!(ready.get(1, 120), original.get(1, 120));
}

#[test]
fn syntax_does_not_block_the_document() {
    let t = Text::new("fn original() {}", "fn changed() {}", "rs");
    let line = &t.lines[1][0];
    assert_eq!(line.raw, "fn changed() {}");
    let rust = t.file_info.language;
    assert!(t.styles(rust).is_none());
    t.colorize(rust, || true, || {});
    assert!(t.styles(rust).is_none());
    t.colorize(rust, || false, || {});
    assert!(!t.styles(rust).unwrap().get(1, 0).unwrap().is_empty());
    let ts = crate::language::Language("TypeScript");
    assert!(t.styles(ts).is_none());
    t.colorize(ts, || false, || {});
    assert!(t.styles(rust).is_none());
    assert!(t.styles(ts).unwrap().get(1, 0).is_some());
    assert!(t.styles(crate::language::Language::PLAIN).is_none());
}

#[test]
fn single_revision_skips_other_side_and_alignment() {
    use crate::document::Mode::*;
    assert_eq!(crate::document::Mode::only('A'), Some(Current));
    assert_eq!(crate::document::Mode::only('D'), Some(Previous));
    assert_eq!(crate::document::Mode::only('R'), None);
    for kind in ['=', 'M', 'R', 'A', 'D'] {
        assert_eq!(Previous.sides(kind), [kind != 'A', false]);
        assert_eq!(Current.sides(kind), [false, kind != 'D']);
    }
    assert_eq!(Compare.sides('R'), [true, true]);
    for side in 0..2 {
        let t = Text::single("a\nb\n", "rs", side);
        assert!(t.split.is_empty());
        assert!(t.lines[1 - side].is_empty());
        assert_eq!(t.unified.len(), 2);
        for (i, row) in t.unified.iter().enumerate() {
            assert_eq!([row.a, row.b][side], Some(i));
            assert!(!row.changed);
        }
    }
}

#[test]
fn go_to_file_keeps_deletions_and_both_names_of_a_rename() -> Result<()> {
    use crate::files::Files;
    let t = sample();
    let root = t.path();
    fs::remove_file(root.join("src/same.rs"))?;
    let s = git::index(root, &Compare::branch())?;
    let names = |changes| {
        search::paths::files(&s, "", changes, || false)
            .into_iter()
            .map(|h| h.path)
            .collect::<Vec<_>>()
    };
    let all = names(true);
    assert!(all.iter().any(|p| p == "src/same.rs"));
    assert!(all.iter().any(|p| p == "src/new.rs"));
    assert!(!names(false).iter().any(|p| p == "src/same.rs"));
    let renamed = search::paths::files(&s, "former.txt", true, || false);
    assert_eq!(renamed[0].path, RENAMED);
    for scope in [Files::Comparison(s.snapshot), Files::Folder(root.into())] {
        let names = Default::default();
        let lookup = |q| scope.paths(q, true, vec![], &names, || false);
        assert!(lookup("./lib.rs:3")?.is_empty());
        assert_eq!(lookup("lib.rs:3")?[0].location(None), "src/lib.rs:3");
        assert_eq!(
            lookup("./former.txt")?.first().is_some_and(|h| h.base),
            scope.comparison().is_some()
        );
    }
    Ok(())
}

fn routine(name: &str) -> String {
    format!(
        "fn process_{name}() {{\n    let value = read_{name}();\n    check_{name}(value);\n    log_{name}(value);\n    store_{name}(value);\n}}\n"
    )
}
#[test]
fn split_and_merge_across_revisions() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let a = routine("alpha");
    let b = routine("beta");
    let c = routine("gamma");
    fs::write(root.join("source.rs"), format!("{a}\n{b}"))?;
    fs::write(root.join("other.rs"), &c)?;
    commit(root);
    fs::remove_file(root.join("source.rs"))?;
    fs::remove_file(root.join("other.rs"))?;
    fs::write(
        root.join("one.rs"),
        format!(
            "// shared module\n{}\n{}",
            a.replace("check_alpha", "validate_alpha"),
            c.replace("    ", "\t")
        ),
    )?;
    fs::write(root.join("two.rs"), format!("// another module\n{b}"))?;
    // Force independent paths in this fixture, even if Git would pair a split.
    let mut snap = git::index(root, &Compare::branch())?.snapshot;
    let s = std::sync::Arc::get_mut(&mut snap).unwrap();
    s.changes.clear();
    for (path, kind) in [
        ("source.rs", 'D'),
        ("other.rs", 'D'),
        ("one.rs", 'A'),
        ("two.rs", 'A'),
    ] {
        s.changes.insert(
            path.to_owned(),
            git::Change {
                kind,
                ..Default::default()
            },
        );
    }
    let links = crate::moves::detect(s, || false);
    assert_eq!(links["source.rs"].len(), 2);
    assert_eq!(links["one.rs"].len(), 2);
    let first = &links["source.rs"][0];
    assert_eq!((first.here.clone(), first.there.clone()), (0..6, 1..7));
    assert!(first.edited);
    assert!(!first.edited_at(1));
    assert!(first.edited_at(2));
    assert!(links["one.rs"][0].edited_at(3));
    assert!(!links["one.rs"][0].edited_at(4));
    assert_eq!(first.destination(2), 3);
    assert_eq!(first.destination(4), 5);
    assert_eq!(links["one.rs"][0].destination(3), 2);
    assert_eq!(links["one.rs"][0].destination(4), 3);
    assert_eq!(links["source.rs"][1].path, "two.rs");
    assert_eq!(links["source.rs"][1].here, 7..13);
    assert_eq!(links["one.rs"][1].here, 8..14);
    assert!(!links["one.rs"][1].edited);
    assert_eq!(
        crate::moves::at(&links["one.rs"], 1, 9).unwrap().path,
        "other.rs"
    );
    assert!(crate::moves::at(&links["one.rs"], 0, 9).is_none());
    assert!(crate::moves::at(&links["one.rs"], 1, 7).is_none());
    assert!(crate::moves::detect(s, || true).is_empty());
    Ok(())
}

#[test]
fn extraction_from_a_renamed_file_keeps_git_identity() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let keep = format!("{}{}{}", routine("red"), routine("green"), routine("blue"));
    let moved = routine("cyan");
    fs::write(root.join("colors.rs"), format!("{keep}{moved}"))?;
    commit(root);
    let cmp = Compare::branch();
    fs::remove_file(root.join("colors.rs"))?;
    fs::write(root.join("primary.rs"), &keep)?;
    fs::write(root.join("secondary.rs"), &moved)?;
    for cmp in [
        cmp,
        Compare {
            base: "HEAD~1".into(),
            target: "HEAD".into(),
        },
    ] {
        if !cmp.live() {
            commit(root);
            fs::write(root.join("secondary.rs"), "working copy now differs")?;
        }
        let s = git::index(root, &cmp)?;
        assert_eq!(s.changes["primary.rs"].kind, 'R');
        let links = crate::moves::detect(&s, || false);
        assert_eq!(links.len(), 2);
        let incoming = &links["secondary.rs"][0];
        assert_eq!(incoming.path, "colors.rs");
        assert_eq!(s.path_key(&incoming.path, true), Some("primary.rs"));
        assert_eq!(incoming.there, 18..24);
        assert_eq!(links["primary.rs"][0].here, 18..24);
    }
    Ok(())
}
#[test]
fn copies_and_ambiguous_origins_are_not_moves() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let repeated = routine("repeat");
    let retained = routine("retained");
    fs::write(root.join("first.rs"), format!("{repeated}{retained}"))?;
    fs::write(
        root.join("second.rs"),
        format!("{repeated}{}", routine("unique")),
    )?;
    commit(root);
    fs::write(root.join("first.rs"), &retained)?;
    fs::write(root.join("second.rs"), routine("unique"))?;
    fs::write(root.join("third.rs"), format!("{retained}{repeated}"))?;
    let s = git::index(root, &Compare::branch())?;
    assert!(crate::moves::detect(&s, || false).is_empty());
    Ok(())
}

#[test]
fn batch_reader_skips_oversize_and_handles_unusual_names() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let path = "a: space\nline";
    // A Git tree can contain names the host filesystem cannot check out.
    let blob = git::run(
        git::git(root).args(["hash-object", "-w", "--stdin"]),
        Some(b"x\0y".to_vec()),
    )?;
    let entry = format!(
        "100644 blob {}\t{path}\0",
        std::str::from_utf8(&blob)?.trim()
    );
    let tree = git::run(
        git::git(root).args(["mktree", "-z"]),
        Some(entry.into_bytes()),
    )?;
    let rev = std::str::from_utf8(&tree)?.trim();
    let mut blobs = git::Objects::new(root)?;
    assert!(blobs.read(rev, path, 2)?.is_none());
    assert!(blobs.read(rev, "missing", 10)?.is_none());
    assert_eq!(blobs.read(rev, path, 3)?.unwrap(), b"x\0y");
    Ok(())
}

#[test]
fn moves_preserve_diff_colors_and_text_positions() -> Result<()> {
    use crate::{document::Mode, search::Hit, view::View};
    use eframe::egui::{Color32, Context, RawInput, Rect, Shape, pos2, vec2};
    let dir = init();
    let root = dir.path();
    let header = "use crate::plan::PlanOptions;\n\n";
    let old = format!("{header}{}", routine("alpha"));
    let new = format!("{header}{}", routine("beta"));
    fs::write(root.join("active.rs"), &old)?;
    fs::write(root.join("source.rs"), &new)?;
    commit(root);
    fs::write(root.join("active.rs"), &new)?;
    fs::write(root.join("source.rs"), header)?;
    fs::write(root.join("destination.rs"), &old)?;
    let snapshot = git::index(root, &Compare::branch())?;
    let links = crate::moves::detect(&snapshot, || false);
    let links = &links["active.rs"];
    assert_eq!(links.len(), 2);
    assert!(
        links
            .iter()
            .all(|l| l.here.start == 2 && l.there.start == 2),
        "{links:?}"
    );
    let t = std::sync::Arc::new(Text::new(&old, &new, "rs"));
    for split in [false, true] {
        let draw = |links: &[crate::moves::Link]| {
            let mut view = View {
                mode: Mode::Compare,
                split,
                split_fraction: 0.5,
                ..Default::default()
            };
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(1280., 720.))),
                ..Default::default()
            };
            let output = Context::default().run_ui(input, |ui| {
                view.show(
                    ui,
                    &t,
                    &Hit::file("active.rs"),
                    None,
                    links,
                    TextInput::Blocked,
                );
            });
            let mut colors = vec![];
            let mut text = vec![];
            for shape in &output.shapes {
                match &shape.shape {
                    Shape::Rect(r) if r.fill != Color32::TRANSPARENT => colors.push(r.fill),
                    Shape::Text(s) => text.push((s.pos, s.galley.text().to_owned())),
                    _ => {}
                }
            }
            output.drop_without_applying_deltas();
            (colors, text)
        };
        let (colors, mut text) = draw(links);
        let labels: Vec<_> = text
            .extract_if(.., |(_, t)| t.starts_with("Moved "))
            .map(|(_, t)| t)
            .collect();
        assert_eq!((colors, text), draw(&[]));
        if !split {
            assert_eq!(
                labels,
                ["Moved to destination.rs:3", "Moved from source.rs:3"]
            );
        }
    }
    Ok(())
}

#[test]
fn split_context_menu_keeps_the_selection_and_targets_the_clicked_symbol() {
    use crate::{
        document::Mode,
        search::Hit,
        selection::Selection,
        view::{TextAction, View},
    };
    use eframe::egui::{
        Context, Event, OutputCommand, PointerButton, RawInput, Rect, Shape, pos2, vec2,
    };
    let text = std::sync::Arc::new(Text::new("sunshine(message)", "storm(message)", "rs"));
    let mut snapshot = git::Snapshot::default();
    snapshot.changes.insert(
        "new.rs".into(),
        git::Change {
            kind: 'R',
            old: Some("old.rs".into()),
            ..Default::default()
        },
    );
    let ctx = Context::default();
    let mut view = View {
        mode: Mode::Compare,
        split: true,
        split_fraction: 0.5,
        selection: Some(Selection {
            pane: Some(0),
            head: (0, 8),
            ..Default::default()
        }),
        ..Default::default()
    };
    let frame = |view: &mut View, events, target: &str| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(940., 440.))),
            events,
            ..Default::default()
        };
        let mut jump = None;
        let output = ctx.run_ui(input, |ui| {
            jump = view.show(
                ui,
                &text,
                &Hit::file("new.rs"),
                Some(&snapshot),
                &[],
                TextInput::Hover,
            );
        });
        assert!(
            !output
                .platform_output
                .commands
                .iter()
                .any(|cmd| matches!(cmd, OutputCommand::CopyText(_)))
        );
        let button = output.shapes.iter().find_map(|s| match &s.shape {
            Shape::Text(t) if t.galley.text() == target => Some(t.pos + vec2(4., 4.)),
            _ => None,
        });
        output.drop_without_applying_deltas();
        (jump, button)
    };
    let click = |view: &mut View, pos, button| {
        let event = |pressed| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Default::default(),
        };
        frame(view, vec![Event::PointerMoved(pos), event(true)], "");
        frame(view, vec![event(false)], "").0
    };
    frame(&mut view, vec![], "");
    for action in ["Copy", "Go to definition", "Select all"] {
        click(&mut view, pos2(85., 11.), PointerButton::Secondary);
        let (idle, button) = frame(&mut view, vec![], action);
        assert!(idle.is_none());
        assert_eq!(view.selection.unwrap().text(&text), "sunshine");
        let jump = click(&mut view, button.unwrap(), PointerButton::Primary);
        match (action, jump) {
            ("Copy", Some(TextAction::Copy(selection))) => {
                assert_eq!(selection.text(&text), "sunshine")
            }
            ("Go to definition", Some(TextAction::Navigate(p, lsp::Target::Definition))) => {
                assert!(p.base);
                assert_eq!(p.path, Path::new("old.rs"));
                assert_eq!(p.word, "sunshine");
            }
            ("Select all", None) => assert_eq!(view.selection.unwrap().whole, Some(0)),
            _ => panic!("Unexpected response to {action}"),
        }
        frame(&mut view, vec![], "");
    }
}

#[test]
fn minimap_clicks_use_the_full_width_and_reflow_keeps_the_top_line() {
    use crate::{document::Mode, search::Hit, view::View};
    use eframe::egui::{Context, Event, Modifiers, PointerButton, RawInput, Rect, pos2, vec2};
    let text = std::sync::Arc::new(Text::single(
        &format!("{}\n", "token ".repeat(35)).repeat(500),
        "txt",
        1,
    ));
    let ctx = Context::default();
    let mut view = View {
        wrap: true,
        minimap: true,
        mode: Mode::Current,
        ..Default::default()
    };
    let frame = |view: &mut View, events| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(940., 440.))),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            view.show(
                ui,
                &text,
                &Hit::file("example.txt"),
                None,
                &[],
                TextInput::Hover,
            );
        })
        .drop_without_applying_deltas();
    };
    frame(&mut view, vec![]);
    // Well inside the overview, away from the narrow scrollbar at the edge.
    let pos = pos2(870., 220.);
    let press = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    frame(&mut view, vec![Event::PointerMoved(pos), press(true)]);
    frame(&mut view, vec![press(false)]);
    frame(&mut view, vec![]);
    let row = view.top();
    assert!((240..251).contains(&row), "landed on row {row}");
    view.wrap = false;
    frame(&mut view, vec![]);
    assert_eq!(view.top(), row);
    view.wrap = true;
    frame(&mut view, vec![]);
    assert_eq!(view.top(), row);
    view.offset = Some(vec2(0., 1e6));
    frame(&mut view, vec![]);
    assert_eq!(view.top(), text.unified.len() - 1);
    assert!(view.scroll.y > view.top() as f32 * crate::view::HEIGHT);
    view.wrap = false;
    frame(&mut view, vec![]);
    assert_eq!(view.top(), text.unified.len() - 1);
}

#[test]
fn overscroll_is_manual_and_dragging_below_the_file_selects_to_eof() {
    use crate::{document::Mode, search::Hit, view::View};
    use eframe::egui::{Context, Event, PointerButton, RawInput, Rect, pos2, vec2};
    let text = std::sync::Arc::new(Text::single(&"example\n".repeat(12), "txt", 1));
    let ctx = Context::default();
    let mut view = View {
        mode: Mode::Current,
        ..Default::default()
    };
    let frame = |view: &mut View, events| {
        ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(940., 440.))),
                events,
                ..Default::default()
            },
            |ui| {
                view.show(
                    ui,
                    &text,
                    &Hit::file("file.txt"),
                    None,
                    &[],
                    TextInput::Hover,
                );
            },
        )
        .drop_without_applying_deltas();
    };
    view.jump(&text, Some(11), false, 0);
    frame(&mut view, vec![]);
    assert_eq!(view.top(), 0);
    view.offset = Some(vec2(0., 1e6));
    frame(&mut view, vec![]);
    assert_eq!(view.top(), 11);
    let pos = pos2(52., 11.);
    frame(
        &mut view,
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ],
    );
    frame(&mut view, vec![Event::PointerMoved(pos2(52., 250.))]);
    assert_eq!(view.selection.unwrap().text(&text), "example");
}

#[test]
fn listing_distinguishes_tag_like_names_and_missing_staged_files() -> Result<()> {
    let dir = init();
    let root = dir.path();
    for path in ["R present", "removed", "renamed"] {
        fs::write(root.join(path), path)?;
    }
    commit(root);
    fs::remove_file(root.join("removed"))?;
    fs::rename(root.join("renamed"), root.join("H moved"))?;
    fs::write(root.join("gone"), "added then removed")?;
    run(root, &["add", "gone"]);
    fs::remove_file(root.join("gone"))?;
    let s = git::index(root, &Compare::branch())?;
    assert_eq!(s.files, ["H moved", "R present"]);
    assert_eq!(s.changes["removed"].kind, 'D');
    assert_eq!(s.changes["H moved"].old.as_deref(), Some("renamed"));
    assert!(!s.changes.contains_key("gone"));
    Ok(())
}

#[test]
fn all_files_browses_the_directory_independently_of_the_comparison() -> Result<()> {
    let dir = sample();
    let root = dir.path();
    fs::create_dir_all(root.join("ignored/.empty"))?;
    fs::create_dir_all(root.join("nested/.git"))?;
    fs::write(root.join("nested/child"), "nested")?;
    fs::write(root.join("ignored/.sample"), "first\nα🚲 diskonly\n")?;
    fs::remove_file(root.join("src/lib.rs"))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(".", root.join("loop"))?;

    let all = Filter {
        all: true,
        ..Default::default()
    };
    let mut folds = crate::tree::Expansion::default();
    let visible = |folds: &crate::tree::Expansion| {
        let tree = all.folder(root, folds, || false, |_| {});
        assert!(tree.warning.is_none());
        tree.rows(folds, true)
            .into_iter()
            .map(|r| r.path.to_string())
            .collect::<Vec<_>>()
    };
    let top = visible(&folds);
    assert!(top.iter().any(|p| p == ".git"));
    assert!(top.iter().all(|p| !p.contains('/')));
    folds.expand_to("ignored/.sample");
    folds.expand_to("nested/child");
    folds.expand_to("src/same.rs");
    let rows = visible(&folds);
    let has = |path| rows.iter().any(|p| p == path);
    assert!(has("ignored/.empty") && has("ignored/.sample") && has("nested/child"));
    assert!(has("src/same.rs") && !has("src/lib.rs"));
    assert!(!has("former.txt"));
    #[cfg(unix)]
    {
        use crate::pages::Source;
        assert!(has("loop") && !has("loop/src"));
        assert_eq!(Source::disk(root, "loop")?.all()?, b".");
        assert!(Source::disk(root, "loop/nested/child").is_err());
    }
    fs::create_dir_all(root.join("p,a!"))?;
    fs::create_dir_all(root.join("nested/p,a!"))?;
    fs::write(root.join("p,a!/one"), "first")?;
    fs::write(root.join("nested/p,a!/two"), "second")?;
    let confined = Filter {
        query: "./p,a!/".into(),
        ..all.clone()
    };
    let mut visited = vec![];
    let tree = confined.folder(root, &folds, || false, |p| visited.push(p.to_owned()));
    assert_eq!(tree.files.len(), 1);
    assert_eq!(visited, [root.to_owned(), root.join("p,a!")]);
    let paths =
        search::paths::disk_files(root, "ignored/.sample:2", &Default::default(), || false)?;
    assert_eq!(paths[0].path, "ignored/.sample");
    assert!(paths[0].disk);
    let hits = search::disk_grep(root, "DISKONLY", &Default::default(), || false)?;
    assert_eq!(hits.len(), 1);
    assert!(hits[0].disk);
    assert_eq!(
        (hits[0].path.as_str(), hits[0].line, hits[0].column),
        ("ignored/.sample", Some(1), 4)
    );
    let s = git::index(root, &Compare::branch())?;
    assert_eq!(s.changes["src/lib.rs"].kind, 'D');
    assert!(!s.changes.contains_key("ignored/.sample"));
    Ok(())
}

#[test]
fn overflowing_search_keeps_later_files_in_path_order() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let options = Default::default();
    let query = "line_match";
    for n in (0..30).rev() {
        fs::write(root.join(format!("{n:02}")), "line_match\n".repeat(10))?;
    }
    let hits = search::disk_grep(root, query, &options, || false)?;
    assert_eq!(hits.len(), search::LIMIT);
    for (i, hit) in hits.iter().enumerate() {
        assert_eq!(hit.path, format!("{:02}", i / 10));
        assert_eq!(hit.line, Some(i % 10));
        assert_eq!(hit.lines, 0);
    }
    fs::write(root.join("a.log"), "line_match\n".repeat(5000))?;
    fs::write(root.join("z.rs"), "first\nline_match\n")?;
    commit(root);
    let s = git::index(root, &Compare::snapshot("HEAD".into()))?;
    for hits in [
        search::disk_grep(root, query, &options, || false)?,
        search::grep(&s, query, false, &options, || false)?,
    ] {
        assert_eq!(hits.len(), 32);
        assert!(
            hits[..30]
                .iter()
                .all(|h| h.lines == 10 && h.line == Some(0))
        );
        assert_eq!(hits[30].lines, search::LIMIT + 1);
        assert_eq!(hits[31].path, "z.rs");
        assert_eq!(hits[31].line, Some(1));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn disk_and_git_names_do_not_collide_with_escapes_or_replacement_characters() -> Result<()> {
    use crate::{files, pages::Source, tree::Expansion};
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let temp = TempDir::new()?;
    let root = temp.path();
    let dir = root.join(OsStr::from_bytes(b"folder-\xFE"));
    fs::create_dir(&dir)?;
    let names = [
        (OsStr::from_bytes(b"ab\xff.txt"), "raw-name-result"),
        (OsStr::new(r"ab\xFF.txt"), "escaped-name-result"),
        (OsStr::new("ab�.txt"), "unicode-name-result"),
    ];
    let mut folds = Expansion::default();
    folds.set_all(true);
    for &(name, data) in &names {
        fs::write(dir.join(name), data)?;
    }
    let tree = Filter::default().folder(root, &folds, || false, |_| {});
    assert!(tree.warning.is_none());
    let rows = tree.rows(&folds, true);
    assert_eq!(rows.len(), 4);
    let lookup = |scope: &files::Files, name: &str| {
        scope.paths(name, false, vec![], &Default::default(), || false)
    };
    let folder = files::Files::Folder(root.into());
    for name in [r"a\b", r"a\\b", r"ab\xFF.txt"] {
        fs::write(root.join(name), "")?;
        let hits = lookup(&folder, name)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(files::clipboard(&hits[0].path, None), name);
        assert_eq!(hits[0].relative().as_ref(), Path::new(name));
    }
    run(root, &["init", "-b", "main"]);
    commit(root);
    let s = git::index(root, &Compare::snapshot("HEAD".into()))?;
    let snapshot = files::Files::Comparison(s.snapshot.clone());
    for (name, data) in names {
        let options = Default::default();
        let disk = search::disk_grep(root, data, &options, || false)?;
        let git = search::grep(&s, data, false, &options, || false)?;
        assert_eq!(disk.len(), 1);
        assert_eq!(git.len(), 1);
        let path = &disk[0].path;
        assert_eq!(&git[0].path, path);
        assert_eq!(rows.iter().filter(|r| *r.path == *path).count(), 1);
        let query = format!("{}:1", files::clipboard(path, None));
        for scope in [&folder, &snapshot] {
            let found = lookup(scope, &query)?;
            assert_eq!(found.len(), 1);
            assert_eq!(root.join(found[0].relative()), dir.join(name));
        }
        assert_eq!(Source::disk(root, path)?.all()?, data.as_bytes());
        assert_eq!(
            git::contents(root, s.revision(false), path)?,
            data.as_bytes()
        );
    }
    Ok(())
}

#[test]
fn checkout_preserves_the_index_ignored_files_and_edits_made_after_selection() -> Result<()> {
    use crate::checkout::{Destination, Goal, Plan};
    let t = init();
    let root = t.path();
    fs::write(root.join("file"), "main")?;
    fs::write(root.join(".gitignore"), "build\n")?;
    commit(root);
    run(root, &["switch", "-c", "feature"]);
    fs::write(root.join("file"), "feature")?;
    fs::write(root.join("build"), "from feature")?;
    run(root, &["add", "-f", "build"]);
    commit(root);
    run(root, &["switch", "main"]);
    let prepare = || {
        Plan::prepare(
            root.into(),
            Goal::Branch("feature".into()),
            vec![],
            None,
            || false,
        )
    };
    let plan = prepare()?;
    let choices = git::checkouts(root, &|| false)?;
    assert_eq!(choices.trees[0].branch, "main");
    assert_eq!(
        choices
            .branches
            .iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>(),
        ["feature"]
    );
    let dest = Destination::Existing(plan.choices[0].tree.clone());
    fs::write(root.join("file"), "local")?;
    assert!(plan.apply(&dest).is_err());
    run(root, &["add", "file"]);
    assert!(plan.apply(&dest).is_err());
    assert_eq!(git::line(root, &["show", ":file"])?, "local");
    run(
        root,
        &["restore", "--source=HEAD", "--staged", "--worktree", "file"],
    );
    fs::write(root.join("build"), "ignored")?;
    assert!(plan.apply(&dest).is_err());
    assert_eq!(fs::read(root.join("build"))?, b"ignored");
    assert_eq!(git::line(root, &["branch", "--show-current"])?, "main");
    fs::remove_file(root.join("build"))?;
    fs::write(root.join("extra"), "untracked")?;
    let opened = plan.apply(&dest)?;
    assert_eq!(opened.comparison(), Some(&Compare::branch()));
    assert_eq!(
        git::index(root, opened.comparison().unwrap())?.left,
        git::resolve(root, "main")?
    );
    assert_eq!(fs::read(root.join("extra"))?, b"untracked");
    assert_eq!(fs::read(root.join("file"))?, b"feature");
    assert!(prepare()?.existing_branch().is_some());
    assert!(plan.apply(&dest).is_err());
    Ok(())
}

#[test]
fn checkout_uses_the_clone_without_moving_its_branch_and_protects_detached_commits() -> Result<()> {
    use crate::checkout::{Destination, Goal, Plan};
    use crate::remote::Link;
    let t = init();
    let root = t.path();
    fs::write(root.join("file"), "first")?;
    commit(root);
    let first = git::resolve(root, "HEAD")?;
    fs::write(root.join("file"), "second")?;
    commit(root);
    run(
        root,
        &["remote", "add", "origin", "git@github.com:team/project.git"],
    );
    fs::write(root.join("file"), "wip")?;
    let remote =
        Link::parse(&format!("https://github.com/team/project/commit/{first}"))?.remote("")?;
    let prepare = || {
        Plan::prepare(
            root.into(),
            Goal::Hosted(remote.clone()),
            vec![],
            None,
            || false,
        )
    };
    let plan = prepare()?;
    assert!(plan.choices[0].blocked.is_some());
    let parent = tempfile::tempdir()?;
    let review = parent.path().join("my review");
    let location = plan.apply(&Destination::New(review.clone()))?;
    assert_eq!(git::resolve(&review, "HEAD")?, first);
    assert_eq!(git::line(&review, &["branch", "--show-current"])?, "");
    assert_eq!(git::line(root, &["branch", "--show-current"])?, "main");
    assert_eq!(fs::read(root.join("file"))?, b"wip");
    assert_eq!(fs::read(review.join("file"))?, b"first");
    fs::write(review.join("file"), "private work")?;
    let same = prepare()?;
    let choice = &same.choices[1];
    assert!(choice.blocked.is_none() && same.in_place(&choice.tree));
    let before = git::line(&review, &["reflog"])?;
    same.apply(&Destination::Existing(choice.tree.clone()))?;
    assert_eq!(git::line(&review, &["reflog"])?, before);
    assert_eq!(fs::read(review.join("file"))?, b"private work");
    commit(&review);
    let plan = prepare()?;
    let choice = &plan.choices[1];
    assert!(
        choice
            .blocked
            .as_deref()
            .is_some_and(|s| s.contains("detached"))
    );
    assert!(
        plan.apply(&Destination::Existing(choice.tree.clone()))
            .is_err()
    );
    let cmp = location.comparison().unwrap();
    let old = remote.index(&review, cmp, &|| false)?;
    assert_eq!(old.right.as_ref(), Some(&first));
    assert_ne!(git::resolve(&review, "HEAD")?, first);
    Ok(())
}
