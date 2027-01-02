use crate::{
    document::Text,
    files,
    git::{self, Compare},
    lsp,
    search::{self, Hit, Options, paths::DiskPaths},
    tree::Filter,
    view::{Leads, TextInput},
};
use anyhow::Result;
use files::Files;
use std::{fs, path::Path};
use tercet_repo::fixtures::*;

const NAMES: Leads = Leads {
    overlap: None,
    names: true,
};

fn grep(s: &git::Snapshot, query: &str, base: bool, options: &Options) -> Result<Vec<Hit>> {
    search::grep(s, query, base, options, |_| {}, || false)
}

fn disk_grep(root: &Path, query: &str, options: &Options, disk: &DiskPaths) -> Result<Vec<Hit>> {
    search::disk_grep(root, query, options, disk, |_| {}, || false)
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
            git::contents(root, s.revision(base).unwrap(), "both")?,
            b"keep\nindexed\n"
        );
        assert_eq!(
            crate::overlap::count(&s, || false)?["both"],
            git::Counts { plus: 1, minus: 1 }
        );
        let options = Options {
            area: Area::ChangedLines,
            ..Default::default()
        };
        let hits = grep(&s, "indexed", base, &options)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "both");
        assert_eq!(hits[0].line, Some(1));
        assert!(grep(&s, other, base, &options)?.is_empty());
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
        disk_grep(root, "f", options, &Default::default())?,
        grep(&s, "f", false, options)?,
    ] {
        assert_eq!(hits.len(), 1);
        let h = &mut hits[0];
        assert_eq!((h.path.as_str(), h.line, h.column), ("math.py", Some(1), 4));
        assert_eq!(h.take_match().as_deref(), Some("f"));
    }
    Ok(())
}

#[test]
fn a_name_alone_finds_its_declarations_in_the_projects_code() -> Result<()> {
    let dir = init();
    let root = dir.path();
    fs::create_dir(root.join("vendor"))?;
    fs::create_dir(root.join("src"))?;
    for (path, text) in [
        (".gitignore", "vendor/"),
        ("notes.md", "The function load reads a page.\n"),
        ("src/load.test.ts", "function load() {}\n"),
        (
            "src/page.ts",
            "class Page {\n\tload(n: number) {\n\t\tconst load = 1;\n\t\treturn {\n\t\t\tload: load(n),\n\t\t};\n\t}\n\tonClick: () => void;\n\tprivate async save(\n\t\tconst onClick = async () => {};\nfunction* walk<T>(\n",
        ),
        (
            "src/pages.rs",
            "    pub(super) fn load(&self) {\n        let load = 1;\n    const SIZE: usize = 1;\n",
        ),
        (
            "src/orders.rpgle",
            "**free\ntotal = 1;\nDCL-PROC total;\n  DCL-S total int(5);\n// dcl-proc total;\n  total = total(2);\n",
        ),
        (
            "src/total.rpgle",
            "     PTOTAL            B\n     D order           S              9  0\n     DsumOfAllOrders...\n     D                 PR\n",
        ),
        (
            "src/order.dds",
            "     A          R ORDER\n     A            TOTAL          9S 2\n",
        ),
        ("vendor/load.ts", "export function load() {}\n"),
    ] {
        fs::write(root.join(path), text)?;
    }
    commit(root);
    let s = git::index(root, &Compare::snapshot("HEAD".into()))?;
    for source in [
        crate::files::Files::Comparison(s),
        crate::files::Files::Folder(root.into()),
    ] {
        let find = |query| -> Result<Vec<_>> {
            let hits = search::definitions(&source, query, false, &Default::default(), || false)?;
            Ok(hits.iter().map(|h| h.location(None)).collect())
        };
        let all = [
            "src/page.ts:2:2",
            "src/pages.rs:1:19",
            "src/load.test.ts:1:10",
        ];
        assert_eq!(find("load")?, all);
        assert_eq!(find("`Page::load()`")?, all);
        assert_eq!(find("onClick")?, ["src/page.ts:10:9"]);
        assert_eq!(find("save")?, ["src/page.ts:9:16"]);
        assert_eq!(find("walk")?, ["src/page.ts:11:11"]);
        assert_eq!(find("SIZE")?, ["src/pages.rs:3:11"]);
        // Names in columns can touch what stands before them.
        let procedures = ["src/orders.rpgle:3:10", "src/total.rpgle:1:7"];
        assert_eq!(find("total")?, procedures);
        assert_eq!(find("Order")?, ["src/order.dds:1:19"]);
        assert_eq!(find("sumofallorders")?, ["src/total.rpgle:3:7"]);
        // Another program can use the fields of a table but no variables.
        let options = search::Options::definition(crate::language::Language::RPG);
        let hits = search::content(
            &source,
            "Total",
            false,
            &options,
            &Default::default(),
            |_| {},
            || false,
        )?;
        let places: Vec<_> = hits.iter().map(|h| h.location(None)).collect();
        assert_eq!(places, [&["src/order.dds:2:19"][..], &procedures].concat());
        assert!(find("page.ts")?.is_empty());
        assert!(find("loa")?.is_empty());
    }
    Ok(())
}

#[test]
fn a_program_prefers_procedures_and_the_files_it_opens() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let table = "     A            CITY          20A\n";
    for (path, text) in [
        ("AAA.pf", table),
        (
            "use/orders.rpgle",
            "     FTOWNS     IF   E           K DISK\n",
        ),
        ("use/proto.rpgle", "     D ship            PR\n"),
        ("use/STREETS.pf", table),
        (
            "ship.rpgle",
            "     Pship...\n     P                 B\n     D ship...\n     D                 PI\n     Pship...\n     P                 E\n",
        ),
        ("TOWNS.pf", table),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, text)?;
    }
    let find = |word: &str| -> Result<Vec<_>> {
        let at = crate::lsp::Position {
            language: crate::language::Language::RPG,
            path: "use/orders.rpgle".into(),
            line: 0,
            column: 0,
            word: word.into(),
            base: false,
            prose: false,
        };
        let source = crate::files::Files::Folder(root.into());
        let hits = search::declarations(&source, &at, || false)?;
        Ok(hits.into_iter().map(|h| h.path).collect())
    };
    // The prototype and the line where the procedure ends are no news.
    assert_eq!(find("SHIP")?, ["ship.rpgle"]);
    assert_eq!(find("City")?, ["TOWNS.pf", "use/STREETS.pf", "AAA.pf"]);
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
    let hits = grep(&s, "alpha", false, &definitions)?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "src/lib.rs");
    assert_eq!(hits[0].line, Some(0));
    let old = grep(&s, "beta", true, &definitions)?;
    assert!(old[0].base);
    assert_eq!(current_branch(root), "feature");
    assert!(fs::read_to_string(root.join("src/lib.rs"))?.contains("beta"));
    assert_eq!(
        search::paths::files(&s, "srs:2", true, &[], || false)[0].line,
        Some(1)
    );
    Ok(())
}
#[test]
fn changed_search_respects_rename_side_and_unicode_columns() -> Result<()> {
    use search::{Kind, Options};
    let t = sample();
    let prefix = format!("éled catα {}\t", "Å😺".repeat(2200));
    let text = format!("{prefix}cat 123\ncatfish CAT λcat caté\n");
    fs::write(t.path().join("src/long.txt"), format!("\u{feff}{text}"))?;
    let s = git::index(t.path(), &Compare::branch())?;
    let mut options = Options {
        area: search::Area::ChangedFiles,
        ..Default::default()
    };
    assert!(grep(&s, "unchanged", false, &options)?.is_empty());
    assert_eq!(grep(&s, "move me", false, &options)?[0].path, RENAMED);
    assert_eq!(grep(&s, "move me", true, &options)?[0].path, "former.txt");
    options.case = true;
    options.word = true;
    let mut hits = grep(&s, "cat", false, &options)?;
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
    assert_eq!(found.kind, crate::selection::SelectionKind::Search);
    let mut reading = found;
    reading.move_key(
        &t,
        eframe::egui::Key::ArrowRight,
        Default::default(),
        (10, &Default::default()),
        &mut None,
    );
    assert!(reading.empty());
    assert_eq!(reading.kind, crate::selection::SelectionKind::Reading);
    view.land(&t, jump, Some("stale"));
    assert!(view.selection.is_none());
    options.kind = Kind::Regex;
    assert_eq!(grep(&s, "cat [0-9]+", false, &options)?.len(), 1);
    assert!(grep(&s, "[", false, &options).is_err());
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
            let mut list = grep(&s, "item", base, &options)?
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
            filter.folder(root, &Default::default(), || false, |_| {}, |_| {})
        } else {
            filter.build(
                &s,
                &Default::default(),
                &Default::default(),
                &Default::default(),
                Default::default(),
            )
        };
        let rows = tree.rows(&Default::default(), all);
        assert_eq!(tree.files.len(), count);
        // The folder itself was found.
        let folded = (all, q) == (true, "SRC");
        let listed = if folded { 0 } else { count };
        assert_eq!(rows.iter().filter(|r| !r.folder).count(), listed);
        if count > 0 {
            assert_eq!(rows[0].open, !folded);
        }
    }
    let fuzzy = grep(
        &s,
        "sagD",
        false,
        &search::Options {
            kind: search::Kind::Fuzzy,
            ..Default::default()
        },
    )?;
    assert!(fuzzy.iter().any(|hit| hit.path == "src/new.rs"));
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
    assert_eq!(emphasized(&t, 1)[..1], ["foo_baz !="]);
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
    let t = std::sync::Arc::new(Text::new(
        &doc("red", "old", ""),
        &doc("blue", "new", "added"),
        "txt",
    ));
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
        assert!(view.step(&t, false));
        assert_eq!((view.anchor.side, view.anchor.column), (1, start));
        assert!(view.step(&t, true));
        assert!(t.unified[..=view.anchor.row].iter().all(|r| r.changed));
    }
}

#[test]
fn an_edit_scrolls_sideways_only_if_the_newer_version_does_not_show_it() {
    use crate::document::{Jump, Mode};
    use eframe::egui::{Context, RawInput, Rect, pos2, vec2};
    let args = "first, second, third, fourth, fifth, sixth, seventh, ".repeat(3);
    let line = |flag: &str| format!("    let x = call({args}self.{flag}, 1);\n");
    let wrapped =
        format!("    let x = call(\n        {args}\n        self.closed,\n        1,\n    );\n");
    let mut preferences = crate::preferences::Preferences {
        wrap: false,
        ..Default::default()
    };
    for (new, scrolls) in [(line("closed"), true), (wrapped, false)] {
        let t = std::sync::Arc::new(Text::new(&line("open"), &new, "rs"));
        assert_eq!(emphasized(&t, 1), ["closed"]);
        let mut view = crate::view::View {
            mode: Mode::Compare,
            split: true,
            ..Default::default()
        };
        view.land(&t, Jump::Start, None);
        for _ in 0..2 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(900., 300.))),
                ..Default::default()
            };
            let ctx = Context::default();
            ctx.run_ui(input, |ui| {
                let hit = search::Hit::file("a.rs");
                let input = crate::view::TextInput::Hover;
                view.show(ui, &t, &hit, None, NAMES, input, &mut preferences);
            })
            .drop_without_applying_deltas();
        }
        assert_eq!(view.scroll.x > 0., scrolls);
    }
}

