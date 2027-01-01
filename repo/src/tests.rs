use crate::{
    fixtures::*,
    git::{self, Compare},
    watch::{Changes, Watch},
};
use anyhow::Result;
use std::{fs, path::Path, time::SystemTime};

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
    assert_eq!(index, fs::read(root.join(".git/index"))?);
    // Git would save an empty object for the untracked files.
    let empty = ".git/objects/e6/9de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    assert!(!root.join(empty).exists());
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
    assert_eq!(index.metadata()?.modified()?, time);
    Ok(())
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
        git::feed(
            git::git(root).args(["apply", "--cached", "--check", "-"]),
            data.clone(),
            || false,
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
        assert_eq!(file.rows[0].paths, [old]);
        let req = Request::Line {
            path,
            base,
            line: usize::from(!base),
        };
        let line = history::load(&s, req, 10, || false)?;
        assert_eq!(line.rows[0].paths, [old]);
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
    assert_eq!(original[0].paths, ["former.txt"]);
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
    assert_eq!(history[0].paths, [RENAMED]);
    assert_eq!(history[1].id, original[0].id);
    assert_eq!(load(&s, line(), 10, || false)?.rows[0].id, original[0].id);
    let range = load(&s, Request::Range, 10, || false)?.rows;
    assert_eq!(range.len(), 2);
    assert_eq!(range[0].base, range[1].id);
    assert_eq!(range[1].base, s.revision(true).unwrap());
    // A commit that races a request belongs to the next scan.
    fs::write(root.join(RENAMED), "other contents")?;
    commit(root);
    let earlier = load(&s, Request::History, 1, || false)?;
    assert_eq!(earlier.rows[0].id, range[0].id);
    Ok(())
}

