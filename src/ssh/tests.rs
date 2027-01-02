use super::*;
use crate::{
    document::{Mode, Request},
    files::Files,
    git::{Compare, Local, Snapshot},
    jobs::Event,
    pages::Source,
    search::{Hit, Options, paths::DiskPaths},
    stdio::{self, messages::ROWS},
    watch::Changes,
};
use std::fs;
use tercet_repo::fixtures::{commit, init, run};

const NEVER: Cancel = &|| false;

/// Makes this computer another one under a name of its own.
fn computer(state: &Path) -> Result<String> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let host = format!("test{}", NEXT.fetch_add(1, Ordering::Relaxed));
    plug_in(&host, state)?;
    Ok(host)
}

fn plug_in(host: &str, state: &Path) -> Result<Arc<Connection>> {
    let (input, out) = stdio::answer(state, host)?;
    let mut input = BufReader::new(input);
    greet(&mut input)?;
    let connection = Connection::over(host, input, Box::new(out), None)?;
    let ready = State::Ready(connection.clone());
    HOSTS.lock().unwrap().insert(host.into(), ready);
    Ok(connection)
}

/// Follows a comparison until this goes away.
struct Following {
    events: mpsc::Receiver<Event>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Result<()>>>,
}

impl Following {
    fn new(root: PathBuf, compare: Compare) -> Self {
        let (send, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let location = Location::local(root, Some(compare));
        let thread = thread::spawn(move || {
            let mut hear = |event| {
                let _ = send.send(event);
            };
            follow(&location, None, &mut hear, &|| {
                stopped.load(Ordering::Relaxed)
            })
        });
        Self {
            events,
            stop,
            thread: Some(thread),
        }
    }

    #[track_caller]
    fn until<T>(&self, find: impl Fn(Event) -> Option<T>) -> T {
        loop {
            let event = self.events.recv_timeout(Duration::from_secs(20));
            let event = event.expect("it comes in time");
            if let Some(found) = find(event) {
                return found;
            }
        }
    }

    #[track_caller]
    fn snapshot(&self) -> (Arc<Snapshot>, Changes) {
        self.until(|event| match event {
            Event::Snapshot {
                snapshot, changes, ..
            } => Some((snapshot, changes)),
            _ => None,
        })
    }

    fn end(mut self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap()
    }
}

fn contents(source: Source) -> Result<Vec<u8>> {
    let mut out = vec![];
    source.write(&mut out, || false)?;
    Ok(out)
}

fn received(connection: &Connection) -> u64 {
    connection.received.swap(0, Ordering::Relaxed)
}

#[test]
fn a_comparison_over_there_reads_like_one_here() -> Result<()> {
    let (dir, state) = (init(), tempfile::tempdir()?);
    let there = crate::open::canonical(dir.path())?;
    fs::create_dir(there.join("src"))?;
    fs::write(
        there.join("src/old.rs"),
        "fn a() {}\nfn b() {}\nfn c() {}\n",
    )?;
    fs::write(there.join("src/same.rs"), "fn same() {}\n")?;
    commit(&there);
    run(&there, &["mv", "src/old.rs", "src/new.rs"]);
    fs::write(
        there.join("src/new.rs"),
        "fn a() {}\nfn b() {}\nfn d() {}\n",
    )?;
    thread::sleep(Duration::from_millis(100));

    let host = computer(state.path())?;
    let connection = ready(&host).unwrap();
    let root = connection.here_path(&there);
    let following = Following::new(root.clone(), Local::All.comparison());
    let (s, _) = following.snapshot();
    assert_eq!(s.root, root);
    assert_eq!(s.changes["src/new.rs"].old.as_deref(), Some("src/old.rs"));
    assert!(s.path_key("src/same.rs", false).is_some());

    // Until the folders are watched, a write could be to any file.
    following.until(|event| matches!(event, Event::Done(None)).then_some(()));

    // Both names of a rename, and a file that isn't there.
    let files = Files::Comparison(s.clone());
    let read = |path: &str, base| Source::version(&s, base, path, || false).and_then(contents);
    assert!(read("src/old.rs", true)?.ends_with(b"fn c() {}\n"));
    assert!(read("src/new.rs", false)?.ends_with(b"fn d() {}\n"));
    let missing = read("src/none.rs", false).unwrap_err();
    assert!(missing.root_cause().is::<Gone>());
    // Neither version is sent again.
    received(&connection);
    let sides = sources(&files, "src/new.rs", [true, true], false, NEVER)?;
    assert!(sides.iter().all(Option::is_some));
    assert_eq!(received(&connection), 0);

    // A write arrives as one to that file, and nothing else is read again.
    // All at once, as writing in place can be seen as two changes.
    let replace = |text| {
        let new = state.path().join("new.rs");
        fs::write(&new, text)?;
        fs::rename(new, there.join("src/new.rs"))
    };
    replace("fn e() {}\n")?;
    let (next, changes) = following.until(|event| match event {
        Event::Snapshot {
            snapshot, changes, ..
        } => Some((snapshot, changes)),
        _ => None,
    });
    assert!(changes.affects(&s, &next, "src/new.rs"));
    assert!(!changes.affects(&s, &next, "src/same.rs"));
    let now = Source::version(&next, false, "src/new.rs", || false)?;
    assert_eq!(contents(now)?, b"fn e() {}\n");

    // Marks are kept there.
    mark(&next, vec!["src/new.rs".into()], true, None, NEVER)?;
    let marked = |event| match event {
        Event::Reviewed(active, _) => (!active.is_empty()).then_some(active),
        _ => None,
    };
    assert!(following.until(marked).contains("src/new.rs"));
    assert_eq!(fs::read_dir(state.path().join("marks"))?.count(), 1);

    // Not for a version that nobody has seen, which the reader hears as well,
    // whether the scan or only the file tells.
    replace("fn f() {}\n")?;
    let (last, _) = following.snapshot();
    following.until(|event| match event {
        Event::Reviewed(active, _) => active.is_empty().then_some(()),
        _ => None,
    });
    let read = Some((
        "src/new.rs".to_owned(),
        crate::files::raw_version(b"fn e() {}\n"),
    ));
    for (s, read) in [(&next, None), (&last, read)] {
        mark(s, vec!["src/new.rs".into()], true, read, NEVER)?;
        let marks = |event| match event {
            Event::Reviewed(active, _) => Some(active),
            _ => None,
        };
        assert!(following.until(marks).is_empty());
    }
    assert!(following.end().is_err());
    Ok(())
}

#[test]
fn a_long_list_shows_its_start_and_a_large_version_its_folders() -> Result<()> {
    let (dir, state) = (init(), tempfile::tempdir()?);
    let there = crate::open::canonical(dir.path())?;
    for n in 0..5 {
        fs::create_dir(there.join(format!("part-{n}")))?;
        for i in 0..500 {
            fs::write(there.join(format!("part-{n}/{i:03}.txt")), "a line\n")?;
        }
    }
    thread::sleep(Duration::from_millis(100));
    let host = computer(state.path())?;
    let connection = ready(&host).unwrap();
    let root = connection.here_path(&there);
    let following = Following::new(root.clone(), Local::All.comparison());
    let (start, _) = following.snapshot();
    assert_eq!((start.changes.len(), start.total()), (1000, 2500));
    // Those that are here can be read already.
    let first = Source::version(&start, false, "part-0/000.txt", || false)?;
    assert_eq!(contents(first)?, b"a line\n");
    let (s, changes) = following.snapshot();
    assert_eq!((s.changes.len(), s.coming), (2500, 0));
    // The rest of the same scan changes nothing about them.
    assert!(!changes.affects(&start, &s, "part-0/000.txt"));
    let counted = following.until(|event| match event {
        Event::Compared(found) => found.ok(),
        _ => None,
    });
    assert_eq!(counted.stats.len(), 2500);
    following.until(|event| matches!(event, Event::Done(None)).then_some(()));
    let size = received(&connection);
    assert!(size < 40_000, "{size}");

    // All of them at once, and one that no longer is.
    let all: Vec<_> = s.changes.keys().cloned().collect();
    mark(&s, all, true, None, NEVER)?;
    let reviewed = |event| match event {
        Event::Reviewed(active, _) => (!active.is_empty()).then_some(active.len()),
        _ => None,
    };
    assert_eq!(following.until(reviewed), 2500);
    received(&connection);
    mark(&s, vec!["part-1/001.txt".into()], false, None, NEVER)?;
    assert_eq!(following.until(reviewed), 2499);
    let size = received(&connection);
    assert!(size < 200, "{size}");
    assert!(following.end().is_err());

    commit(&there);
    let following = Following::new(root, Compare::snapshot("HEAD".into()));
    let (s, _) = following.snapshot();
    assert!(s.unlisted && s.files.is_empty());
    following.until(|event| matches!(event, Event::Done(None)).then_some(()));
    received(&connection);
    let files = Files::Comparison(s);
    let mut folds = crate::tree::Expansion::default();
    let look = |query: &str, folds: &_| -> Result<Vec<String>> {
        let (found, watch) = tree(&files, query, folds, NEVER, &mut |_| {})?;
        assert!(watch.is_none() && found.warning.is_none());
        Ok(found.items.into_iter().map(|item| item.path).collect())
    };
    let folders: Vec<_> = (0..5).map(|n| format!("part-{n}")).collect();
    assert_eq!(look("", &folds)?, folders);
    assert!(received(&connection) < 200);
    folds.toggle("part-1".into());
    let open = look("", &folds)?;
    assert_eq!((open.len(), &*open[1]), (504, "part-1/000.txt"));
    assert_eq!(look("042", &folds)?.len(), 5);
    // The first letters of a filter match too much to be worth it.
    let (found, _) = tree(&files, "t", &folds, NEVER, &mut |_| {})?;
    assert!(found.items.len() == 1000 && found.warning.is_some());
    assert!(following.end().is_err());
    Ok(())
}

#[test]
fn a_large_file_waits_for_the_reader() -> Result<()> {
    let (dir, state) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let there = crate::open::canonical(dir.path())?;
    let mut noise = 7u64;
    let mut next = || {
        noise = noise
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (noise >> 33) as u8
    };
    let film: Vec<u8> = (0..3_000_000).map(|_| next()).collect();
    fs::write(there.join("film.mp4"), &film)?;
    fs::write(there.join("small.png"), &film[..1000])?;
    let host = computer(state.path())?;
    let connection = ready(&host).unwrap();
    let root = connection.here_path(&there);
    let files = Files::Folder(root.clone());
    let open = |path: &str, download, cancel: Cancel| -> Result<Vec<u8>> {
        let [_, source] = sources(&files, path, [false, true], download, cancel)?;
        contents(source.unwrap())
    };
    assert_eq!(open("small.png", false, NEVER)?, film[..1000]);
    received(&connection);
    // Whatever opens it, only its size arrives.
    for _ in 0..2 {
        let withheld = open("film.mp4", false, NEVER).unwrap_err();
        let sizes = withheld.downcast_ref::<Withheld>().unwrap().sizes;
        assert_eq!(sizes, [None, Some(3_000_000)]);
    }
    assert!(Source::follow(&root, "film.mp4").is_err());
    let request = Request::new(files.clone(), "film.mp4".into(), Mode::Current);
    ahead(&request, NEVER)?;
    assert!(received(&connection) < 1000);

    // An interrupted download goes on where it stopped.
    let part = || connection.received() > 1_000_000;
    assert!(open("film.mp4", true, &part).is_err());
    let before = received(&connection);
    assert!(open("film.mp4", true, NEVER)? == film);
    let rest = received(&connection);
    assert!(
        before > 1_000_000 && before + rest < 4_000_000,
        "{before} + {rest}"
    );
    // It is here now, until it changes over there.
    assert!(open("film.mp4", false, NEVER)? == film);
    assert!(received(&connection) < 1000);
    fs::write(there.join("film.mp4"), &film[1..])?;
    let changed = open("film.mp4", false, NEVER).unwrap_err();
    assert!(changed.is::<Withheld>());
    Ok(())
}

#[test]
fn questions_are_answered_with_paths_over_there() -> Result<()> {
    let (dir, state) = (tercet_repo::fixtures::sample(), tempfile::tempdir()?);
    let there = crate::open::canonical(dir.path())?;
    let host = computer(state.path())?;
    let connection = ready(&host).unwrap();
    let root = connection.here_path(&there);
    let text = root.to_string_lossy().into_owned();
    let (location, _) = crate::open::Name::from(root.clone()).open()?;
    assert_eq!(location.root(), Some(&*root));
    assert_eq!(location.host(), Some(&*host));
    let name = PathBuf::from(format!("{text}/src/lib.rs:2"));
    let (file, position) = crate::open::Name::from(name).open()?;
    assert_eq!(file.single_file(), Some(&*root.join("src/lib.rs")));
    assert_eq!(position.unwrap().line, Some(1));
    let around = crate::open::around(&root.join("src/lib.rs"), None, 0)?;
    assert_eq!(around.1.unwrap().path, "src/lib.rs");
    let named = open(
        &host,
        vec![there.to_str().unwrap().into(), "--staged".into()],
        false,
        NEVER,
    )?;
    assert!(named.chosen && named.location.comparison() == Some(&Local::Staged.comparison()));
    let names = list(&root.join("src"), NEVER)?;
    assert!(
        names
            .iter()
            .any(|item| item.name == "lib.rs" && !item.folder)
    );

    // However many there are, each one can be typed.
    fs::create_dir(there.join("many"))?;
    for n in 0..=ROWS {
        fs::write(there.join(format!("many/{n}")), "")?;
    }
    assert_eq!(list(&root.join("many"), NEVER)?.len(), ROWS + 1);
    fs::remove_dir_all(there.join("many"))?;
    assert!(list(&root.join("many"), NEVER).unwrap_err().is::<Gone>());

    let files = Files::Folder(root.clone());
    let disk = DiskPaths::default();
    let mut first: Vec<Hit> = vec![];
    // What can't be read there is told here.
    let locked = there.join("locked");
    fs::write(&locked, "beta")?;
    #[cfg(unix)]
    fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000))?;
    let readable = fs::read(&locked).is_ok();
    if readable {
        fs::remove_file(&locked)?;
    }
    let mut missed = 0;
    let around = search(
        &files,
        "beta",
        false,
        &Options::default(),
        &disk,
        |news| {
            if let crate::search::News::Missed(places) = news {
                missed = places.count;
            }
        },
        |hits| first = hits,
        NEVER,
    )?;
    assert_eq!((first.len(), around.len()), (2, 2));
    assert_eq!(missed, usize::from(!readable));
    let _ = fs::remove_file(&locked);
    assert_eq!(first[1].line, Some(1));
    assert_eq!(around[1].within, "main");
    names_of(&files, "lib", &disk)?;
    let candidates = crate::links::at("in lib.rs:2 and", 5, true).unwrap();
    let folders = vec![root.join("src")];
    let origin = crate::links::Origin {
        files: files.clone(),
        folders,
    };
    let link = candidates.resolve(&origin, || false).unwrap();
    assert!(matches!(link.target, crate::links::Target::File(hit) if hit.path == "src/lib.rs"));

    // A list of what is on that disk, which says when it changes.
    let folds = crate::tree::Expansion::default();
    let (found, watch) = tree(&files, "", &folds, NEVER, &mut |_| {})?;
    let mut watch = watch.unwrap();
    assert!(
        found
            .items
            .iter()
            .any(|item| item.path == "src" && item.folder)
    );
    let mut ignored = false;
    fs::write(there.join("fresh"), "")?;
    let started = std::time::Instant::now();
    loop {
        assert!(started.elapsed() < Duration::from_secs(20));
        match watch.next()? {
            Some(News::Ignored(paths, false)) => ignored = paths == ["ignored"],
            Some(News::Changed(changes)) => {
                assert!(changes.structural() && changes.touches(&root.join("fresh")));
                break;
            }
            _ => thread::sleep(Duration::from_millis(5)),
        }
    }
    assert!(ignored);

    let mut trees = None;
    let mut summaries = vec![];
    worktrees(
        &root,
        |list| trees = Some(list.trees),
        |root, _| summaries.push(root),
        NEVER,
    )?;
    assert_eq!(trees.unwrap()[0].root, root);
    assert_eq!(summaries, std::slice::from_ref(&root));
    let names = projects([root.clone()].into(), NEVER);
    assert_eq!(names[&root].branch, "feature");
    Ok(())
}