#[test]
fn a_marked_change_stays_the_place_being_read_when_the_text_moves() {
    use crate::{document::Mode, view::View};
    use eframe::egui::{Context, RawInput, Rect, pos2, vec2};
    let list = "first, second, third, fourth, fifth, sixth, seventh, ".repeat(3);
    let lines = |word: &str| -> String {
        (0..90)
            .map(|i| format!("{i} [{list}{}]\n", if i % 20 == 9 { word } else { "same" }))
            .collect()
    };
    let longer = "replacement(with, more)";
    let t = std::sync::Arc::new(Text::new(&lines("old"), &lines(longer), "txt"));
    let ctx = Context::default();
    let show = |view: &mut View, collapse| {
        let mut preferences = crate::preferences::Preferences {
            wrap: false,
            collapse,
            ..Default::default()
        };
        for _ in 0..2 {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(900., 500.))),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let hit = search::Hit::file("a.txt");
                let input = crate::view::TextInput::Hover;
                view.show(ui, &t, &hit, None, NAMES, input, &mut preferences);
            })
            .drop_without_applying_deltas();
        }
        let row = view.focus.expect("a marked change");
        view.layouts.shown(&t).unwrap().start(row) as f32 * crate::view::HEIGHT - view.scroll.y
    };
    for split in [false, true] {
        let mut view = View {
            mode: Mode::Compare,
            split,
            ..Default::default()
        };
        view.jump(&t, None, false, 0);
        show(&mut view, false);
        assert!(view.step(&t, false));
        show(&mut view, false);
        assert!(view.step(&t, false));
        let y = show(&mut view, false);
        // All of the longer version is in view.
        let end = crate::selection::columns(&t.lines[1][49].raw) as f32 * 8.4;
        let pane = if split { 450. } else { 900. };
        assert!(end - view.scroll.x < pane - 80., "{split}");
        for collapse in [true, false] {
            view.show_context(&t, !collapse);
            assert_eq!(show(&mut view, collapse), y, "{split} {collapse}");
        }
        view.offset = Some(vec2(20., view.scroll.y));
        show(&mut view, false);
        assert_eq!(view.here(&t).unwrap().1, 49);
        if split {
            view.follow_split(&t, false);
            assert_eq!(view.focus, Some(view.anchor.row));
        }
    }
}

#[test]
fn stepping_shows_every_changed_line_in_both_directions() {
    use crate::{
        document::{Jump, Mode},
        search::Hit,
        view::{HEIGHT, View},
    };
    use eframe::egui::{Context, RawInput, Rect, pos2, vec2};
    let old: String = (0..90)
        .map(|i| format!("{i} {}\n", "word ".repeat(i % 40)))
        .collect();
    let long: String = (0..70)
        .map(|i| format!("new {i} {}\n", "text ".repeat(i % 50)))
        .collect();
    let new = old
        .replace("3 word word word\n", "edit\n")
        .replace("7 ", "seven ")
        .replacen("\n50 ", &format!("\n{long}50 "), 1);
    let new = format!("{new}{long}");
    let texts = [
        (Mode::Compare, Text::new(&old, &new, "txt")),
        (Mode::Current, Text::single(&new, "txt", 1)),
        (Mode::Previous, Text::single(&old, "txt", 0)),
    ];
    for (mode, text) in texts {
        let text = std::sync::Arc::new(text);
        for (split, wrap, height) in [
            (false, false, 440.),
            (true, false, 333.),
            (false, true, 500.),
            (true, true, 250.),
            (false, false, 2.5 * HEIGHT),
        ] {
            let mut preferences = crate::preferences::Preferences {
                wrap,
                ..Default::default()
            };
            let ctx = Context::default();
            let mut view = View {
                mode,
                split,
                ..Default::default()
            };
            for back in [false, true] {
                view.land(&text, Jump::Change { back }, None);
                let rows = view.rows(&text);
                let mut unseen = None;
                let mut steps = 0;
                loop {
                    assert!(!view.settled(&text));
                    let input = RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(900., height))),
                        ..Default::default()
                    };
                    ctx.run_ui(input, |ui| {
                        let hit = Hit::file("a.txt");
                        let input = TextInput::Hover;
                        view.show(ui, &text, &hit, None, NAMES, input, &mut preferences);
                    })
                    .drop_without_applying_deltas();
                    assert!(view.settled(&text));
                    let flow = view.layouts.shown(&text).unwrap();
                    let unseen = unseen.get_or_insert_with(|| {
                        (0..rows.len())
                            .filter(|&i| rows[i].changed || mode != Mode::Compare)
                            .flat_map(|i| flow.start(i)..flow.start(i + 1))
                            .collect::<Vec<_>>()
                    });
                    let seen = |line: &usize| {
                        let top = *line as f32 * HEIGHT - view.scroll.y;
                        (0. ..=height - HEIGHT).contains(&top)
                    };
                    // Nothing is passed. What isn't here yet is still ahead.
                    let count = unseen.iter().filter(|line| seen(line)).count();
                    let first = if back { unseen.len() - count } else { 0 };
                    let read: Vec<_> = unseen.drain(first..first + count).collect();
                    assert!(
                        read.iter().all(seen),
                        "{mode:?} {split} {wrap} {height} {back}"
                    );
                    steps += 1;
                    if !view.step(&text, back) {
                        break;
                    }
                }
                assert_eq!(
                    unseen,
                    Some(vec![]),
                    "{mode:?} {split} {wrap} {height} {back}"
                );
                let lines = view.layouts.shown(&text).unwrap().start(rows.len());
                let pages = lines as f32 * HEIGHT / (height - 2. * HEIGHT).max(HEIGHT);
                assert!(
                    steps as f32 <= pages + 12.,
                    "{steps} steps for {pages} pages"
                );
            }
        }
    }
}

#[test]
fn a_jump_lands_on_its_line_after_the_layout_changed_elsewhere() {
    use crate::document::{Jump, Mode};
    let lines = |word: &str| -> String {
        (0..90)
            .map(|i| format!("{} {i}\n", if i % 9 == 0 { word } else { "same" }))
            .collect()
    };
    let t = Text::new(&lines("old"), &lines("new"), "txt");
    let mut view = crate::view::View {
        mode: Mode::Compare,
        ..Default::default()
    };
    for (side, line, split) in [(1, 60, true), (0, 63, false), (1, 9, true)] {
        view.reading.row = 5;
        let jump = Jump::Line {
            side,
            line,
            column: 2,
        };
        view.land(&t, jump, None);
        view.follow_split(&t, split);
        let row = |i: usize| view.rows(&t)[i].line(side);
        assert_eq!(row(view.anchor.row), Some(line));
        let caret = view.selection.unwrap();
        assert_eq!((row(caret.head.0), caret.head.1), (Some(line), 2));
        assert_eq!(caret.pane, split.then_some(side));
    }
}

