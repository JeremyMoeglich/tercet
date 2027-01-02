use super::{messages::*, *};
use crate::{
    git::Local,
    language::Language,
    location::Location,
    lsp::Position,
    search::{Kind, Options},
};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{BufRead, BufReader, PipeWriter},
    path::Path,
    sync::{atomic::AtomicUsize, mpsc},
    time::Duration,
};
use tercet_repo::fixtures::{commit, init, run, sample};

type Message = (Reply, Vec<u8>);

/// The other end of the connection.
struct Client {
    out: Option<Sender<PipeWriter>>,
    answers: mpsc::Receiver<Message>,
    early: VecDeque<Message>,
    // Whether to ask for the next parts of a long list.
    goes: bool,
    asked: u64,
    received: Arc<AtomicUsize>,
    server: Option<thread::JoinHandle<Result<()>>>,
}

struct Counted<R>(R, Arc<AtomicUsize>);

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.fetch_add(n, Ordering::Relaxed);
        Ok(n)
    }
}

impl Client {
    fn new(state: &Path, display: &str) -> Self {
        let here = Here {
            marks: state.join("marks"),
            windows: Registry::open(state.join("windows"), vec![display.into()]).ok(),
        };
        let (requests, out) = std::io::pipe().unwrap();
        let (input, answers) = std::io::pipe().unwrap();
        let server = thread::spawn(move || serve(requests, Box::new(answers), here));
        let mut input = BufReader::new(input);
        let mut hello = String::new();
        while !hello.starts_with(START) {
            hello.clear();
            assert!(input.read_line(&mut hello).unwrap() > 0);
        }
        let hello: Hello = serde_json::from_str(&hello[START.len()..]).unwrap();
        assert_eq!(hello.protocol, PROTOCOL);
        let received = Arc::new(AtomicUsize::new(0));
        let mut input = Receiver::new(Counted(input, received.clone())).unwrap();
        let (send, answers) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(Some(message)) = input.receive() {
                if send.send(message).is_err() {
                    break;
                }
            }
        });
        Self {
            out: Some(Sender::new(out).unwrap()),
            answers,
            early: VecDeque::new(),
            goes: true,
            asked: 0,
            received,
            server: Some(server),
        }
    }

    fn write(&mut self, id: u64, ask: &str, body: &[u8]) {
        let ask = serde_json::value::RawValue::from_string(ask.into()).unwrap();
        let out = self.out.as_mut().unwrap();
        out.send(&Call { id, ask }, body).unwrap();
    }

    fn send(&mut self, ask: Ask, body: &[u8]) -> u64 {
        self.asked += 1;
        self.write(self.asked, &serde_json::to_string(&ask).unwrap(), body);
        self.asked
    }

    fn ask(&mut self, ask: Ask) -> u64 {
        self.send(ask, &[])
    }

    fn cancel(&mut self, id: u64) {
        self.write(id, r#""Cancel""#, &[]);
    }

    /// What is said next about a request.
    fn next(&mut self, id: u64) -> Message {
        if let Some(i) = self.early.iter().position(|(reply, _)| reply.id == id) {
            return self.early.remove(i).unwrap();
        }
        loop {
            let message = self.answers.recv_timeout(Duration::from_secs(20));
            let message = message.unwrap_or_else(|_| panic!("No answer to request {id}"));
            if message.0.awaited && self.goes {
                self.write(message.0.id, r#""Go""#, &[]);
            }
            if message.0.id == id {
                return message;
            }
            self.early.push_back(message);
        }
    }

    /// The first thing said about it that this looks for.
    fn until<T>(&mut self, id: u64, find: impl Fn(Say) -> Option<T>) -> T {
        loop {
            let (Reply { open, say, .. }, _) = self.next(id);
            let text = serde_json::to_string(&say).unwrap();
            if let Some(found) = find(say) {
                return found;
            }
            assert!(open, "{text}");
        }
    }

    fn last(&mut self, id: u64) -> (Say, Vec<u8>) {
        loop {
            let (reply, body) = self.next(id);
            if !reply.open {
                return (reply.say, body);
            }
        }
    }

    fn get(&mut self, ask: Ask) -> (Say, Vec<u8>) {
        let id = self.ask(ask);
        self.last(id)
    }

    fn scan(&mut self, id: u64) -> Box<Scan> {
        self.until(id, |say| match say {
            Say::Scan(scan) => Some(scan),
            _ => None,
        })
    }

    fn follow(&mut self, root: &Path, compare: Compare, marks: bool) -> (u64, Box<Scan>) {
        let location = Location::local(root.into(), Some(compare));
        let id = self.ask(Ask::Follow { location, marks });
        let scan = self.scan(id);
        (id, scan)
    }

    /// Bytes that arrived since the last time.
    fn received(&self) -> usize {
        self.received.swap(0, Ordering::Relaxed)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // The connection is lost. Whatever is still going on ends.
        self.out.take();
        let result = self.server.take().unwrap().join().unwrap();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

macro_rules! said {
    ($message:expr, $say:pat => $found:expr) => {
        match $message {
            ($say, _) => $found,
            (say, _) => panic!("{}", serde_json::to_string(&say).unwrap()),
        }
    };
}

fn file(scope: &Scope, path: &str, base: bool) -> Named {
    Named {
        scope: scope.clone(),
        path: path.into(),
        base,
        members: vec![],
    }
}

fn read(file: Named) -> Ask {
    Ask::Read {
        file,
        limit: 1 << 16,
        known: None,
    }
}

fn picker(id: u64) -> Picker {
    Picker { id, over: None }
}

#[test]
fn a_comparison_stays_up_to_date_and_says_only_what_changed() -> Result<()> {
    let (dir, state) = (sample(), tempfile::tempdir()?);
    let root = open::canonical(dir.path())?;
    // What was written just before a scan may be too late for it.
    thread::sleep(Duration::from_millis(100));
    let mut client = Client::new(state.path(), "a");
    let args = vec![root.to_str().unwrap().into(), "--working".into()];
    let place = said!(client.get(Ask::Open { args }), Say::Place(place) => place);
    assert!(place.chosen);
    let compare = place.location.comparison().unwrap().clone();
    assert_eq!(compare, Local::All.comparison());

    let (id, first) = client.follow(&root, compare, false);
    assert_eq!(first.branch, "feature");
    assert!(first.changes["src/new.rs"].is_some() && !first.changes.contains_key("src/lib.rs"));
    let compared = client.until(id, |say| match say {
        Say::Compared { found, .. } => found.ok(),
        _ => None,
    });
    assert_eq!(compared.stats["src/new.rs"].plus, 2);
    client.until(id, |say| matches!(say, Say::Settled(None)).then_some(()));

    // Both versions of the next change, and the version that is known already.
    fs::write(root.join("src/lib.rs"), "pub fn gamma() {}\n")?;
    let next = client.scan(id);
    assert_eq!(next.changes.keys().collect::<Vec<_>>(), ["src/lib.rs"]);
    assert!(first.names.is_some() && next.names.is_none());
    let touched = next.touched.unwrap();
    assert!(
        touched.iter().any(|p| p.ends_with("src/lib.rs")),
        "{touched:?}"
    );
    let scope = Scope::Scan {
        follow: id,
        scan: next.scan,
    };
    let (say, old) = client.get(read(file(&scope, "src/lib.rs", true)));
    let old_file = said!((say, ()), Say::File(file) => file);
    assert_eq!(old, b"pub fn beta() {}\nfn main(){beta();}\n");
    assert!(!old_file.writable);
    let (say, new) = client.get(read(file(&scope, "src/lib.rs", false)));
    let new_file = said!((say, ()), Say::File(file) => file);
    assert_eq!(new, b"pub fn gamma() {}\n");
    assert!(new_file.writable);
    let (say, body) = client.get(Ask::Read {
        file: file(&scope, "src/lib.rs", false),
        limit: 100,
        known: Some(new_file.version),
    });
    assert!(said!((say, ()), Say::File(file) => file.same) && body.is_empty());
    let gone = client.get(read(file(&scope, "src/none.rs", false)));
    said!(gone, Say::Missing => ());

    // What is back to what it was is no longer changed.
    run(&root, &["checkout", "-q", "src/lib.rs"]);
    let last = client.scan(id);
    assert!(last.changes["src/lib.rs"].is_none());

    client.cancel(id);
    said!(client.last(id), Say::Cancelled => ());
    fs::write(root.join("src/lib.rs"), "")?;
    let late = client.get(read(file(&scope, "src/lib.rs", false)));
    said!(late, Say::Failed(_) => ());
    assert!(client.early.iter().all(|(reply, _)| reply.id != id));
    Ok(())
}

#[test]
fn a_long_list_waits_for_the_other_end_and_leaves_room_for_other_answers() -> Result<()> {
    let (dir, state) = (init(), tempfile::tempdir()?);
    let root = dir.path();
    // Names that hardly compress.
    let mut noise = 1u64;
    for _ in 0..2500 {
        noise = noise
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        fs::write(
            root.join(format!("{noise:016x}{:016x}", noise.wrapping_mul(noise))),
            "",
        )?;
    }
    let mut client = Client::new(state.path(), "a");
    client.goes = false;
    let (id, scan) = client.follow(root, Local::All.comparison(), false);
    assert_eq!((scan.changes.len(), scan.coming), (ROWS, 1500));
    // Nothing else is under way until this part has arrived.
    assert!(client.received() > AHEAD);
    thread::sleep(Duration::from_millis(100));
    said!(client.get(Ask::Ping), Say::Done => ());
    assert!(client.early.is_empty() && client.received() < 200);
    client.goes = true;
    client.write(id, r#""Go""#, &[]);
    let part = |say| match say {
        Say::Changes(part) => Some(part.len()),
        _ => None,
    };
    assert_eq!(
        [client.until(id, part), client.until(id, part)],
        [1000, 500]
    );
    client.until(id, |say| matches!(say, Say::Settled(None)).then_some(()));

    // One that nobody wants any more ends at once.
    client.goes = false;
    let (id, _) = client.follow(root, Local::All.comparison(), false);
    client.cancel(id);
    said!(client.last(id), Say::Cancelled => ());
    Ok(())
}

#[test]
fn a_search_sends_only_the_rows_that_are_asked_for() -> Result<()> {
    let (dir, state) = (init(), tempfile::tempdir()?);
    let root = dir.path();
    // A megabyte that hardly compresses.
    let mut noise = 1u64;
    for n in 0..60 {
        let mut text = format!("fn find_me_{n}() {{}}\n");
        while text.len() < 20_000 {
            noise = noise
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            text += &format!("// {noise:016x}\n");
        }
        fs::write(root.join(format!("{n:03}.rs")), text)?;
    }
    commit(root);
    let mut client = Client::new(state.path(), "a");
    let (id, scan) = client.follow(root, Compare::snapshot("HEAD".into()), false);
    client.until(id, |say| matches!(say, Say::Settled(_)).then_some(()));
    let compared = Scope::Scan {
        follow: id,
        scan: scan.scan,
    };
    client.received();
    for (n, scope) in [compared, Scope::Folder(root.into())]
        .into_iter()
        .enumerate()
    {
        let search = |query: &str| Ask::Search {
            scope: scope.clone(),
            query: query.into(),
            base: false,
            options: Options::default(),
            picker: picker(n as u64 + 1),
            limit: 20,
        };
        // Typing replaces a search. Each one still gets a single last answer.
        let typed: Vec<_> = ["f", "fi", "find"].map(|q| client.ask(search(q))).into();
        typed.iter().for_each(|&id| client.cancel(id));
        for id in typed {
            said!(client.last(id), Say::Cancelled => ());
        }
        let id = client.ask(search("find_me"));
        let hits = client.until(id, |say| match say {
            Say::Hits {
                hits,
                complete: true,
                ..
            } => Some(hits),
            _ => None,
        });
        assert_eq!((hits.rows.len(), hits.total), (20, 60));
        let within = client.until(id, |say| match say {
            Say::Within(names) => Some(names),
            _ => None,
        });
        assert_eq!(within.len(), 20);
        let (of, from) = (id, 50);
        let more = client.get(Ask::More {
            of,
            from,
            count: 50,
        });
        let more = said!(more, Say::Hits { hits, .. } => hits);
        assert_eq!((more.from, more.rows.len()), (50, 10));
        client.cancel(id);
        said!(client.last(id), Say::Cancelled => ());
        let received = client.received();
        assert!(received < 6_000, "{received} bytes for a search");
    }

    // A refresh of a file says little more than its name.
    let (id, _) = client.follow(root, Local::All.comparison(), false);
    client.until(id, |say| matches!(say, Say::Settled(_)).then_some(()));
    client.received();
    fs::write(root.join("007.rs"), "fn find_me_7() {}\n")?;
    client.until(id, |say| matches!(say, Say::Compared { .. }).then_some(()));
    let received = client.received();
    assert!(received < 1_500, "{received} bytes for a refresh");
    Ok(())
}

#[test]
fn a_large_file_is_read_searched_and_compared_in_parts() -> Result<()> {
    let (dir, state) = (init(), tempfile::tempdir()?);
    let root = dir.path();
    let line = |n: usize, end: &str| format!("🪶 {n} {}{end}\n", "-".repeat(150));
    let text = |edited: &[usize]| -> String {
        let end = |n| if edited.contains(&n) { " edited" } else { "" };
        (0..20_000).map(|n| line(n, end(n))).collect()
    };
    let (old, new) = (text(&[]), text(&[5, 15_000, 15_001]));
    fs::write(root.join("log"), &old)?;
    commit(root);
    fs::write(root.join("log"), &new)?;
    let mut client = Client::new(state.path(), "a");
    let (id, scan) = client.follow(root, Local::All.comparison(), false);
    client.until(id, |say| matches!(say, Say::Settled(_)).then_some(()));
    let scope = Scope::Scan {
        follow: id,
        scan: scan.scan,
    };
    for (base, text) in [(true, &old), (false, &new)] {
        client.received();
        // However much is asked for, it doesn't come by itself.
        let (say, body) = client.get(Ask::Read {
            file: file(&scope, "log", base),
            limit: usize::MAX,
            known: None,
        });
        let large = said!((say, ()), Say::File(file) => file);
        assert!(!large.whole && body.is_empty());
        assert_eq!(large.size, Some(text.len() as u64));
        let named = file(&scope, "log", base);
        let id = client.ask(Ask::Download { file: named });
        let (reply, start) = client.next(id);
        assert!(reply.open && start.is_empty());
        let file = said!((reply.say, ()), Say::File(file) => file);
        assert_eq!(file.version, large.version);
        // Across the pages that it is kept in, and at the end.
        for (from, count) in [
            (0, 1000),
            (30_000, 40_000),
            (text.len() - 10, 1000),
            (text.len(), 10),
        ] {
            let (say, bytes) = client.get(Ask::More {
                of: id,
                from: from as u64,
                count,
            });
            said!((say, ()), Say::Bytes { .. } => ());
            let end = (from + count).min(text.len());
            assert!(bytes == text.as_bytes()[from..end], "{from}");
        }
        let all = client.get(Ask::More {
            of: id,
            from: 0,
            count: usize::MAX,
        });
        assert_eq!(all.1.len(), PART);
        assert!(client.received() < 20_000);
    }

    let id = client.ask(Ask::Text {
        file: file(&scope, "log", false),
        encoding: 0,
        count: 2,
    });
    let (reply, body) = client.next(id);
    let lines = said!((reply.say, ()), Say::Lines(lines) => lines);
    assert_eq!(String::from_utf8(body)?, line(0, "") + &line(1, ""));
    assert_eq!(lines.next, Some((2, 0)));
    let (say, body) = client.get(Ask::Lines {
        of: id,
        from: (19_998, 0),
        count: 100,
    });
    let lines = said!((say, ()), Say::Lines(lines) => lines);
    assert_eq!(
        String::from_utf8(body)?,
        line(19_998, "") + &line(19_999, "")
    );
    assert_eq!((lines.next, lines.total), (None, Some(20_000)));
    let found = client.get(Ask::Find {
        of: id,
        pattern: crate::find::Pattern {
            query: "edited".into(),
            ..Default::default()
        },
        from: 6,
        limit: 1,
    });
    // Columns count in UTF-16.
    let (total, places) = said!(found, Say::Found { total, places } => (total, places));
    assert_eq!((total, places), (3, vec![(15_000, 160, 6)]));
    let edits = client.get(Ask::Edits {
        scope,
        path: "log".into(),
        limit: 10,
    });
    let edits = said!(edits, Say::Edits(part) => part.rows);
    let lines = [5..6, 15_000..15_002].map(|r| [r.clone(), r]);
    assert_eq!(edits, lines);
    Ok(())
}

#[test]
fn a_save_only_replaces_the_version_that_was_read() -> Result<()> {
    let (dir, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let root = dir.path();
    let path = root.join("note");
    fs::write(&path, "\u{feff}one two three\n")?;
    let mut client = Client::new(state.path(), "a");
    let scope = Scope::Folder(root.into());
    let known = client.get(read(file(&scope, "note", false)));
    let version = said!(known, Say::File(file) => file.version);
    let save = |version, range| Ask::Save {
        root: root.into(),
        path: "note".into(),
        version,
        range,
    };
    // The mark at the start isn't part of the text.
    let id = client.send(save(version, 4..7), "2️⃣".as_bytes());
    let saved = said!(client.last(id), Say::Saved { version } => version);
    assert_eq!(fs::read_to_string(&path)?, "\u{feff}one 2️⃣ three\n");
    let (say, _) = client.get(read(file(&scope, "note", false)));
    assert_eq!(said!((say, ()), Say::File(file) => file.version), saved);

    // Neither an older version nor half a character is replaced.
    let id = client.send(save(version, 0..3), b"lost");
    let (say, now) = client.last(id);
    assert_eq!(said!((say, ()), Say::Differs { version } => version), saved);
    assert_eq!(String::from_utf8(now)?, "one 2️⃣ three\n");
    for range in [0..6, 6..8, 0..100] {
        let id = client.send(save(saved, range), b"lost");
        said!(client.last(id), Say::Failed(_) => ());
    }
    assert_eq!(fs::read_to_string(&path)?, "\u{feff}one 2️⃣ three\n");
    Ok(())
}

#[test]
fn review_marks_move_with_the_place() -> Result<()> {
    let (dir, state) = (sample(), tempfile::tempdir()?);
    let root = dir.path();
    let marks = |say| match say {
        Say::Marks(part) => Some((part.active, part.revised)),
        _ => None,
    };
    let only = |path: &str, on| BTreeMap::from([(path.to_owned(), on)]);
    let mut first = Client::new(state.path(), "a");
    let (id, scan) = first.follow(root, Local::All.comparison(), true);
    assert!(first.until(id, marks).0.is_empty());
    let mark = |follow, scan, path: &str| Ask::Mark {
        follow,
        scan,
        paths: vec![path.into()],
        on: true,
        read: None,
    };
    said!(first.get(mark(id, scan.scan, "src/new.rs")), Say::Done => ());
    assert_eq!(first.until(id, marks).0, only("src/new.rs", true));

    // Another display takes it and has the same marks.
    let mut second = Client::new(state.path(), "b");
    let (id2, scan2) = second.follow(root, Local::All.comparison(), true);
    first.until(id, |say| matches!(say, Say::Moved).then_some(()));
    assert_eq!(second.until(id2, marks).0, only("src/new.rs", true));
    said!(first.get(mark(id, scan.scan, "src/data.bulk")), Say::Failed(_) => ());

    // An edit ends the mark, which the first one no longer hears about.
    fs::write(root.join("src/new.rs"), "// again\n")?;
    let ended = (only("src/new.rs", false), only("src/new.rs", true));
    assert_eq!(second.until(id2, marks), ended);
    // Whoever has not seen the edit can't mark it.
    second.until(id2, |say| matches!(say, Say::Settled(_)).then_some(()));
    fs::remove_file(root.join("src/new.rs"))?;
    run(root, &["rm", "-q", "--cached", "src/new.rs"]);
    while second.scan(id2).changes.get("src/new.rs") != Some(&None) {}
    said!(second.get(mark(id2, scan2.scan, "src/new.rs")), Say::Done => ());
    said!(second.get(mark(id2, scan2.scan, "src/data.bulk")), Say::Done => ());
    let bulk = only("src/data.bulk", true);
    second.until(id2, |say| marks(say).filter(|m| m.0 == bulk));
    // It is free again once the connection is gone.
    drop(second);
    let (id, _) = first.follow(root, Local::All.comparison(), true);
    assert_eq!(first.until(id, marks).0, bulk);
    Ok(())
}

#[test]
fn places_folders_and_names_are_found_there() -> Result<()> {
    let (dir, state) = (sample(), tempfile::tempdir()?);
    let root = open::canonical(dir.path())?;
    let mut client = Client::new(state.path(), "a");
    said!(client.get(Ask::Ping), Say::Done => ());
    // An unknown request costs only itself.
    client.asked += 1;
    client.write(client.asked, r#"{"Juggle":{"balls":3}}"#, &[]);
    said!(client.last(client.asked), Say::Failed(_) => ());
    let help = vec!["--help".into()];
    said!(client.get(Ask::Open { args: help }), Say::Failed(_) => ());
    let around = client.get(Ask::Around {
        file: root.join("src/lib.rs"),
        line: Some(1),
        column: 3,
    });
    let place = said!(around, Say::Place(place) => place);
    assert_eq!(place.location.root(), Some(&*root));
    assert_eq!(place.file.unwrap().path, "src/lib.rs");

    let disk = Scope::Folder(root.clone());
    let limit = 100;
    let folder = root.join("src");
    let items = said!(client.get(Ask::List { folder, limit }), Say::List(part) => part.rows);
    assert!(
        items
            .iter()
            .any(|item| item.name == "lib.rs" && !item.folder)
    );
    let mut folds = crate::tree::Expansion::default();
    folds.toggle("src".into());
    let tree = client.ask(Ask::Tree {
        scope: disk.clone(),
        query: String::new(),
        folds,
    });
    let found = client.until(tree, |say| match say {
        Say::Tree(found) => Some(found.paths),
        _ => None,
    });
    let has = |path: &str| found.iter().any(|found| found == path);
    assert!(has("src/lib.rs") && has("ignored/") && !has("ignored/secret"));
    let ignored = client.until(tree, |say| match say {
        Say::Ignored { paths, more: false } => Some(paths),
        _ => None,
    });
    assert_eq!(ignored, ["ignored"]);
    let (id, scan) = client.follow(&root, Local::All.comparison(), false);
    let scope = Scope::Scan {
        follow: id,
        scan: scan.scan,
    };
    assert!(scan.names.unwrap().0.contains(&"src/same.rs".to_owned()));

    for (n, scope) in [disk.clone(), scope.clone()].into_iter().enumerate() {
        let id = client.ask(Ask::Names {
            scope,
            query: "same".into(),
            changes: false,
            recent: vec![],
            picker: picker(n as u64 + 1),
            limit: 10,
        });
        let hits = client.until(id, |say| match say {
            Say::Hits {
                hits,
                complete: true,
                ..
            } => Some(hits.rows),
            _ => None,
        });
        assert_eq!(hits[0].path, "src/same.rs");
        client.until(id, |say| matches!(say, Say::Definitions(_)).then_some(()));
    }
    let link = client.get(Ask::Link {
        scope: disk.clone(),
        folders: vec![root.join("src")],
        candidates: links::at("see same.rs:3", 6, true).unwrap(),
    });
    let link = said!(link, Say::Link(link) => link.unwrap());
    assert!(matches!(link.target, links::Target::File(hit) if hit.line == Some(2)));

    // Without a language server, the text tells.
    let at = Position::prose("notes.md", "beta".into(), false);
    let found = client.get(Ask::Definition {
        scope: disk.clone(),
        at,
        limit: 10,
    });
    let hits = said!(found, Say::Hits { origin: Origin::Words, hits, .. } => hits.rows);
    assert_eq!(
        (hits[0].path.as_str(), hits[0].line),
        ("src/lib.rs", Some(0))
    );
    let outline = client.get(Ask::Outline {
        scope: disk,
        path: "README".into(),
        language: Language::PLAIN,
        base: false,
    });
    said!(outline, Say::Outline(None) => ());

    let id = client.ask(Ask::Observe {
        root: root.clone(),
        folders: ["ignored".to_owned()].into(),
    });
    client.until(id, |say| {
        matches!(say, Say::Changed(Some(paths)) if paths.is_empty()).then_some(())
    });
    fs::write(root.join("ignored/secret"), "other")?;
    // Without names, anything may have changed.
    client.until(id, |say| match say {
        Say::Changed(None) => Some(()),
        Say::Changed(Some(paths)) => {
            let mut names = paths.keys();
            names
                .any(|name| name.ends_with("ignored/secret"))
                .then_some(())
        }
        _ => None,
    });
    Ok(())
}

#[test]
fn history_patches_archives_and_checkouts() -> Result<()> {
    let (dir, state) = (sample(), tempfile::tempdir()?);
    let root = open::canonical(dir.path())?;
    let mut client = Client::new(state.path(), "a");
    let mut zip = zip::ZipWriter::new(fs::File::create(root.join("a.zip"))?);
    zip.start_file("in/side.txt", zip::write::SimpleFileOptions::default())?;
    zip.write_all(b"packed")?;
    zip.finish()?;
    let (id, scan) = client.follow(&root, Local::All.comparison(), false);
    let scope = Scope::Scan {
        follow: id,
        scan: scan.scan,
    };
    let log = client.get(Ask::Log {
        scope: scope.clone(),
        request: history::Request::History,
        limit: 1,
        deepen: false,
    });
    let page = said!(log, Say::Log { page, .. } => page);
    assert!(page.more && page.rows.len() == 1);
    let last = &page.rows[0];
    let touched = client.ask(Ask::Commit {
        root: root.clone(),
        base: last.base.clone(),
        id: last.id.clone(),
    });
    let files = client.until(touched, |say| match say {
        Say::Commit(files) => Some(files),
        _ => None,
    });
    said!(client.last(touched), Say::Done => ());
    assert_eq!(files["src/lib.rs"].1.unwrap().plus, 2);
    let mentions = client.get(Ask::Mentions {
        scope: scope.clone(),
        request: history::Request::History,
        text: "beta".into(),
    });
    assert_eq!(
        said!(mentions, Say::Commits { rows, .. } => rows[0].id.clone()),
        last.id
    );
    let compare = Compare::branch();
    let pick = crate::revisions::Pick::Range;
    let revisions = client.get(Ask::Revisions {
        root: root.clone(),
        compare,
        pick,
    });
    let revisions = said!(revisions, Say::Revisions(list) => list);
    assert!(
        revisions
            .rows
            .iter()
            .any(|row| row.name == "refs/heads/feature")
    );

    let patch = client.get(Ask::Patch {
        scope: scope.clone(),
        path: "src/new.rs".into(),
        hunk: None,
    });
    assert!(String::from_utf8(patch.1)?.ends_with("+// staged\n+// unstaged\n"));
    let archive = client.get(Ask::Archive {
        scope: scope.clone(),
        path: "a.zip".into(),
        members: vec![],
        limit: 10,
    });
    let rows = said!(archive, Say::Archive { rows, .. } => rows.rows);
    assert_eq!(&*rows[0].name, "in/side.txt");
    let mut member = file(&scope, "a.zip", false);
    member.members.push("in/side.txt".into());
    let (say, body) = client.get(read(member));
    let file = said!((say, ()), Say::File(file) => file);
    assert_eq!(
        (&*file.name, &*body, file.writable),
        ("side.txt", &b"packed"[..], false)
    );

    // Nothing is checked out before that is confirmed.
    let id = client.ask(Ask::Checkout {
        repo: root.clone(),
        goal: crate::checkout::Goal::Branch("main".into()),
        update: None,
    });
    let plan = client.until(id, |say| match say {
        Say::Checkout(plan) => Some(plan),
        _ => None,
    });
    assert!(plan.existing.is_none() && plan.choices[0].blocked.is_some());
    let other = state.path().join("other");
    let place = client.get(Ask::Apply {
        of: id,
        destination: crate::checkout::Destination::New(other.clone()),
    });
    said!(place, Say::Place(_) => ());
    assert!(other.join("former.txt").exists());
    let id = client.ask(Ask::Worktrees { root });
    let trees = client.until(id, |say| match say {
        Say::Worktrees(list) => Some(list.trees),
        _ => None,
    });
    assert_eq!(trees.len(), 2);
    said!(client.last(id), Say::Done => ());
    Ok(())
}

#[test]
fn declarations_are_no_ordinary_words() {
    // Kinds of a search travel with their language.
    let options = Options {
        kind: Kind::Declaration(Some(Language::RPG)),
        ..Options::default()
    };
    let text = serde_json::to_string(&options).unwrap();
    assert_eq!(serde_json::from_str::<Options>(&text).unwrap(), options);
    for language in Language::all() {
        let text = serde_json::to_string(language).unwrap();
        assert_eq!(serde_json::from_str::<Language>(&text).unwrap(), *language);
    }
}