fn names_of(files: &Files, query: &str, disk: &DiskPaths) -> Result<()> {
    let mut hits = vec![];
    names(
        files,
        query,
        false,
        &[],
        disk,
        |_| {},
        |found| hits = found,
        NEVER,
    )?;
    assert_eq!(hits[0].path, "src/lib.rs");
    assert!(hits.len() <= NAMES);
    Ok(())
}

#[test]
fn a_lost_connection_ends_what_waits_and_keeps_what_was_read() -> Result<()> {
    let (dir, state) = (init(), tempfile::tempdir()?);
    let there = crate::open::canonical(dir.path())?;
    let text = "a line that takes some room\n".repeat(2000);
    fs::write(there.join("file"), &text)?;
    commit(&there);
    fs::write(there.join("file"), format!("{text}more\n"))?;
    let host = computer(state.path())?;
    let first = ready(&host).unwrap();
    let root = first.here_path(&there);
    let following = Following::new(root.clone(), Local::All.comparison());
    let (s, _) = following.snapshot();
    contents(Source::version(&s, false, "file", || false)?)?;
    // A language server that was busy no longer is.
    let (send, reports) = mpsc::channel();
    let name = format!("{host} · clangd");
    report(move |server, status| {
        let _ = send.send((server, status));
    });
    let say = Say::Progress {
        server: "clangd".into(),
        status: Some("Indexing".into()),
    };
    let (id, open, awaited) = (0, true, false);
    first.receive((
        Reply {
            id,
            open,
            awaited,
            say,
        },
        vec![],
    ));
    first.end(None);
    let said = reports.try_iter().filter(|(server, _)| *server == name);
    let said: Vec<_> = said.map(|(_, status)| status).collect();
    assert_eq!(said, [Some("Indexing".into()), None]);
    assert!(ready(&host).is_none());
    let ended = following.thread.map(|thread| thread.join().unwrap());
    let error = ended.unwrap().unwrap_err().to_string();
    assert!(error.contains("Lost the connection"), "{error}");
    // What was read is still here.
    let read = contents(Source::version(&s, false, "file", || false)?)?;
    assert_eq!(read.len(), text.len() + 5);
    // Whatever needs the connection says that it is lost and makes no other.
    let files = Files::Folder(root.clone());
    let errors = [
        Source::follow(&root, "file").err(),
        tree(&files, "", &Default::default(), NEVER, &mut |_| {}).err(),
        list(&root, NEVER).err(),
        mark(&s, vec!["file".into()], true, None, NEVER).err(),
    ];
    for error in errors {
        assert_eq!(Some(error.unwrap().to_string()), problem(&host));
    }
    assert!(matches!(HOSTS.lock().unwrap()[&host], State::Ready(_)));
    // The reader asks for one attempt, which can't work in a test.
    connect(&host, false);
    let refused = Source::follow(&root, "file").err().unwrap().to_string();
    assert!(refused.contains("No SSH in tests"), "{refused}");
    assert_eq!(problem(&host), Some(refused));

    let second = plug_in(&host, state.path())?;
    let following = Following::new(root, Local::All.comparison());
    let (s, _) = following.snapshot();
    following.until(|event| matches!(event, Event::Done(_)).then_some(()));
    received(&second);
    let again = contents(Source::version(&s, false, "file", || false)?)?;
    assert_eq!(again.len(), text.len() + 5);
    assert!(received(&second) < 200);
    Ok(())
}

#[test]
fn a_refusal_names_the_reason() {
    let because = |code, said| refused("me@pc:22", Some(code), said);
    assert_eq!(
        because(
            127,
            "sh: line 1: exec: tercet: not found (exit status: 127)"
        ),
        "Tercet isn’t installed on pc. It has to be there as well\n\
         sh: line 1: exec: tercet: not found (exit status: 127)"
    );
    assert!(because(1, "Unknown option --stdio").contains("too old"));
    assert_eq!(
        because(
            255,
            "Warning: x\nme@pc: Permission denied. (exit status: 255)"
        ),
        "Could not connect to pc · Warning: x\nme@pc: Permission denied. (exit status: 255)"
    );
}