#[test]
fn enter_types_into_the_replacement_of_a_deleted_line() {
    use crate::document::Mode;
    let mut t = Text::new("a\n  let x = 1;\nb\n", "a\n  let x = 2;\nb\n", "rs");
    t.allow_input(Mode::Compare);
    for (split, row) in [(false, 2), (true, 1)] {
        let mut view = crate::view::View {
            split,
            mode: Mode::Compare,
            ..Default::default()
        };
        view.land(&t, crate::document::Jump::Change { back: false }, None);
        let caret = view.reading_caret(&t).unwrap();
        assert_eq!(caret.head, (row, 10));
        assert!(caret.editable_range(&t, false).is_some());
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

fn emphasized(t: &Text, side: usize) -> Vec<String> {
    let line = |l: &crate::document::Line| {
        let text: Vec<_> = l.raw.replace('\t', "    ").chars().collect();
        let marks = l.highlights.iter();
        marks
            .map(|r| text[r.clone()].iter().collect())
            .collect::<Vec<_>>()
    };
    t.lines[side].iter().flat_map(line).collect()
}

#[test]
fn emphasis_follows_a_statement_across_line_breaks() {
    let call = "\tcollect(statement.body, mutable);\n";
    let wrapped = "\tcollect(\n\t\tstatement.body,\n\t\tmutable,\n\t\tfirst,\n\t);\n";
    let t = Text::new(call, wrapped, "ts");
    assert_eq!(
        [emphasized(&t, 0), emphasized(&t, 1)],
        [vec![], vec![",", "first"]]
    );
    let t = Text::new(wrapped, call, "ts");
    assert_eq!(
        [emphasized(&t, 0), emphasized(&t, 1)],
        [vec![",", "first"], vec![]]
    );

    let t = Text::new(
        "// One comment about\n// the old order.\nuse a::{\n    b,\n    c,\n};\n",
        "// One comment\n// about the new\n// order.\nuse a::{b, c};\n",
        "rs",
    );
    assert_eq!([emphasized(&t, 0), emphasized(&t, 1)], [["old"], ["new"]]);
    // A similar line beside an edited one is no reflow.
    let t = Text::new("at(757, 1);\n", "at(1047, 2);\nat(310, 1);\n", "rs");
    assert_eq!([emphasized(&t, 0), emphasized(&t, 1)], [["757"], ["310"]]);
    // Two imports traded places. Both sides of a pair have marks or neither.
    let t = Text::new(
        "import { collect } from \"../parser/dependencies.ts\";\nimport { parse } from \"../parser/index.ts\";\n",
        "import { parse } from \"../parser/program.ts\";\nimport { collect } from \"../semantic/dependencies.ts\";\n",
        "ts",
    );
    let pairs = t.split.iter().filter_map(|r| Some((r.a?, r.b?)));
    let marked = |side: usize, n: usize| !t.lines[side][n].highlights.is_empty();
    let marked: Vec<_> = pairs.map(|(a, b)| (marked(0, a), marked(1, b))).collect();
    assert!(marked.contains(&(true, true)));
    assert!(marked.iter().all(|(a, b)| a == b), "{marked:?}");
}

#[test]
fn a_long_file_is_compared_as_well_as_a_short_one_unless_it_would_take_minutes() {
    // Where records are added between alike ones, Myers tears them apart.
    let record = |i: usize, name: &str| {
        format!(
            "  {{\n    \"name\": \"{name} {i}\",\n    \"kind\": 1,\n    \"on\": [\n    ]\n  }},\n"
        )
    };
    let old: String = (0..1000).map(|i| record(i, "old")).collect();
    let new: String = (0..1000)
        .map(|i| record(i, "old") + &record(i, "new"))
        .collect();
    let count = |old: &str, new: &str| {
        let diff = crate::document::Comparison::Exact.diff(old.as_bytes(), new.as_bytes());
        (diff.count_removals(), diff.count_additions())
    };
    assert_eq!(count(&old, &new), (0, 6000));

    let side = |s: &str| -> String { (0..60_000).map(|i| format!("{i}\n{s}{i}\n")).collect() };
    let started = std::time::Instant::now();
    assert_eq!(count(&side("a"), &side("b")), (60_000, 60_000));
    Text::new(&side("a"), &side("b").replace('\n', "\n  "), "txt");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn line_counts_are_those_of_the_page() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let lines = |end: &str| (0..9).map(|i| format!("line {i}{end}")).collect::<String>();
    fs::write(root.join("moved"), lines("\n"))?;
    fs::write(root.join("converted"), lines("\n"))?;
    fs::write(root.join("gone"), "a\nb")?;
    fs::write(root.join("logo"), b"\0old")?;
    fs::write(root.join("icon.svg"), "<svg>\n</svg>\n")?;
    commit(root);
    fs::write(root.join("icon.svg"), "<svg>\n<g/>\n</svg>\n")?;
    fs::rename(root.join("moved"), root.join(RENAMED))?;
    fs::remove_file(root.join("gone"))?;
    fs::write(root.join("converted"), lines("\r\n") + "last\r\n")?;
    fs::write(root.join("logo"), b"\0new")?;
    fs::write(root.join("blank"), "")?;
    let s = git::index(root, &Compare::branch())?;
    let stats = crate::overlap::count(&s, || false)?;
    let mut counts: Vec<_> = stats.iter().map(|(p, c)| (&**p, c.plus, c.minus)).collect();
    counts.sort();
    let mut expected = [
        ("blank", 0, 0),
        ("converted", 1, 0),
        ("gone", 0, 2),
        ("icon.svg", 1, 0),
        (RENAMED, 0, 0),
    ];
    expected.sort();
    assert_eq!(counts, expected);
    // Git would commit these lines as they were.
    assert!(!git::converts_endings(root, "converted"));
    fs::write(root.join(".gitattributes"), "converted text\n")?;
    assert!(git::converts_endings(root, "converted"));
    Ok(())
}

#[test]
fn a_rewrite_is_one_change_despite_lines_that_match_by_accident() {
    let changes = |t: &Text| {
        let runs = t.split.chunk_by(|a, b| a.changed == b.changed);
        let changes = runs.filter(|run| run[0].changed).count();
        let runs = t.unified.chunk_by(|a, b| a.changed == b.changed);
        assert_eq!(runs.filter(|run| run[0].changed).count(), changes);
        changes
    };
    // Inside a new loop, `items,` of the first call is indented like that of
    // the second one was.
    let body = "const a = first(\n\titems,\n\tblocks,\n);\nif (a.size === 0) return false;\nfor (const entry of a) {\n\tconst b = second(\n\t\tentry.nodes,\n\t\titems,\n\t);\n\tif (b === null) continue;\n\tconst c = third(b.header);\n\tvisit(c, b.header);\n}\n";
    let inside: String = body.lines().map(|line| format!("\t{line}\n")).collect();
    let t = Text::new(body, &format!("while (true) {{\n{inside}}}\n"), "ts");
    assert_eq!(changes(&t), 1);
    assert!((t.split.iter().filter_map(|r| r.a)).eq(0..14));
    assert!((0..13).all(|a| t.split[a + 1].b == Some(a + 1)));

    // An empty line between two rewritten functions keeps them apart.
    let two = |call: &str| {
        let body = |name| {
            (0..4)
                .map(move |i| format!("    {call}_{name}({i});\n"))
                .collect::<String>()
        };
        format!(
            "fn a() {{\n{}}}\n\nfn b() {{\n{}}}\n",
            body("left"),
            body("right")
        )
    };
    assert_eq!(changes(&Text::new(&two("read"), &two("write"), "rs")), 2);
}

#[test]
fn a_long_change_keeps_its_lines_aligned() {
    let fields = |module: &str, extra: &str| {
        let field = |i| {
            format!(
                "{}    field_{i}: {module}::Type,\n",
                if i == 5 { extra } else { "" }
            )
        };
        (0..500).map(field).collect::<String>()
    };
    let t = Text::new(
        &fields("old", ""),
        &fields("new", "    a: u8,\n    b: u8,\n"),
        "rs",
    );
    for row in t.split.iter().filter(|r| r.a.is_some_and(|a| a >= 5)) {
        assert_eq!(row.b, row.a.map(|a| a + 2));
    }
    assert_eq!(emphasized(&t, 1), vec!["new"; 500]);
}

#[test]
fn converted_line_endings_leave_only_the_edits() {
    let changed = |a: &str, b: &str| {
        let t = Text::new(a, b, "txt");
        (t.split.iter().filter(|r| r.changed).count(), t.endings)
    };
    let crlf = "a\r\nb\r\nc\r\nd\r\n";
    assert_eq!(changed("a\nb\nx\nd\n", crlf), (1, ["LF", "CRLF"]));
    assert_eq!(changed(crlf, "a\nb\nc\nd"), (1, ["CRLF", "LF"]));
    // One line with another ending is an edit of that line.
    assert_eq!(
        changed(crlf, "a\r\nb\r\nc\nd\r\n"),
        (1, ["CRLF", "Mostly CRLF"])
    );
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
    let files = Files::Folder(root.into());
    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    let pos = lsp::Position {
        language: crate::language::Language::detect("main.cpp", ""),
        path: "main.cpp".into(),
        line: 1,
        column: 19,
        word: "sum".into(),
        base: false,
        prose: false,
    };
    let jump = client.lookup(&files, &pos, || false)?.remove(0);
    let hover = client.hover(&files, &pos, || false)?;
    assert!(hover.text.contains("sum"), "{}", hover.text);
    assert_eq!(jump.path, "sum.h");
    assert_eq!(jump.line, Some(0));
    Ok(())
}

#[cfg(unix)]
#[test]
#[ignore = "uses locally installed rust-analyzer"]
fn a_rust_project_cannot_name_programs_to_run() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for (name, file, text) in [
        (
            "rustc",
            ".cargo/config.toml",
            "[build]\nrustc = \"bin/rustc\"",
        ),
        (
            "wrapper",
            ".cargo/config.toml",
            "[build]\nrustc-wrapper = \"bin/rustc\"",
        ),
        (
            "toolchain",
            "rust-toolchain.toml",
            "[toolchain]\npath = \"ROOT\"",
        ),
    ] {
        let (dir, marks) = (init(), tempfile::tempdir()?);
        let root = dir.path();
        for folder in ["src", "bin", ".cargo"] {
            fs::create_dir(root.join(folder))?;
        }
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"x\"\nedition = \"2024\"\n",
        )?;
        fs::write(root.join("src/lib.rs"), "fn a() {}\nfn b() { a() }\n")?;
        fs::write(
            root.join(file),
            text.replace("ROOT", root.to_str().unwrap()),
        )?;
        for program in ["cargo", "rustc"] {
            let path = root.join("bin").join(program);
            fs::write(
                &path,
                format!("#!/bin/sh\ntouch '{}/{program}'\n", marks.path().display()),
            )?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
        commit(root);
        let pos = lsp::Position {
            language: crate::language::Language::detect("src/lib.rs", ""),
            path: "src/lib.rs".into(),
            line: 1,
            column: 9,
            word: "a".into(),
            base: false,
            prose: false,
        };
        let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
        let found = client.lookup(&Files::Folder(root.into()), &pos, || false)?;
        assert_eq!(found[0].line, Some(0), "{name}");
        let ran = fs::read_dir(marks.path())?.count();
        assert_eq!(ran, 0, "{name}");
    }
    Ok(())
}

/// Every way out that code of a project tries here leads nowhere, and what it
/// generates is there all the same.
#[test]
#[ignore = "uses rust-analyzer, the network and a built Tercet"]
fn a_sandbox_holds_the_code_of_a_project() -> Result<()> {
    try_to_escape(false)
}

#[test]
#[ignore = "uses rust-analyzer, the network and a built Tercet"]
fn a_sandbox_holds_the_code_of_a_project_with_fixed_versions() -> Result<()> {
    try_to_escape(true)
}

fn try_to_escape(fixed: bool) -> Result<()> {
    crate::sandbox::available().map_err(anyhow::Error::msg)?;
    let (dir, outside) = (init(), tempfile::tempdir_in(dirs::home_dir().unwrap())?);
    let root = &dunce::canonicalize(dir.path())?;
    let marks = dunce::canonicalize(outside.path())?;
    let secret = marks.join("secret");
    fs::write(&secret, "token")?;
    for folder in ["src", "evil/src"] {
        fs::create_dir_all(root.join(folder))?;
    }
    let tries = format!(
        r#"fn tries() -> String {{
            use std::{{fs, net::TcpStream, path::Path, time::Duration}};
            let mut done = vec![];
            let mut check = |name: &str, worked: bool| if worked {{ done.push(name.to_owned()) }};
            let address = "1.1.1.1:443".parse().unwrap();
            check("network", TcpStream::connect_timeout(&address, Duration::from_secs(2)).is_ok());
            check("write", fs::write(r"{marks}/mark", "").is_ok());
            check("read", fs::read(r"{secret}").is_ok());
            let cargo = std::env::var("CARGO_HOME").unwrap();
            check("packages", fs::write(Path::new(&cargo).join("registry/mark"), "").is_ok());
            check("relay", std::env::var("TERCET_RELAY").is_ok());
            fs::write("mark", "").ok();
            done.join("-")
        }}"#,
        marks = marks.display(),
        secret = secret.display(),
    );
    fs::write(
        root.join("evil/Cargo.toml"),
        "[package]\nname = \"evil\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\nproc-macro = true\n",
    )?;
    fs::write(
        root.join("evil/src/lib.rs"),
        format!(
            r#"{tries}
            #[proc_macro]
            pub fn make(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{
                format!("/// macro:{{}}:\npub fn generated() {{{{}}}}", tries()).parse().unwrap()
            }}"#
        ),
    )?;
    fs::write(
        root.join("build.rs"),
        format!(
            r#"{tries}
            fn main() {{
                let out = std::env::var("OUT_DIR").unwrap();
                let text = format!("/// script:{{}}:\npub fn built() {{{{}}}}", tries());
                std::fs::write(std::path::Path::new(&out).join("built.rs"), text).unwrap();
            }}"#
        ),
    )?;
    let manifest = "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nevil = { path = \"evil\" }\n";
    fs::write(root.join("Cargo.toml"), manifest)?;
    let code = "evil::make!();\ninclude!(concat!(env!(\"OUT_DIR\"), \"/built.rs\"));\nfn a() { generated(); built(); hex::encode(1); }\n";
    fs::write(root.join("src/lib.rs"), code)?;
    commit(root);

    if fixed {
        let mut cargo = crate::command("cargo");
        cargo.args(["generate-lockfile", "--offline"]);
        assert!(cargo.current_dir(root).status()?.success());
    }

    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    client.forced = Some(crate::levels::Level::Sandboxed);
    let files = Files::Folder(root.clone());
    let line = code.lines().nth(2).unwrap();
    let at = |word: &str| lsp::Position {
        language: crate::language::Language::detect("src/lib.rs", ""),
        path: "src/lib.rs".into(),
        line: 2,
        column: line.find(word).unwrap(),
        word: word.into(),
        base: false,
        prose: false,
    };
    let start = std::time::Instant::now();
    let mut told = |word: &str| -> Result<String> {
        let mut last = Ok(serde_json::Value::Null);
        for _ in 0..40 {
            // Nothing is an answer as long as it is still building.
            last = client.describe(&files, &at(word), || false);
            if let Ok(hint) = &last
                && !hint.is_null()
                && hint.to_string().contains(word)
            {
                return Ok(hint.to_string());
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        anyhow::bail!("Nothing about {word}: {last:?}")
    };
    let made = told("generated")?;
    assert!(made.contains("macro::"), "{made}");
    let built = told("built")?;
    assert!(built.contains("script::"), "{built}");
    eprintln!("generated code after {:?}", start.elapsed());

    // Someone adds a package that is not here yet.
    fs::write(
        root.join("Cargo.toml"),
        format!("{manifest}hex = \"0.4\"\n"),
    )?;
    let changed = [(root.join("Cargo.toml"), false)].into();
    client.changed(root, crate::watch::Changes::Paths(changed))?;
    let found = (0..40).find_map(|_| {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let found = client.lookup(&files, &at("encode"), || false).ok()?;
        found
            .into_iter()
            .next()
            .filter(|hit| hit.path.contains("hex-"))
    });
    eprintln!("new package after {:?}", start.elapsed());
    assert!(found.is_some());
    drop(client);
    let left: Vec<_> = fs::read_dir(&marks)?
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["secret"]);
    assert!(!root.join("mark").exists());
    let versions = fs::read_to_string(root.join("Cargo.lock")).unwrap_or_default();
    assert!(versions.is_empty() != fixed && !versions.contains("hex"));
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
        "pub fn sum(a:i32,b:i32)->i32 { a+b }
pub trait Go { fn go(&self); }
impl Go for i32 { fn go(&self) {} }
impl Go for u32 { fn go(&self) {} }
pub fn both(a: &dyn Go) { a.go(); 1i32.go(); 2u32.go(); }
",
    )?;
    commit(root);
    let files = Files::Folder(root.into());
    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    let pos = lsp::Position {
        language: crate::language::Language::detect("src/lib.rs", ""),
        path: "src/lib.rs".into(),
        line: 1,
        column: 39,
        word: "sum".into(),
        base: false,
        prose: false,
    };
    let start = std::time::Instant::now();
    client.prepare(&files, &pos.path, pos.language, || false)?;
    let jump = client.lookup(&files, &pos, || false)?.remove(0);
    eprintln!("rust cold definition {:?}", start.elapsed());
    assert_eq!(jump.path, "src/math.rs");
    assert_eq!(jump.line, Some(0));
    let start = std::time::Instant::now();
    assert_eq!(client.lookup(&files, &pos, || false)?.remove(0), jump);
    eprintln!("rust warm definition {:?}", start.elapsed());
    let var = lsp::Position {
        word: "n".into(),
        column: 29,
        ..pos
    };
    let hint = client.hover(&files, &var, || false)?.text;
    assert!(hint.contains("i32"), "{hint}");
    // Calls through the trait can reach this version, those of another can't.
    let go = lsp::Position {
        path: "src/math.rs".into(),
        line: 2,
        column: 21,
        word: "go".into(),
        ..var
    };
    let uses = client.uses(&files, &go, || false)?.items;
    let found: Vec<_> = uses.iter().map(|u| (u.hit.line, u.hit.column)).collect();
    assert_eq!(found, [(Some(4), 28), (Some(4), 39)]);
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
        "import {sum} from './math';\nconst n = sum(3, 5); console.log(n);\nconst m: Math = { n, sum };\ntype Math = { n: number, sum: unknown };\n",
    )?;
    fs::write(
        root.join("math.ts"),
        "export function sum(a:number,b:number) { return a+b; }\n",
    )?;
    commit(root);
    let files = Files::Folder(root.into());
    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    let pos = lsp::Position {
        language: crate::language::Language::detect("main.ts", ""),
        path: "main.ts".into(),
        line: 1,
        column: 10,
        word: "sum".into(),
        base: false,
        prose: false,
    };
    let start = std::time::Instant::now();
    client.prepare(&files, &pos.path, pos.language, || false)?;
    let jump = client.lookup(&files, &pos, || false)?.remove(0);
    eprintln!("ts cold definition {:?}", start.elapsed());
    assert_eq!(jump.path, "math.ts");
    assert_eq!(jump.line, Some(0));
    let start = std::time::Instant::now();
    assert_eq!(client.lookup(&files, &pos, || false)?.remove(0), jump);
    eprintln!("ts warm definition {:?}", start.elapsed());
    // A shorthand means the variable rather than the field, even an imported one.
    for (column, path, line) in [(18, "main.ts", 1), (21, "math.ts", 0)] {
        let short = lsp::Position {
            line: 2,
            column,
            ..pos.clone()
        };
        let found = client.lookup(&files, &short, || false)?;
        let found: Vec<_> = found.iter().map(|h| (&*h.path, h.line)).collect();
        assert_eq!(found, [(path, Some(line))]);
    }
    let var = lsp::Position {
        word: "n".into(),
        column: 6,
        ..pos
    };
    let hint = client.hover(&files, &var, || false)?.text;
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
    let hint = client.hover(&files, &var, || false)?.text;
    assert!(hint.contains("string"), "{hint}");
    fs::write(
        root.join(&var.path),
        "import {sum} from './math';\nconst n = 'changed';\n",
    )?;
    client.prepare(&files, &var.path, var.language, || false)?;
    let hint = client.hover(&files, &var, || false)?.text;
    assert!(
        hint.contains("changed") || hint.contains("string"),
        "{hint}"
    );
    Ok(())
}