#[test]
fn commits_made_since_a_scan_are_told_from_a_change_of_branch() -> Result<()> {
    use crate::{
        git::{Local, Snapshot},
        history::Since,
    };
    let t = init();
    let root = t.path();
    let scan = || git::index(root, &Local::All.comparison());
    let since = |old: &Snapshot| -> Result<Vec<(String, Vec<String>)>> {
        let rows = Since::read(old, &*scan()?, || false)?.arrived;
        Ok(rows.into_iter().map(|c| (c.subject, c.paths)).collect())
    };
    let commit = |message: &str| {
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", message]);
    };
    fs::write(root.join("a"), "1\n")?;
    let unborn = scan()?;
    commit("first");
    let one = |subject: &str, path: &str| (subject.to_owned(), vec![path.to_owned()]);
    assert_eq!(since(&unborn)?, [one("first", "a")]);

    let first = scan()?;
    run(root, &["switch", "-qc", "side"]);
    fs::write(root.join("b"), "2\n")?;
    commit("side");
    assert_eq!(since(&first)?, [one("side", "b")]);
    let side = scan()?;
    run(root, &["switch", "-q", "main"]);
    // A merge is one commit with everything it brought.
    run(root, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    fs::write(root.join("a"), "3\n")?;
    commit("last");
    let rows = [one("last", "a"), one("merge", "b")];
    assert_eq!(since(&first)?, rows);
    assert!(since(&side)?.is_empty());

    let last = scan()?;
    run(root, &["commit", "-q", "--amend", "-m", "amended"]);
    assert_eq!(since(&last)?, [one("amended", "a")]);

    // The first attempt is gone, unlike what is still on another branch.
    let undone = |old: &Snapshot| Since::read(old, &*scan()?, || false).map(|s| s.undone);
    assert_eq!(undone(&last)?, [last.head.clone().unwrap()]);
    assert!(undone(&side)?.is_empty());

    // A rebase only moves the branch once it is done.
    let last = scan()?;
    let _ = git::git(root)
        .args([
            "-c",
            "user.name=Tercet",
            "-c",
            "user.email=test@example.org",
        ])
        .args(["rebase", "-q", "-x", "false", "side"])
        .output()?;
    assert!(!scan()?.operation.is_empty());
    assert_eq!(since(&last)?, [one("amended", "a")]);
    assert_eq!(undone(&last)?.len(), 2);
    Ok(())
}

#[test]
fn a_message_ends_before_its_credits() {
    let message = |body: &str| {
        let commit = crate::history::Commit {
            body: body.into(),
            ..Default::default()
        };
        commit.message().to_owned()
    };
    assert_eq!(message("Co-Authored-By: A <a>\nco-authored-by: B <b>"), "");
    let text = "Why.\n\nCo-authored-by: is a trailer\nof Git";
    assert_eq!(message(text), text);
    assert_eq!(message("Why.\n\nCo-Authored-By: A <a>\n"), "Why.");
}

#[test]
fn changed_text_is_found_where_it_came_and_went() -> Result<()> {
    use crate::history::{Request, changed_text, load};
    let t = init();
    let root = t.path();
    let commit_all = |message: &str| {
        run(root, &["add", "."]);
        run(root, &["commit", "-qm", message]);
    };
    fs::write(root.join("old.rs"), "fn Discount() {}\nfn total() {}\n")?;
    fs::write(root.join("notes"), "discount\n")?;
    fs::write(root.join("logo"), b"\0binary")?;
    commit_all("added");
    run(root, &["mv", "old.rs", RENAMED]);
    commit_all("renamed");
    fs::write(root.join(RENAMED), "fn total() {}\n")?;
    commit_all("removed");
    let s = git::index(root, &Compare::snapshot("HEAD".into()))?;

    let found = changed_text(&s, Request::History, "discount", || false)?;
    let subjects: Vec<_> = found.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(subjects, ["removed", "added"]);
    assert_eq!(found[0].paths, [RENAMED]);
    assert_eq!(found[1].paths, ["notes", "old.rs"]);
    let file = Request::File(RENAMED.into(), false);
    let found = changed_text(&s, file.clone(), "discount", || false)?;
    assert_eq!(found.last().unwrap().paths, ["old.rs"]);
    assert_eq!(load(&s, file, 10, || false)?.rows.len(), 3);

    let touched = |c: &crate::history::Commit| git::touched(root, &c.base, &c.id, &|| false);
    let rows = load(&s, Request::History, 10, || false)?.rows;
    let renamed = &touched(&rows[1])?.changes[RENAMED];
    assert_eq!(renamed.old.as_deref(), Some("old.rs"));
    assert!(
        touched(&rows[2])?
            .changes
            .keys()
            .eq(["logo", "notes", "old.rs"])
    );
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
fn a_bare_repository_shows_its_commits() -> Result<()> {
    let t = sample();
    let bare = t.path().join("ignored/bare");
    let (from, to) = (t.path().to_str().unwrap(), bare.to_str().unwrap());
    run(t.path(), &["clone", "-q", "--bare", from, to]);
    let s = git::index(&bare, &Compare::commit("feature".into()))?;
    assert!(s.changes.contains_key("src/lib.rs"));
    Ok(())
}
#[test]
fn a_deleted_worktree_leaves_its_commits_but_never_shows_another_checkout() -> Result<()> {
    let t = init();
    let main = t.path();
    fs::write(main.join("file"), "one")?;
    fs::write(main.join(".gitattributes"), "*.lock generated\n")?;
    commit(main);
    // Inside the main worktree, where Git would answer for that one instead.
    let root = main.join("agents/a");
    let add = ["worktree", "add", "-qB", "feat", root.to_str().unwrap()];
    run(main, &add);
    fs::write(root.join("file"), "two")?;
    fs::write(root.join("deps.lock"), "")?;
    commit(&root);
    let branch = Compare::through("refs/heads/feat".into());
    let staged = git::Local::Staged.comparison();
    assert_eq!(git::index(&root, &branch)?.changes.len(), 2);

    run(
        main,
        &["worktree", "remove", "--force", root.to_str().unwrap()],
    );
    fs::create_dir_all(root.join("target"))?;
    fs::write(main.join("file"), "staged in main")?;
    run(main, &["add", "file"]);
    let s = git::index(&root, &branch)?;
    assert_eq!(s.changes.len(), 2);
    assert!(s.changes["deps.lock"].deferred);
    let id = s.right.as_deref().unwrap();
    assert_eq!(git::contents(&root, id, "file")?, b"two");
    let counted = git::Objects::new(&root)?.read(id, "file", 100)?;
    assert_eq!(counted.unwrap(), b"two");
    for cmp in [&staged, &Compare::branch(), &Compare::commit("HEAD".into())] {
        assert!(git::index(&root, cmp).is_err());
    }
    assert!(git::contents(&root, git::INDEX, "file").is_err());
    assert!(git::resolve(&root, "HEAD~0").is_err());
    assert_eq!(git::worktrees(&root, &|| false)?[0].branch, "main");
    // The branch can be checked out again from here.
    use crate::checkout::{Destination, Goal, Plan};
    let goal = Goal::Branch("feat".into());
    let plan = Plan::prepare(root.clone(), goal, vec![], None, || false)?;
    let other = tempfile::tempdir()?;
    let new = other.path().join("feat");
    plan.apply(&Destination::New(new.clone()))?;
    assert_eq!(git::index(&new, &staged)?.changes.len(), 0);
    fs::remove_dir_all(new)?;
    run(main, &["worktree", "prune"]);

    // Commits still arrive from other worktrees.
    let mut watch = None;
    Watch::sync(&mut watch, &s, &branch, SystemTime::now(), &|| false)?;
    let feat = dunce::canonicalize(main.join(".git/refs/heads/feat"))?;
    let moved = Changes::Paths([(feat, false)].into());
    assert!(watch.unwrap().relevant(&s, moved).is_some());

    fs::remove_dir_all(&root)?;
    run(main, &add);
    assert_eq!(git::index(&root, &staged)?.changes.len(), 0);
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
    assert_eq!(pending.revision(true).unwrap(), git::resolve(root, remote)?);
    assert_eq!(pending.changes.keys().collect::<Vec<_>>(), ["topic"]);
    assert_eq!(
        git::index(root, &Compare::since("refs/heads/main"))?.revision(true),
        Some(git::resolve(root, "main")?.as_str())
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
    cmp = cmp.qualified(root)?;
    assert_eq!(cmp.base, "refs/heads/main");
    assert_eq!(cmp.target, "refs/heads/feature~1");
    cmp.check(root)?;
    let index = git::index(root, &cmp)?;
    assert_eq!(index.revision(true).unwrap(), start);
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
    // Hovering On disk includes both live layers, but neither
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
    Watch::sync(&mut watch, &s, &cmp, SystemTime::now(), &|| false)?;
    let mut watch = watch.unwrap();
    let start = std::time::Instant::now();
    for _ in 0..15 {
        fs::write(root.join("empty/nested/Cargo.lock"), "x")?;
    }
    assert!(watch.due(&s).is_none());
    // Native notification delivery is asynchronous, especially on macOS.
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
    // The temporary folder of macOS is behind a link.
    let root = &dunce::canonicalize(dir.path())?;
    let cmp = Compare {
        base: "refs/heads/main".into(),
        target: "refs/heads/feature".into(),
    };
    let s = git::index(root, &cmp)?;
    let mut watch = None;
    Watch::sync(&mut watch, &s, &cmp, SystemTime::now(), &|| false)?;
    let changed = |watch: &mut Option<Watch>, path: &str| {
        let changes = Changes::Paths([(root.join(path), true)].into());
        watch.as_mut().unwrap().relevant(&s, changes).is_some()
    };
    assert!(changed(&mut watch, ".git/refs/heads/feature"));
    assert!(changed(&mut watch, ".git/refs/heads/main"));
    assert!(changed(&mut watch, ".git/HEAD"));
    assert!(!changed(&mut watch, ".git/refs/heads/unrelated"));
    assert!(!changed(&mut watch, ".git/index"));
    assert!(!changed(&mut watch, "src/lib.rs"));
    let fixed = Compare {
        base: s.revision(true).unwrap().into(),
        target: s.right.clone().unwrap(),
    };
    let mut watch = None;
    Watch::sync(&mut watch, &s, &fixed, SystemTime::now(), &|| false)?;
    // The header says which branch is on disk.
    assert!(changed(&mut watch, ".git/HEAD"));
    assert!(!changed(&mut watch, ".git/refs/heads/unrelated"));
    assert!(!changed(&mut watch, "src/lib.rs"));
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
    Watch::sync(&mut watch, &s, &cmp, SystemTime::now(), &|| false)?;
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
fn batch_reader_skips_oversize_and_handles_unusual_names() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let path = "a: space\nline";
    // A Git tree can contain names the host filesystem cannot check out.
    let blob = git::feed(
        git::git(root).args(["hash-object", "-w", "--stdin"]),
        b"x\0y".to_vec(),
        || false,
    )?;
    let entry = format!(
        "100644 blob {}\t{path}\0",
        std::str::from_utf8(&blob)?.trim()
    );
    let tree = git::feed(
        git::git(root).args(["mktree", "-z"]),
        entry.into_bytes(),
        || false,
    )?;
    let rev = std::str::from_utf8(&tree)?.trim();
    let mut blobs = git::Objects::new(root)?;
    assert!(blobs.read(rev, path, 2)?.is_none());
    assert!(blobs.read(rev, "missing", 10)?.is_none());
    assert_eq!(blobs.read(rev, path, 3)?.unwrap(), b"x\0y");
    Ok(())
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
fn one_odd_entry_leaves_the_other_changes_complete() -> Result<()> {
    let dir = init();
    let root = dir.path();
    for name in ["edited", "moved"] {
        fs::write(root.join(name), "1\n2\n3\n4\n5\n6\n7\n8\n")?;
    }
    commit(root);
    run(root, &["worktree", "add", "-b", "agent", "nested/agent"]);
    run(root, &["init", "nested/empty"]);
    fs::write(root.join("edited"), "1\n")?;
    fs::rename(root.join("moved"), root.join("renamed"))?;
    fs::write(root.join("secret"), "x")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join("secret"), fs::Permissions::from_mode(0o000))?;
    }
    let working = git::Local::All.comparison();
    let s = git::index(root, &working)?;
    let names: Vec<_> = s.changes.keys().map(String::as_str).collect();
    let expected = [
        "edited",
        "nested/agent",
        "nested/empty",
        "renamed",
        "secret",
    ];
    assert_eq!(names, expected);
    assert_eq!(s.files, expected);
    assert_eq!(s.changes["renamed"].old.as_deref(), Some("moved"));
    let head = git::resolve(root, "HEAD")?;
    assert_eq!(git::gitlink(root, None, "nested/agent")?, Some(head));
    assert_eq!(git::gitlink(root, None, "nested/empty")?, None);
    assert!(!s.changes["nested/empty"].has_patch(false));
    // The picker counts what Changes lists.
    let tree = &git::worktrees(root, &|| false)?[0];
    let summary = git::summary(tree, &git::Mainline::read(root, &|| false), &|| false)?;
    assert_eq!(summary, "5 uncommitted changes");
    Ok(())
}

#[test]
fn a_moved_submodule_is_noticed_and_opens_from_the_recorded_commit() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let sub = root.join("sub");
    fs::create_dir(&sub)?;
    run(&sub, &["init"]);
    fs::write(sub.join("file"), "first")?;
    commit(&sub);
    let first = git::resolve(&sub, "HEAD")?;
    commit(root);
    let working = git::Local::All.comparison();
    let before = git::index(root, &working)?;
    assert!(before.changes.is_empty());
    let mut watch = None;
    Watch::sync(&mut watch, &before, &working, SystemTime::now(), &|| false)?;

    fs::write(sub.join("file"), "second")?;
    commit(&sub);
    let log = [(sub.join(".git/logs/HEAD"), false)];
    let changes = watch
        .unwrap()
        .relevant(&before, Changes::Paths(log.into()))
        .unwrap();
    assert!(changes.affects(&before, &before, "sub"));

    let live = git::index(root, &working)?;
    let range = |s: &git::Snapshot| s.changes["sub"].submodule(s.right.is_none());
    assert_eq!(range(&live), Some(Compare::since(&first)));
    commit(root);
    let committed = git::index(root, &Compare::commit("HEAD".into()))?;
    let expected = Compare {
        base: first,
        target: git::resolve(&sub, "HEAD")?,
    };
    assert_eq!(range(&committed), Some(expected));
    Ok(())
}

#[test]
fn listing_leaves_out_what_a_sparse_checkout_does() -> Result<()> {
    let dir = init();
    let root = dir.path();
    for name in ["here", "outside"] {
        fs::write(root.join(name), name)?;
    }
    commit(root);
    // The same flag also hides local edits to a file that is present.
    run(
        root,
        &["update-index", "--skip-worktree", "here", "outside"],
    );
    fs::remove_file(root.join("outside"))?;
    let s = git::index(root, &git::Local::All.comparison())?;
    assert_eq!(s.files, ["here"]);
    assert!(s.changes.is_empty());
    Ok(())
}

#[test]
fn a_partial_clone_lists_changes_and_names_what_it_lacks() -> Result<()> {
    let dir = init();
    let root = dir.path();
    fs::write(root.join("old"), "1\n2\n3\n4\n")?;
    fs::write(root.join("kept"), "a\n")?;
    commit(root);
    fs::rename(root.join("old"), root.join("new"))?;
    fs::write(root.join("new"), "1\n2\n3\n5\n")?;
    fs::write(root.join("kept"), "a\nb\n")?;
    commit(root);
    let id = git::line(root, &["rev-parse", "HEAD~1:old"])?;
    let object = root.join(".git/objects").join(&id[..2]).join(&id[2..]);
    // Git marks objects read-only, which stops Windows from deleting them.
    fs::rename(&object, root.join("gone"))?;
    run(root, &["config", "remote.origin.promisor", "true"]);
    let cmp = Compare {
        base: "HEAD~1".into(),
        target: "HEAD".into(),
    };
    let s = git::index(root, &cmp)?;
    let kinds: Vec<_> = s
        .changes
        .iter()
        .map(|(p, c)| (p.as_str(), c.kind))
        .collect();
    assert_eq!(kinds, [("kept", 'M'), ("new", 'A'), ("old", 'D')]);
    let error = |path| {
        git::blob(root, s.revision(true).unwrap(), path, 100, || false)
            .err()
            .unwrap()
            .to_string()
    };
    assert!(error("old").contains(&format!("git fetch origin {id}")));
    assert_eq!(error("never"), "File not found in Git");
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
    assert_eq!(choices.trees[0].subject, "fixture");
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
        git::index(root, opened.comparison().unwrap())?.revision(true),
        Some(git::resolve(root, "main")?.as_str())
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