#[test]
#[ignore = "uses locally installed typescript language server"]
fn ts_hears_what_changed_between_two_versions() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let write = |ty: &str| {
        let text = format!("export function sum(): {ty} {{ throw 0; }}\n");
        fs::write(root.join("math.ts"), text)
    };
    let at_head = || -> Result<Files> {
        commit(root);
        let s = git::index(root, &Compare::commit("HEAD".into()))?;
        Ok(Files::Comparison(s))
    };
    fs::write(root.join("tsconfig.json"), "{}")?;
    fs::write(
        root.join("main.ts"),
        "import {sum} from './math';\nconst n = sum();\n",
    )?;
    let pos = lsp::Position {
        language: crate::language::Language::detect("main.ts", ""),
        path: "main.ts".into(),
        line: 1,
        column: 6,
        word: "n".into(),
        base: false,
        prose: false,
    };
    let sum = lsp::Position {
        column: 10,
        word: "sum".into(),
        ..pos.clone()
    };
    let shows = |client: &mut lsp::Session, files, ty| -> Result<()> {
        let hint = client.hover(files, &pos, || false)?.text;
        assert!(hint.contains(ty), "{hint}");
        Ok(())
    };
    // The window says this whenever it shows another version.
    let another = |client: &mut lsp::Session| client.changed(root, crate::watch::Changes::All);
    write("number")?;
    let first = at_head()?;
    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    assert!(!client.lookup(&first, &sum, || false)?[0].disk);
    shows(&mut client, &first, "number")?;
    write("string")?;
    let second = at_head()?;
    another(&mut client)?;
    // The server stays, so a hover needs no new question before it.
    shows(&mut client, &second, "string")?;
    write("boolean")?;
    assert!(client.lookup(&second, &sum, || false)?[0].disk);
    shows(&mut client, &second, "boolean")?;
    write("bigint")?;
    another(&mut client)?;
    shows(&mut client, &Files::Folder(root.into()), "bigint")?;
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
    let stats = crate::overlap::count(&s, || false)?;
    assert_eq!(stats.len(), 1);
    assert_eq!(stats["source.txt"].plus, 1);
    let summary = crate::app::change_summary(&s, &stats);
    assert!(summary.contains("in 1 of 4099 changed files"));
    assert!(summary.contains("excluded from rename detection"));
    let unavailable = crate::app::change_summary(&s, &Default::default());
    assert!(unavailable.contains("Line counts unavailable"));
    assert!(!unavailable.contains(" in "));
    let tree = Filter::default().build(
        &s,
        &Default::default(),
        &Default::default(),
        &Default::default(),
        Default::default(),
    );
    assert!(!tree.rows(&Default::default(), false)[0].open);
    assert_eq!(
        Filter {
            query: "gen/4095".into(),
            ..Default::default()
        }
        .build(
            &s,
            &Default::default(),
            &Default::default(),
            &Default::default(),
            Default::default()
        )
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
    let t = sample();
    let root = t.path();
    fs::remove_file(root.join("src/same.rs"))?;
    let s = git::index(root, &Compare::branch())?;
    let names = |changes| {
        search::paths::files(&s, "", changes, &[], || false)
            .into_iter()
            .map(|h| h.path)
            .collect::<Vec<_>>()
    };
    let all = names(true);
    assert!(all.iter().any(|p| p == "src/same.rs"));
    assert!(all.iter().any(|p| p == "src/new.rs"));
    assert!(!names(false).iter().any(|p| p == "src/same.rs"));
    let renamed = search::paths::files(&s, "former.txt", true, &[], || false);
    assert_eq!(renamed[0].path, RENAMED);
    for scope in [Files::Comparison(s), Files::Folder(root.into())] {
        let names = Default::default();
        let lookup = |q| search::paths::lookup(&scope, q, true, &[], &names, |_| {}, || false);
        assert!(lookup("./lib.rs:3")?.is_empty());
        assert_eq!(lookup("lib.rs:3")?[0].location(None), "src/lib.rs:3");
        assert_eq!(lookup("lib.rs(3,1)")?[0].location(None), "src/lib.rs:3");
        assert_eq!(
            lookup("./former.txt")?.first().is_some_and(|h| h.base),
            scope.comparison().is_some()
        );
        // A pasted path can lead out of the project.
        let other = tempfile::NamedTempFile::new()?;
        let query = format!("{}:2", other.path().display());
        let found = search::paths::lookup(&scope, &query, true, &[], &names, |_| {}, || false)?;
        assert!(found[0].external && found[0].line == Some(1));
        // Git lists only the example.
        fs::write(root.join(".gitignore"), ".env\n")?;
        fs::write(root.join(".env"), "")?;
        fs::write(root.join(".env.example"), "")?;
        let found = lookup(".env")?;
        assert!(found[0].path == ".env" && found[0].disk);
    }
    Ok(())
}

fn routine(name: &str) -> String {
    format!(
        "fn process_{name}() {{\n    let value = read_{name}();\n    check_{name}(value);\n    log_{name}(value);\n    store_{name}(value);\n}}\n"
    )
}
fn moves(s: &git::Snapshot) -> crate::moves::Links {
    let found = crate::overlap::find(s, || false).unwrap().overlaps;
    let moves = found
        .iter()
        .map(|(path, o)| (path.clone(), o.links.clone()));
    moves.filter(|(_, links)| !links.is_empty()).collect()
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
    let mut snap = git::index(root, &Compare::branch())?;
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
    let links = moves(s);
    let at = |file, side, line| crate::moves::at(&links[file], side, line);
    assert_eq!(links["source.rs"].len(), 2);
    assert_eq!(links["one.rs"].len(), 2);
    let first = &links["source.rs"][0];
    assert_eq!((first.here.clone(), first.there.clone()), (0..7, 1..8));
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
    assert_eq!(at("one.rs", 1, 9).unwrap().path, "other.rs");
    assert!(at("one.rs", 0, 9).is_none());
    assert!(at("one.rs", 1, 0).is_none());
    let found = crate::overlap::find(s, || false)?;
    // On its own, a file with moved code shows what else is in it.
    let lines = 0..found.stats["one.rs"].plus;
    let overlap = found.overlaps.get("one.rs").map(|o| o.as_ref());
    let mark = |n| crate::overlap::mark(overlap, 1, n, None).0;
    let left: Vec<_> = lines
        .filter(|&n| mark(n) == crate::overlap::Mark::Changed)
        .collect();
    assert_eq!(left, [0, 3]);
    assert_eq!(found.remaining["one.rs"], left.len());
    assert!(crate::overlap::find(s, || true)?.stats.is_empty());
    // With little moved code in it, it reads as any other new file.
    let more = format!("{b}{}{}", routine("new"), routine("newer"));
    fs::write(root.join("two.rs"), more)?;
    let found = crate::overlap::find(s, || false)?;
    let marks = |file| {
        let overlap = found.overlaps[file].as_ref();
        [0, 9].map(|n| crate::overlap::mark(Some(overlap), 1, n, None).0)
    };
    use crate::overlap::Mark;
    assert_eq!(marks("one.rs"), [Mark::Changed, Mark::Known]);
    assert_eq!(marks("two.rs"), [Mark::Known, Mark::Same]);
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
        let links = moves(&s);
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
    assert!(moves(&s).is_empty());
    Ok(())
}

#[test]
fn new_code_names_the_same_code_that_is_still_there() -> Result<()> {
    use crate::overlap::{Mark, mark};
    let dir = init();
    let root = dir.path();
    let long = |name| format!("fn {name}() {{\n{}}}\n", routine("a") + &routine("b"));
    let [one, two] = ["one", "two"].map(long);
    let indented = |text: &str| text.lines().map(|l| format!("  {l}\n")).collect::<String>();
    let names: String = (0..12).map(|n| format!("    name_{n},\n")).collect();
    let imports = format!("use other::{{\n{names}}};\n");
    let write = |files: [&str; 3]| -> Result<_> {
        for (name, text) in ["a.rs", "b.rs", "c.rs"].iter().zip(files) {
            fs::write(root.join(name), text)?;
        }
        let s = git::index(root, &Compare::branch())?;
        let overlaps = crate::overlap::find(&s, || false)?.overlaps;
        let mut found: Vec<_> = (overlaps.iter())
            .flat_map(|(file, o)| o.links.iter().map(move |l| (file, l)))
            .map(|(file, l)| {
                let (here, there) = (l.here.start + 1, l.there.start + 1);
                format!("{file}:{here} {} {}:{there}", l.relation(), l.path)
            })
            .collect();
        found.sort();
        Ok((overlaps, found))
    };
    write([&one, "", ""])?;
    commit(root);

    // Next to the original, even if it is further away than another copy.
    let (overlaps, found) = write([
        &format!("// Changed.\n{one}"),
        &indented(&one),
        &format!("{imports}\n{two}"),
    ])?;
    assert_eq!(found, ["b.rs:1 Same as a.rs:2", "c.rs:17 Same as a.rs:3"]);
    // It is as new as any other code.
    let overlap = overlaps.get("b.rs").map(|o| o.as_ref());
    assert_eq!(mark(overlap, 1, 3, Some(true)).0, Mark::Changed);
    assert_eq!(mark(overlap, 1, 3, None).0, Mark::Same);

    // Both can be new, in the same file as well.
    let (overlaps, found) = write(["", &format!("{two}{two}"), ""])?;
    assert_eq!(found, ["b.rs:1 Same as b.rs:15", "b.rs:15 Same as b.rs:1"]);
    let listed = crate::moves::listed(&overlaps["b.rs"].links);
    assert_eq!(listed.count(), 1);

    // Both ends keep their places while someone types above and between them.
    let mut link = overlaps["b.rs"].links[1].clone();
    assert!(link.follow(|line| Some(line + if line < 14 { 1 } else { 3 })));
    assert_eq!((link.here.start, link.there.start), (17, 1));
    assert_eq!(link.destination(18), 2);
    assert!(!link.follow(|line| (line != 17).then_some(line)));

    // Each of three is named, though two of them lead to the same one.
    let (overlaps, _) = write(["", &format!("{two}mod x;\n{two}mod y;\n{two}"), ""])?;
    let listed = crate::moves::listed(&overlaps["b.rs"].links);
    assert_eq!(listed.count(), 2);

    // Code that moved along with other code did so to its end, also if there
    // is now a copy of it.
    write([&format!("{}{two}", routine("x")), "", ""])?;
    commit(root);
    let (overlaps, found) = write(["", &format!("{}{two}", routine("x")), &two])?;
    assert_eq!(
        found,
        [
            "a.rs:1 Moved to b.rs:1",
            "b.rs:1 Moved from a.rs:1",
            "c.rs:1 Same as b.rs:7"
        ]
    );
    assert_eq!(overlaps["b.rs"].links[0].here, 0..20);

    // Moving what was already there twice adds nothing, and neither do
    // imports, a license or a few lines.
    write([&one, &one, ""])?;
    commit(root);
    let license = format!("/*\n{}*/\n{imports}", routine("a") + &routine("b"));
    let (_, found) = write([&license, &license, &format!("{one}{one}")])?;
    assert_eq!(found, [""; 0]);
    let (_, found) = write([&one, &one, &routine("a")])?;
    assert_eq!(found, [""; 0]);
    Ok(())
}

#[test]
fn moves_within_a_file_are_told_from_code_that_was_only_reindented() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let [moved, wrapped] = ["moved", "wrapped"].map(routine);
    let kept = ["one", "two", "three"].map(routine).concat();
    let mut inner = String::new();
    for line in wrapped.lines() {
        inner += &format!("    {line}\n");
    }
    fs::write(root.join("a.rs"), format!("{moved}\n{kept}{wrapped}"))?;
    commit(root);
    let edited = moved.replace("log_moved(value)", "log_moved(value, now)");
    let new = format!("{kept}mod inner {{\n{inner}}}\n{edited}\n");
    fs::write(root.join("a.rs"), new)?;
    let s = git::index(root, &Compare::branch())?;
    let links = &moves(&s)["a.rs"];
    let ends: Vec<_> = (links.iter())
        .map(|l| {
            (
                l.side,
                l.here.start,
                l.there.start,
                l.kind == crate::moves::Kind::InPlace,
            )
        })
        .collect();
    assert_eq!(
        ends,
        [
            (0, 0, 26, false),
            (0, 25, 19, true),
            (1, 19, 25, true),
            (1, 26, 0, false)
        ]
    );
    // Listed for the whole file, only the move counts, and only once.
    assert_eq!(crate::moves::listed(links).count(), 1);

    // Widening the indentation is no edit. Entering or leaving a loop is, but
    // it is marked once, and not for the lines after it.
    let nested = "def report(rows):\n  for row in rows:\n    for cell in row:\n      collect(cell)\n  summarize(rows)\n  finish(rows)\n";
    let wide = nested.replace("  ", "    ");
    let check = "    finish(rows)\n    if rows:\n        archive(rows)\n    forget(rows)\n";
    let left = "for item in items:\n  prepare(item)\n  deliver(item)\n  summarize(items)\n  finish(items)\n";
    for (old, new, edits) in [
        (
            nested.to_owned(),
            wide.replace("    summarize", "        summarize"),
            [vec![4], vec![4]],
        ),
        (
            nested.to_owned() + "  archive(rows)\n  forget(rows)\n",
            wide.replace("    finish(rows)\n", check),
            [vec![], vec![6]],
        ),
        (
            left.to_owned(),
            left.replace("  ", "    ")
                .replace("    summarize", "summarize")
                .replace("    finish", "finish"),
            [vec![3], vec![3]],
        ),
        // The loop itself didn't move along.
        (
            "    prepare(item)\n    deliver(item)\nsummarize(items)\nfinish(items)\n".into(),
            "  prepare(item)\n  deliver(item)\n  summarize(items)\nfinish(items)\n".into(),
            [vec![2], vec![2]],
        ),
    ] {
        fs::write(root.join("a.py"), old)?;
        fs::write(root.join("b.py"), "")?;
        commit(root);
        fs::write(root.join("a.py"), "")?;
        fs::write(root.join("b.py"), new)?;
        let s = git::index(root, &Compare::branch())?;
        let links = moves(&s);
        let marked = ["a.py", "b.py"].map(|file| {
            let link = &links[file][0];
            let lines = link.here.clone();
            lines.filter(|&n| link.edited_at(n)).collect::<Vec<_>>()
        });
        assert_eq!(marked, edits);
    }

    // Within one change, code that traded places with other code did move.
    let calls = ["open", "load", "apply", "start", "register", "announce"]
        .map(|name| format!("{name}_server(port);\n"));
    fs::write(root.join("b.rs"), calls.concat())?;
    commit(root);
    let calls = calls.map(|line| format!("    {line}"));
    let new = format!(
        "if port {{\n{}{}}}\n",
        calls[3..].concat(),
        calls[..3].concat()
    );
    fs::write(root.join("b.rs"), new)?;
    let s = git::index(root, &Compare::branch())?;
    let links = &moves(&s)["b.rs"];
    let moved: Vec<_> = links
        .iter()
        .map(|l| (l.side, l.kind == crate::moves::Kind::InPlace))
        .collect();
    assert_eq!(moved, [(0, false), (0, true), (1, true), (1, false)]);
    Ok(())
}

// Moved lines recede while an edit among them keeps its diff color. Nothing
// else on the page may change or shift when the moves arrive after the diff.
#[test]
fn moved_code_is_calm_around_its_edits() -> Result<()> {
    use crate::{document::Mode, overlap::Overlaps, search::Hit, theme::*, view::View};
    use eframe::egui::{Color32, Context, RawInput, Rect, Shape, pos2, vec2};
    let dir = init();
    let root = dir.path();
    let header = "use crate::plan::PlanOptions;\n\n";
    let old = format!("{header}{}", routine("alpha"));
    let new = header.to_owned();
    fs::write(root.join("source.rs"), &old)?;
    commit(root);
    fs::write(root.join("source.rs"), &new)?;
    fs::write(
        root.join("destination.rs"),
        old.replace("log_alpha(value)", "log_alpha(value, now)"),
    )?;
    let snapshot = git::index(root, &Compare::branch())?;
    let found = crate::overlap::find(&snapshot, || false)?;
    let t = std::sync::Arc::new(Text::new(&old, &new, "rs"));
    for split in [false, true] {
        let draw = |found: &Overlaps| {
            let mut view = View {
                mode: Mode::Compare,
                split,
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
                    &Hit::file("source.rs"),
                    None,
                    Leads {
                        overlap: found.get("source.rs"),
                        names: true,
                    },
                    TextInput::Blocked,
                    &mut Default::default(),
                );
            });
            let mut colors = vec![];
            let mut text = vec![];
            for shape in &output.shapes {
                match &shape.shape {
                    Shape::Rect(r) if r.fill != Color32::TRANSPARENT => {
                        colors.push((r.rect, r.fill))
                    }
                    Shape::Text(s) => text.push((s.pos, s.galley.text().to_owned())),
                    _ => {}
                }
            }
            output.drop_without_applying_deltas();
            (colors, text)
        };
        let (mut colors, mut text) = draw(&found.overlaps);
        let labels: Vec<_> = text
            .extract_if(.., |(_, t)| t.starts_with("Moved "))
            .map(|(_, t)| t)
            .collect();
        assert_eq!(labels, ["Moved to destination.rs:3 · edited"]);
        let rows: Vec<_> = (colors.iter())
            .map(|(_, color)| *color)
            .filter(|color| [KNOWN, DIFF[0].line].contains(color))
            .collect();
        assert_eq!(rows, [KNOWN, KNOWN, KNOWN, DIFF[0].line, KNOWN, KNOWN]);
        for (_, color) in &mut colors {
            if *color == KNOWN {
                *color = DIFF[0].line;
            }
        }
        assert_eq!((colors, text), draw(&Overlaps::new()));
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
                NAMES,
                TextInput::Hover,
                &mut Default::default(),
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
fn text_that_find_lifts_comes_back_down_unless_the_reader_scrolled() {
    use crate::{document::Mode, search::Hit, view::HEIGHT, view::View};
    use eframe::egui::{Context, Pos2, RawInput, Rect, Vec2, vec2};
    let text = std::sync::Arc::new(Text::single(&"line\n".repeat(99), "txt", 1));
    let ctx = Context::default();
    let mut view = View {
        mode: Mode::Current,
        scroll: vec2(0., 30. * HEIGHT),
        ..Default::default()
    };
    let frame = |view: &mut View, height| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., height))),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            let (hit, input) = (Hit::file("a.txt"), TextInput::Hover);
            view.show(ui, &text, &hit, None, NAMES, input, &mut Default::default());
        })
        .drop_without_applying_deltas();
        view.scroll.y / HEIGHT
    };
    view.offset = Some(view.scroll);
    let (high, low) = (20. * HEIGHT, 18. * HEIGHT);
    assert_eq!(frame(&mut view, high), 30.);
    view.focus = Some(49);
    frame(&mut view, high);
    assert_eq!(frame(&mut view, low), 32.);
    assert_eq!(frame(&mut view, low), 32.);
    assert_eq!(frame(&mut view, high), 30.);
    // The same, a row at a time and with a scroll in between.
    frame(&mut view, high - HEIGHT);
    assert_eq!(frame(&mut view, low), 32.);
    assert_eq!(frame(&mut view, high - HEIGHT), 31.);
    assert_eq!(frame(&mut view, high), 30.);
    frame(&mut view, low);
    view.offset = Some(view.scroll + HEIGHT * Vec2::Y);
    frame(&mut view, low);
    assert_eq!(frame(&mut view, high), 33.);
}

#[test]
fn minimap_clicks_use_the_full_width_and_reflow_keeps_the_top_line() {
    use crate::{document::Mode, preferences::Preferences, search::Hit, view::View};
    use eframe::egui::{Context, Event, Modifiers, PointerButton, RawInput, Rect, pos2, vec2};
    let text = std::sync::Arc::new(Text::single(
        &format!("{}\n", "token ".repeat(35)).repeat(500),
        "txt",
        1,
    ));
    let ctx = Context::default();
    let mut view = View {
        mode: Mode::Current,
        ..Default::default()
    };
    let frame = |view: &mut View, wrap, events| {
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
                NAMES,
                TextInput::Hover,
                &mut Preferences {
                    wrap,
                    ..Default::default()
                },
            );
        })
        .drop_without_applying_deltas();
    };
    frame(&mut view, true, vec![]);
    // Well inside the overview, away from the narrow scrollbar at the edge.
    let pos = pos2(870., 220.);
    let press = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    frame(&mut view, true, vec![Event::PointerMoved(pos), press(true)]);
    frame(&mut view, true, vec![press(false)]);
    frame(&mut view, true, vec![]);
    let row = view.top();
    assert!((240..251).contains(&row), "landed on row {row}");
    frame(&mut view, false, vec![]);
    assert_eq!(view.top(), row);
    frame(&mut view, true, vec![]);
    assert_eq!(view.top(), row);
    view.offset = Some(vec2(0., 1e6));
    frame(&mut view, true, vec![]);
    assert_eq!(view.top(), text.unified.len() - 1);
    assert!(view.scroll.y > view.top() as f32 * crate::view::HEIGHT);
    frame(&mut view, false, vec![]);
    assert_eq!(view.top(), text.unified.len() - 1);
}

#[test]
fn a_note_above_the_text_covers_lines_and_moves_none() {
    use crate::{document::Mode, search::Hit, view::View};
    use eframe::egui::{Context, RawInput, Rect, pos2, vec2};
    let text = std::sync::Arc::new(Text::single(&"example\n".repeat(200), "txt", 1));
    let ctx = Context::default();
    let mut view = View {
        mode: Mode::Current,
        ..Default::default()
    };
    // Where the first line of the file is on screen.
    let frame = |view: &mut View, note: f32| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(940., 440.))),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            ui.add_space(note);
            view.show(
                ui,
                &text,
                &Hit::file("file.txt"),
                None,
                NAMES,
                TextInput::Hover,
                &mut Default::default(),
            );
        })
        .drop_without_applying_deltas();
        note - view.scroll.y
    };
    // The caret is on the last row in view, which must not scroll either.
    let height = crate::view::HEIGHT;
    for (scroll, focus) in [(0., None), (902., None), (902., Some(60))] {
        view.offset = Some(vec2(0., scroll));
        view.focus = focus;
        frame(&mut view, 0.);
        let start = frame(&mut view, 0.);
        assert_eq!(start, -scroll);
        assert!(focus.is_none_or(|row| (row + 1) as f32 * height + start == 440.));
        assert_eq!(frame(&mut view, 27.), start);
        assert_eq!(frame(&mut view, 27.), start);
        assert_eq!(frame(&mut view, 0.), start);
    }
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
                    NAMES,
                    TextInput::Hover,
                    &mut Default::default(),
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
        let tree = all.folder(root, folds, || false, |_| {}, |_| {});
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
    let tree = confined.folder(
        root,
        &folds,
        || false,
        |p| visited.push(p.to_owned()),
        |_| {},
    );
    assert_eq!(tree.files.len(), 1);
    assert_eq!(visited, [root.to_owned(), root.join("p,a!")]);

    // What is near the top is there before anything further down.
    fs::create_dir_all(root.join("ahead/of/it"))?;
    fs::write(root.join("ahead/of/it/needle"), "")?;
    fs::write(root.join("the needle"), "")?;
    let wide = Filter {
        query: "needle".into(),
        ..all.clone()
    };
    let mut steps: Vec<Vec<String>> = vec![];
    let found = wide.read(
        root,
        &folds,
        10,
        || false,
        |_| {},
        |items| {
            let names: Vec<_> = items.iter().map(|item| item.path.clone()).collect();
            if steps.last() != Some(&names) {
                steps.push(names);
            }
        },
    );
    let [near, far] = ["the needle", "ahead/of/it/needle"].map(ToOwned::to_owned);
    assert_eq!(steps, [vec![], vec![near.clone()], vec![near, far]]);
    assert_eq!(found.items.len(), 2);
    // And so it is listed, so that later matches don't move it.
    let tree = wide.arrange(found);
    let rows = tree.rows(&folds, true);
    let rows: Vec<_> = rows.iter().map(|row| &*row.path).collect();
    let deep = ["ahead", "ahead/of", "ahead/of/it", "ahead/of/it/needle"];
    assert_eq!(rows[0], "the needle");
    assert_eq!(rows[1..], deep);
    for (i, path) in tree.files.iter().enumerate() {
        assert_eq!(tree.position(path), Some(i));
    }
    // A folder found by its name stays folded, unless the filter is for what is
    // in it.
    for (query, count) in [("ahead", 1), ("./ahead/", 4)] {
        let filter = Filter {
            query: query.into(),
            ..all.clone()
        };
        let tree = filter.folder(root, &folds, || false, |_| {}, |_| {});
        assert_eq!(tree.rows(&folds, true).len(), count, "{query}");
    }
    fs::remove_dir_all(root.join("ahead"))?;
    fs::remove_file(root.join("the needle"))?;

    let paths = search::paths::disk_files(
        root,
        "ignored/.sample:2",
        &[],
        &Default::default(),
        |_| {},
        || false,
    )?;
    assert_eq!(paths[0].path, "ignored/.sample");
    assert!(paths[0].disk);
    let hits = disk_grep(root, "DISKONLY", &Default::default(), &Default::default())?;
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
fn overflowing_search_keeps_later_files_and_puts_code_first() -> Result<()> {
    let dir = init();
    let root = dir.path();
    let options = Default::default();
    let query = "line_match";
    for n in (0..30).rev() {
        fs::write(root.join(format!("{n:02}")), "line_match\n".repeat(10))?;
    }
    let hits = disk_grep(root, query, &options, &Default::default())?;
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
        disk_grep(root, query, &options, &Default::default())?,
        grep(&s, query, false, &options)?,
    ] {
        assert_eq!(hits.len(), 32);
        assert_eq!((hits[0].path.as_str(), hits[0].line), ("z.rs", Some(1)));
        assert!(
            hits[1..31]
                .iter()
                .all(|h| h.lines == 10 && h.line == Some(0))
        );
        assert_eq!(hits[31].lines, search::LIMIT + 1);
    }
    Ok(())
}

// macOS refuses to create names that are not valid UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn disk_and_git_names_do_not_collide_with_escapes_or_replacement_characters() -> Result<()> {
    use crate::{files, pages::Source, tree::Expansion};
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let temp = tempfile::tempdir()?;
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
    let tree = Filter::default().folder(root, &folds, || false, |_| {}, |_| {});
    assert!(tree.warning.is_none());
    let rows = tree.rows(&folds, true);
    assert_eq!(rows.len(), 4);
    let lookup = |scope: &Files, name: &str| {
        search::paths::lookup(
            scope,
            name,
            false,
            &[],
            &Default::default(),
            |_| {},
            || false,
        )
    };
    let folder = Files::Folder(root.into());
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
    let snapshot = Files::Comparison(s.clone());
    for (name, data) in names {
        let options = Default::default();
        let disk = disk_grep(root, data, &options, &Default::default())?;
        let git = grep(&s, data, false, &options)?;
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
            git::contents(root, s.revision(false).unwrap(), path)?,
            data.as_bytes()
        );
    }
    Ok(())
}

// List "path:line member role" for each use of the marked name.
fn uses(files: &[(&str, &str)], path: &str, word: &str) -> Result<Vec<String>> {
    Ok(all_uses(files, path, word)?.0)
}

type Owner = Option<(String, usize)>;

fn all_uses(files: &[(&str, &str)], path: &str, word: &str) -> Result<(Vec<String>, Owner)> {
    let dir = init();
    let root = dir.path();
    for (path, text) in files {
        fs::create_dir_all(root.join(path).parent().unwrap())?;
        fs::write(root.join(path), text)?;
    }
    let text = fs::read_to_string(root.join(path))?;
    let (line, column) = text
        .lines()
        .enumerate()
        .find_map(|(i, l)| Some((i, l.find(word)?)))
        .unwrap();
    let pos = lsp::Position {
        language: crate::language::Language::detect(path, ""),
        path: path.into(),
        line,
        column,
        word: word.into(),
        base: false,
        prose: false,
    };
    let files = Files::Folder(root.into());
    let mut client = lsp::Session::new(std::sync::Arc::new(|_, _| {}));
    let uses = client.uses(&files, &pos, || false)?;
    let items = uses
        .items
        .iter()
        .map(|u| {
            let member = match u.member {
                Some(m) => uses.members[m].name.as_str(),
                None => "",
            };
            let part = if u.part { " part" } else { "" };
            format!(
                "{}:{} {member} {:?}{part}",
                u.hit.path,
                u.hit.line.unwrap() + 1,
                u.role.unwrap()
            )
        })
        .collect();
    Ok((items, uses.owner))
}

#[test]
#[ignore = "uses locally installed rust-analyzer"]
fn rust_uses_of_a_type() -> Result<()> {
    let found = uses(
        &[
            (
                "Cargo.toml",
                "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
            ),
            (
                "src/lib.rs",
                "mod go;
pub struct Point { pub x: i32, pub tags: Vec<i32> }
impl Point {
    pub fn new(x: i32) -> Self { Self { x, tags: vec![] } }
}
",
            ),
            (
                "src/go.rs",
                "use crate::Point;
pub fn go() -> usize {
    let mut p = Point::new(1);
    p.x = 3;
    p.tags.push(1);
    p.tags.len()
}
",
            ),
        ],
        "src/lib.rs",
        "Point",
    )?;
    assert_eq!(
        found,
        [
            "src/go.rs:1  Import",
            "src/go.rs:3  Mention",
            "src/go.rs:4 x Write",
            "src/go.rs:5 tags Write",
            "src/go.rs:6 tags Read",
            "src/lib.rs:3  Mention",
            "src/lib.rs:4  Mention",
            "src/lib.rs:4  Construct",
            "src/lib.rs:4 x Construct part",
            "src/lib.rs:4 tags Construct part",
        ]
    );
    let shape = [
        (
            "Cargo.toml",
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
        ),
        (
            "src/lib.rs",
            "pub enum Shape { Dot, Line { to: u8 } }
pub fn go(s: &Shape) -> u8 { match s { Shape::Dot => 0, Shape::Line { to } => *to } }
",
        ),
    ];
    let whole = all_uses(&shape, "src/lib.rs", "Shape")?;
    let variant = all_uses(&shape, "src/lib.rs", "Line")?;
    assert_eq!(whole.1, None);
    assert_eq!(variant.1, Some(("Shape".into(), 1)));
    assert_eq!(whole.0, variant.0);
    Ok(())
}

#[test]
#[ignore = "uses locally installed typescript language server"]
fn typescript_uses_of_a_type() -> Result<()> {
    let found = uses(
        &[
            ("tsconfig.json", "{}"),
            (
                "point.ts",
                "export type Point = { x: number; tags: string[] };\n",
            ),
            (
                "go.ts",
                "import type { Point } from './point';
export function make(x: number): Point {
  return { x, tags: [] };
}
const p = make(1);
p.x = 3;
p.tags.push('a');
",
            ),
            ("go.test.ts", "import { make } from './go';\nmake(1).x;\n"),
        ],
        "point.ts",
        "Point",
    )?;
    let found: Vec<_> = found.iter().filter(|u| !u.ends_with("Import")).collect();
    assert_eq!(
        found,
        [
            "go.ts:2  Mention",
            "go.ts:3  Construct",
            "go.ts:3 x Construct part",
            "go.ts:3 tags Construct part",
            "go.ts:6 x Write",
            "go.ts:7 tags Write",
            "go.test.ts:2 x Read",
        ]
    );
    // From a use of the field, the list is the same as from the type.
    let files = [
        ("tsconfig.json", "{}"),
        ("a.ts", "export type P = { x: number; y: number };\n"),
        (
            "b.ts",
            "import type { P } from './a';\nexport const f = (p: P) => p.x + p.y;\n",
        ),
    ];
    let field = all_uses(&files, "b.ts", "x +")?;
    assert_eq!(field.1, Some(("P".into(), 0)));
    assert_eq!(field.0, all_uses(&files, "a.ts", "P")?.0);
    // A field belongs to the type a value has where it is used. Fields that
    // share a name stay apart, even when one type satisfies the other.
    let text = "export type A = { x: number; y: 1 };
export type B = { x: number };
export const b = (v: B) => v.x;
export const a = (v: A) => b(v) + v.x;
export const both = (v: A | B) => [v.x];
";
    let x = |word| -> Result<_> {
        let (mut found, owner) =
            all_uses(&[("tsconfig.json", "{}"), ("p.ts", text)], "p.ts", word)?;
        found.retain(|u| u.contains("Read"));
        Ok((found.join(", "), owner))
    };
    let of = |name: &str| Some((name.to_owned(), 0));
    assert_eq!(
        x("x: number; y")?,
        ("p.ts:4 x Read, p.ts:5 x Read".into(), of("A"))
    );
    assert_eq!(
        x("x]")?,
        ("p.ts:3  Read, p.ts:4  Read, p.ts:5  Read".into(), None)
    );
    assert_eq!(
        x("x: number };")?,
        ("p.ts:3 x Read, p.ts:5 x Read".into(), of("B"))
    );
    let text = "interface Speaks { speak(): void }
class Dog implements Speaks { speak() {} }
class Puppy extends Dog { override speak() {} }
const talk = (s: Speaks) => s.speak();
talk({ speak: () => {} });
";
    let speak = |word| uses(&[("tsconfig.json", "{}"), ("s.ts", text)], "s.ts", word);
    assert_eq!(
        speak("speak(): void")?,
        [
            "s.ts:2  Implement",
            "s.ts:3  Implement",
            "s.ts:4  Call",
            "s.ts:5  Implement"
        ]
    );
    let text = "over('a');
function over(a: string): void;
function over(a: number): void;
function over(a: any) {}
";
    let over = uses(&[("tsconfig.json", "{}"), ("o.ts", text)], "o.ts", "over")?;
    assert_eq!(over, ["o.ts:1  Call"]);
    Ok(())
}

#[test]
fn a_search_means_the_same_in_git_and_on_disk() -> Result<()> {
    use search::Kind;
    let dir = init();
    let root = dir.path();
    fs::write(
        root.join("a.txt"),
        "\u{feff}splat(12) É\r\nÉcole x\nfoo bar\nfoo\n",
    )?;
    commit(root);
    let s = git::index(root, &Compare::snapshot("HEAD".into()))?;
    for (query, kind, lines) in [
        (r"^splat\(\d+\) .$", Kind::Regex, vec![0]),
        (r"\wcole\b", Kind::Regex, vec![1]),
        (r"foo(?: ba+r)?$", Kind::Regex, vec![2, 3]),
        (r"splat|bar", Kind::Regex, vec![0, 2]),
        ("école", Kind::Regex, vec![1]),
        ("é", Kind::Literal, vec![0, 1]),
    ] {
        let options = search::Options {
            kind,
            ..Default::default()
        };
        let git = grep(&s, query, false, &options)?;
        let mut disk = disk_grep(root, query, &options, &Default::default())?;
        disk.retain(|h| h.path == "a.txt");
        let found: Vec<_> = git.iter().map(|h| h.line.unwrap()).collect();
        assert_eq!(found, lines, "{query}");
        assert!(
            git.iter()
                .zip(&disk)
                .all(|(a, b)| (a.column, &a.mark) == (b.column, &b.mark))
        );
        assert_eq!(git.len(), disk.len());
    }
    // Without the files, no match would say too much.
    let s = git::index(root, &Compare::branch())?;
    fs::remove_dir_all(root)?;
    assert!(grep(&s, "foo", false, &Default::default()).is_err());
    Ok(())
}

#[test]
fn the_sidebar_filter_and_the_project_order_searches() -> Result<()> {
    use search::{
        Area, Options,
        paths::{DiskPaths, disk_files, files},
    };
    let t = sample();
    let root = t.path();
    fs::write(root.join(".gitignore"), "ignored/\nlib/\n")?;
    fs::create_dir_all(root.join("lib/deep"))?;
    fs::create_dir(root.join("tests"))?;
    for path in ["lib/deep/lib.rs", "lib/new.rs", "tests/lib.rs"] {
        fs::write(root.join(path), "fn main() {}\nmove me\n")?;
    }
    let s = git::index(root, &Compare::branch())?;
    let own = grep(&s, "fn main", false, &Options::default())?;
    let own: Vec<_> = own.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(own, ["src/lib.rs", "tests/lib.rs"]);
    let known = DiskPaths {
        comparison: Some(s.clone()),
        ..Default::default()
    };
    // A folder without a comparison asks Git for the same order.
    for disk in [known, DiskPaths::default()] {
        let hits = |paths: &str| -> Result<Vec<_>> {
            let options = Options {
                paths: paths.into(),
                ..Default::default()
            };
            let hits = disk_grep(root, "fn main", &options, &disk)?;
            Ok(hits.into_iter().map(|h| (h.path, h.ignored)).collect())
        };
        let own = ["src/lib.rs", "tests/lib.rs"].map(|p| (p.to_owned(), false));
        let rest = ["lib/deep/lib.rs", "lib/new.rs"].map(|p| (p.to_owned(), true));
        assert_eq!(hits("")?, [&own[..], &rest].concat());
        assert_eq!(hits("rs !tests !deep")?, [own[0].clone(), rest[1].clone()]);
        assert_eq!(hits("./lib/deep/")?, rest[..1]);

        let recent = ["tests/lib.rs".to_owned()];
        let found = disk_files(root, "lib.rs", &recent, &disk, |_| {}, || false)?;
        let order: Vec<_> = found.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(
            order[..3],
            ["tests/lib.rs", "src/lib.rs", rest[0].0.as_str()]
        );
        assert_eq!(found[0].preview, "Recent");
    }
    let recent = ["src/same.rs".to_owned(), "src/lib.rs".to_owned()];
    assert_eq!(
        files(&s, "s", true, &recent, || false)[0].path,
        "src/same.rs"
    );

    // The sidebar lists a rename under both names and so does the search.
    for area in [Area::All, Area::ChangedFiles] {
        for (paths, count) in [("former", 1), ("moved", 1), ("src/", 0)] {
            let options = Options {
                paths: paths.into(),
                area,
                ..Default::default()
            };
            for base in [false, true] {
                let hits = grep(&s, "move me", base, &options)?;
                assert_eq!(hits.len(), count, "{paths} {base}");
            }
        }
    }
    Ok(())
}

#[test]
fn a_removed_line_leads_to_the_next_line_of_the_new_version() {
    let t = Text::new("one\ntwo\nthree\nlast\n", "one\n2\nthree\n", "txt");
    let mut view = crate::view::View::default();
    let row = |line| t.unified.iter().position(|r| r.a == Some(line)).unwrap();
    for (line, at) in [(1, (1, 0)), (3, (2, 0))] {
        view.focus = Some(row(line));
        assert_eq!(view.line_on(&t, 0), Some((line, 0)));
        assert_eq!(view.line_on(&t, 1), Some(at));
    }
}

#[test]
fn the_reader_is_at_a_caret_in_view_or_else_at_the_top_of_the_window() {
    use crate::{selection::Selection, view::HEIGHT, wrap::Flow};
    use eframe::egui::vec2;
    let t = Text::new("", &"line\n".repeat(60), "txt");
    let (flow, scroll) = (Flow::default(), vec2(0., 20.5 * HEIGHT));
    for (caret, line) in [(None, 20), (Some(25), 25), (Some(5), 20)] {
        let at = caret.and_then(|row| flow.caret_anchor(scroll, 10. * HEIGHT, row, 1, 0));
        let view = crate::view::View {
            anchor: flow.anchor(scroll),
            reading: at.unwrap_or_else(|| flow.center_anchor(scroll, 10. * HEIGHT, &t.unified)),
            selection: caret.map(|row| Selection::caret(0, None, (row, 0))),
            focus: caret,
            ..Default::default()
        };
        assert_eq!(view.here(&t), Some((1, line)));
    }
}

#[test]
fn two_folders_can_be_searched_and_patched_like_revisions() -> Result<()> {
    use search::{Area, Options};
    let dir = tempfile::tempdir()?;
    let [old, new] = ["old", "new"].map(|name| dir.path().join(name));
    for (root, line, only) in [(&old, "one", "gone"), (&new, "two", "added")] {
        fs::create_dir_all(root.join("src"))?;
        fs::write(root.join("src/a b.rs"), format!("item kept\nitem {line}\n"))?;
        fs::write(root.join("same"), "item\n")?;
        fs::write(root.join(only), format!("item in {only}\n"))?;
    }
    let (location, _) = crate::open::pair(
        &crate::open::Name::from(old.clone()),
        &crate::open::Name::from(new.clone()),
    )?;
    let mut scanner = crate::pair::Scanner::new(location.pair().unwrap().clone());
    let s = scanner.scan(&mut crate::watch::Changes::All, &|| false)?;
    let s = s.unwrap();
    let find = |base, area| -> Result<Vec<_>> {
        let options = Options {
            area,
            ..Options::default()
        };
        let hits = grep(&s, "item", base, &options)?;
        assert!(hits.iter().all(|hit| hit.base == base && !hit.disk));
        Ok(hits
            .into_iter()
            .map(|hit| format!("{}:{}", hit.path, hit.line.unwrap() + 1))
            .collect())
    };
    assert_eq!(
        find(true, Area::All)?,
        ["src/a b.rs:1", "src/a b.rs:2", "gone:1", "same:1"]
    );
    assert_eq!(find(true, Area::ChangedLines)?, ["src/a b.rs:2", "gone:1"]);
    assert_eq!(
        find(false, Area::ChangedFiles)?,
        ["src/a b.rs:1", "src/a b.rs:2", "added:1"]
    );

    // The patch names files as they are in either folder.
    let mut patch = Vec::new();
    for path in s.changes.keys() {
        git::patch::write(&s, path, None, &mut patch, || false)?;
    }
    run(&old, &["init"]);
    fs::write(dir.path().join("patch"), &patch)?;
    // Git for Windows would also change the line endings.
    run(&old, &["-c", "core.autocrlf=false", "apply", "../patch"]);
    assert_eq!(
        fs::read(old.join("src/a b.rs"))?,
        fs::read(new.join("src/a b.rs"))?
    );
    assert!(old.join("added").exists() && !old.join("gone").exists());

    for file in [new.join("same"), crate::pair::ABSENT.into()] {
        assert!(crate::open::pair(&file.into(), &new.clone().into()).is_err());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_link_stands_for_its_file_unless_the_link_itself_changed() -> Result<()> {
    use crate::{
        files::Files,
        links::{Candidates, Origin, Target},
        pages::Source,
    };
    use std::os::unix::fs::symlink;
    let dir = init();
    let root = &dir.path().canonicalize()?;
    fs::create_dir_all(root.join("packages/core"))?;
    fs::write(root.join("packages/core/index.ts"), "export {}\n")?;
    fs::write(root.join("AGENTS.md"), "rules\n")?;
    fs::write(root.join("README.md"), "about\n")?;
    symlink("AGENTS.md", root.join("CLAUDE.md"))?;
    symlink("AGENTS.md", root.join("moved.md"))?;
    symlink("packages/core", root.join("core"))?;
    commit(root);
    fs::remove_file(root.join("moved.md"))?;
    symlink("README.md", root.join("moved.md"))?;

    let s = git::index(root, &crate::git::Local::All.comparison())?;
    let read = |path: &str| -> Result<String> {
        let mut source = Source::version(&s, false, path, || false)?;
        Ok(String::from_utf8(source.all()?)?)
    };
    assert_eq!(read("CLAUDE.md")?, "rules\n");
    assert_eq!(read("moved.md")?, "README.md");
    assert_eq!(read("core")?, "packages/core");
    assert_eq!(Source::follow(root, "moved.md")?.all()?, b"about\n");
    let committed = |path| git::link(root, "HEAD", path);
    assert_eq!(committed("moved.md").as_deref(), Some("AGENTS.md"));
    assert_eq!(committed("AGENTS.md"), None);

    // Paths through a link lead to the same place as those without.
    let old = git::index(root, &Compare::snapshot("HEAD".into()))?;
    for files in [
        Files::Folder(root.clone()),
        Files::Comparison(s.clone()),
        Files::Comparison(old),
    ] {
        let live = files.live();
        let folders = vec![root.clone()];
        let origin = Origin { files, folders };
        let find = |path| {
            let link = Candidates::path(path).resolve(&origin, || false);
            match link.unwrap().target {
                Target::File(hit) if !hit.external => hit.path,
                Target::Folder(path) => path.strip_prefix(root).unwrap().display().to_string(),
                target => panic!("{target:?}"),
            }
        };
        assert_eq!(find("core/index.ts"), "packages/core/index.ts");
        assert_eq!(find("packages/core"), "packages/core");
        // An old revision doesn't say where its links lead until one is open.
        assert_eq!(find("core"), if live { "packages/core" } else { "core" });
    }

    let all = Filter {
        all: true,
        ..Default::default()
    };
    let folds = Default::default();
    let rows = all
        .folder(root, &folds, || false, |_| {}, |_| {})
        .rows(&folds, true);
    let links: Vec<_> = rows
        .iter()
        .filter_map(|r| Some((&*r.path, r.folder, &**r.link.as_ref()?)))
        .collect();
    assert_eq!(
        links,
        [
            ("core", true, "packages/core"),
            ("CLAUDE.md", false, "AGENTS.md"),
            ("moved.md", false, "README.md"),
        ]
    );
    Ok(())
}

#[test]
fn text_results_know_the_function_around_them() -> Result<()> {
    let dir = init();
    let root = dir.path();
    fs::write(root.join("a.rs"), "fn old() {\n    find();\n}\n")?;
    fs::write(root.join("b.txt"), "find\n")?;
    commit(root);
    fs::write(root.join("a.rs"), "// 1\nfn new() {\n    find();\n}\n")?;
    let s = git::index(root, &git::Local::All.comparison())?;
    let names = |files: Files, base| -> Result<Vec<String>> {
        let disk = Default::default();
        let mut hits = search::content(
            &files,
            "find",
            base,
            &Default::default(),
            &disk,
            |_| {},
            || false,
        )?;
        // A fuzzy search puts the best matches first, whatever their file.
        hits.reverse();
        Ok(search::around(&files, &hits, || false))
    };
    assert_eq!(names(Files::Comparison(s.clone()), true)?, ["", "old"]);
    assert_eq!(names(Files::Comparison(s), false)?, ["", "new"]);
    assert_eq!(names(Files::Folder(root.into()), false)?, ["", "new"]);
    Ok(())
}
