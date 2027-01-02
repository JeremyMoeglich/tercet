//! What another computer can ask for, and the answers. Both ends run the same
//! version, so most of this is what the window works with anyway.
//!
//! Each request has a number of its own choice. Any answers to it carry that
//! number, and exactly one of them, the last, isn't open. A request that is
//! cancelled gets its last answer right away. Paths in a place go by the names
//! that `files::display` gives them, and lines and columns count from zero.
use super::paths;
use crate::{
    app::Places,
    checkout,
    claim::Position,
    document, find,
    git::{self, Change, Compare, Counts},
    history::{self, Commit},
    jobs::Issue,
    language::Language,
    links,
    location::Location,
    lsp,
    overlap::Overlap,
    pages::archive,
    remote,
    repeats::Repeats,
    revisions::{self, Pick},
    search::{self, Hit, Origin},
    symbols::Symbol,
    tree, usage,
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::PathBuf,
    sync::Arc,
};

/// Raise this with any change to what is sent.
pub const PROTOCOL: u32 = 7;

// A connection can be slow or cost money. These hold whatever is asked for.
/// How large a file may be to be sent without a `Download`.
pub const WHOLE: usize = 1 << 20;
/// How much of anything longer goes into one message.
pub const PART: usize = 256 << 10;
/// How many rows of a list go into one message.
pub const ROWS: usize = 1000;
/// How much of a list in several parts is under way at once. Whatever else is
/// asked for waits behind it.
pub const AHEAD: usize = if cfg!(test) { 16 << 10 } else { 64 << 10 };
/// Of how many files a scan names each one. In a larger project, the folders
/// of a version are looked into one by one.
pub const NAMED: usize = if cfg!(test) { 2000 } else { 10_000 };
/// How many files and folders are listed in the folders that are unfolded. A
/// filter lists up to `ROWS`, because its first letters match nearly everything.
pub const LISTED: usize = 50_000;

/// Follows `START` before anything else.
#[derive(Serialize, Deserialize, Debug)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    /// Such as `linux`, which tells how paths are written there.
    pub system: String,
    pub home: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
pub struct Call {
    pub id: u64,
    /// An `Ask`. One that this version doesn't know only fails by itself.
    pub ask: Box<RawValue>,
}

#[derive(Serialize, Deserialize)]
pub struct Reply {
    /// Zero for what nobody asked for.
    pub id: u64,
    /// Whether more answers follow or can be asked for.
    pub open: bool,
    /// The parts after this one wait for a `Go`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaited: bool,
    pub say: Say,
}

/// Which files a request is about.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub enum Scope {
    /// Those of a comparison, as one of its last scans found them.
    Scan { follow: u64, scan: u64 },
    /// Those in a folder, as they are on disk now.
    Folder(PathBuf),
}

/// One version of one file.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Named {
    pub scope: Scope,
    pub path: String,
    /// The older version in a comparison.
    #[serde(default)]
    pub base: bool,
    /// The way to a file inside an archive.
    #[serde(default)]
    pub members: Vec<String>,
}

/// Where names on disk are looked up while a picker is open. A new number
/// starts over, so that new files are found.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Picker {
    pub id: u64,
    /// The comparison that tells which files belong to the project.
    pub over: Option<Scope>,
}

#[derive(Serialize, Deserialize)]
pub enum Ask {
    /// Stop the request with this number.
    Cancel,
    /// Another part of the answer to this request has arrived.
    Go,
    /// Nothing. The answer tells how long the way takes.
    Ping,
    /// Go on with an answer that stayed open: rows of a list or bytes of a
    /// download.
    More {
        of: u64,
        from: u64,
        count: usize,
    },

    // Choosing a place
    /// What would follow `tercet` on the command line there.
    Open {
        args: Vec<String>,
    },
    /// The project that a single file belongs to.
    Around {
        file: PathBuf,
        line: Option<usize>,
        column: usize,
    },
    Recent,
    /// The worktrees and branches of a repository.
    Worktrees {
        root: PathBuf,
    },
    /// What the projects and branches of these worktrees are called.
    Projects {
        roots: BTreeSet<PathBuf>,
    },
    /// What could come next in a path.
    List {
        folder: PathBuf,
        limit: usize,
    },

    // Keeping up with it
    /// Compare, and again after each change until this is cancelled.
    Follow {
        location: Location,
        /// Take over the review marks of this place. A window that has it open
        /// there gives it up.
        marks: bool,
    },
    /// The files in the unfolded folders, or in all of them for a query. On
    /// disk, this then tells when any of these folders changes until it is
    /// cancelled.
    Tree {
        scope: Scope,
        query: String,
        folds: tree::Expansion,
    },
    /// Tell when something in these folders changes until this is cancelled.
    Observe {
        root: PathBuf,
        folders: BTreeSet<String>,
    },
    /// Mark files as reviewed the way they are in this scan.
    Mark {
        follow: u64,
        scan: u64,
        #[serde(with = "paths::list")]
        paths: Vec<String>,
        on: bool,
        /// Which version of the open file was on screen.
        read: Option<(String, u64)>,
    },

    // Reading and writing files
    /// A file, unless it is larger than this or than `WHOLE`.
    Read {
        file: Named,
        limit: usize,
        /// The version that needn't be sent again.
        known: Option<u64>,
    },
    /// A file of any size, which `More` then gets in parts. Only for a reader
    /// who asked for it and knows the size.
    Download {
        file: Named,
    },
    /// What is in an archive, in both versions if it changed.
    Archive {
        scope: Scope,
        path: String,
        members: Vec<String>,
        limit: usize,
    },
    /// The decoded lines of a file that is too long to send. Stays open.
    Text {
        file: Named,
        /// One of `format::ENCODINGS`.
        encoding: usize,
        count: usize,
    },
    /// Go on from what the last lines said is next, or from the start of a line.
    Lines {
        of: u64,
        from: (usize, usize),
        count: usize,
    },
    /// Every match in a text is counted, and those from this line on are listed.
    Find {
        of: u64,
        pattern: find::Pattern,
        from: usize,
        limit: usize,
    },
    /// Which lines changed, for a file that is too long to compare elsewhere.
    Edits {
        scope: Scope,
        path: String,
        limit: usize,
    },
    /// A changed file or one hunk of it as a patch, if that isn't too large.
    Patch {
        scope: Scope,
        path: String,
        hunk: Option<(usize, usize)>,
    },
    /// Whether Git commits this file with other line endings than it has on disk.
    Converts {
        root: PathBuf,
        path: String,
    },
    /// Replace these bytes of the text by what comes with the message, unless
    /// the file is no longer this version.
    Save {
        root: PathBuf,
        path: String,
        version: u64,
        range: Range<usize>,
    },

    // Searching
    /// Files by their name, and what is declared under it.
    Names {
        scope: Scope,
        query: String,
        /// Deleted files and the older names count as well.
        changes: bool,
        recent: Vec<String>,
        picker: Picker,
        limit: usize,
    },
    Search {
        scope: Scope,
        query: String,
        base: bool,
        options: search::Options,
        picker: Picker,
        limit: usize,
    },
    /// Where these places are after a change. A place comes with the number of
    /// lines below it that belong to it.
    Again {
        scope: Scope,
        places: Vec<(Hit, usize)>,
    },
    /// The file or folder that a path in some text leads to.
    Link {
        scope: Scope,
        folders: Vec<PathBuf>,
        candidates: links::Candidates,
    },

    /// How much code of a project may do over there, after changing it.
    Levels {
        project: PathBuf,
        change: Option<crate::levels::Change>,
    },

    // Asking a language server
    /// Get one ready for a file that was just opened.
    Prepare {
        scope: Scope,
        path: String,
        language: Language,
    },
    Hover {
        scope: Scope,
        at: lsp::Position,
    },
    Definition {
        scope: Scope,
        at: lsp::Position,
        limit: usize,
    },
    References {
        scope: Scope,
        at: lsp::Position,
        limit: usize,
    },
    Outline {
        scope: Scope,
        path: String,
        language: Language,
        base: bool,
    },

    // Looking back
    Log {
        scope: Scope,
        request: history::Request,
        /// How many commits.
        limit: usize,
        /// First fetch more of a hosted review.
        deepen: bool,
    },
    /// The commits that added or removed some text.
    Mentions {
        scope: Scope,
        request: history::Request,
        text: String,
    },
    /// The files that a commit changed, and how much.
    Commit {
        root: PathBuf,
        base: String,
        id: String,
    },
    Subjects {
        root: PathBuf,
        ids: Vec<String>,
    },
    /// What can be compared.
    Revisions {
        root: PathBuf,
        compare: Compare,
        pick: Pick,
    },
    /// Whether these can be, by their full names.
    Check {
        root: PathBuf,
        compare: Compare,
        pick: Pick,
    },

    // Checking out
    Remotes {
        root: PathBuf,
    },
    /// Find out where this can be checked out. Nothing changes yet.
    Checkout {
        repo: PathBuf,
        goal: checkout::Goal,
        update: Option<remote::Resolved>,
    },
    /// Do it there.
    Apply {
        of: u64,
        destination: checkout::Destination,
    },
}

#[derive(Serialize, Deserialize)]
pub enum Say {
    Done,
    Cancelled,
    /// What went wrong. If the answer is open, the rest goes on without it.
    Failed(String),

    Place(Box<Place>),
    Recent(Places),
    Worktrees(git::Checkouts),
    /// What is changed in one of them.
    Summary {
        root: PathBuf,
        text: String,
    },
    Projects(git::ProjectBranches),
    List(Part<Item>),
    Tree(Listed),
    /// Those of these files that Git ignores, or some of them.
    Ignored {
        #[serde(with = "paths::list")]
        paths: Vec<String>,
        more: bool,
    },

    Scan(Box<Scan>),
    /// More of what is different in the scan before this.
    Changes(#[serde(with = "paths::map")] BTreeMap<String, Option<Change>>),
    /// Follows its scan.
    Compared {
        scan: u64,
        found: Result<Compared, String>,
    },
    /// The scan is over, with what went wrong.
    Settled(Option<(Issue, String)>),
    /// A hosted review is as it was.
    Current,
    /// What the hosted review stands for now.
    Tip(Result<remote::Resolved, String>),
    /// A worktree there that belongs to the same project.
    Clone(Option<PathBuf>),
    /// Whether the checked-out review is still checked out.
    Matches(bool),
    /// The branch that the worktree split from, and where.
    Fork(Option<(String, String)>),
    Marks(Marked),
    /// The place is open on another display now, which has its marks.
    Moved,
    /// Full paths, with whether something appeared or went away. None if
    /// anything may have changed. The first time this is empty. Whatever is read
    /// from then on won't change unnoticed.
    Changed(Option<BTreeMap<String, bool>>),

    /// There is no such file.
    Missing,
    File(File),
    Bytes {
        from: u64,
        /// Once all of it has been read.
        size: Option<u64>,
    },
    Archive {
        kind: archive::Kind,
        rows: Part<archive::Row>,
    },
    Lines(Lines),
    /// By line, column and length.
    Found {
        total: usize,
        places: Vec<(usize, usize, usize)>,
    },
    /// The lines of the older and the newer version.
    Edits(Part<[Range<usize>; 2]>),
    Patch,
    Converts(bool),
    Saved {
        version: u64,
    },
    /// Nothing was saved. This is what the file says instead.
    Differs {
        version: u64,
    },

    Hits {
        origin: Origin,
        hits: Part<Hit>,
        /// Whether the search is over.
        complete: bool,
    },
    /// What a search left out.
    Missed(search::Missed),
    /// The function or type around each hit that was sent.
    Within(Vec<String>),
    /// What is declared under the name of a file search.
    Definitions(Vec<Hit>),
    Again(Vec<Option<(Hit, bool)>>),
    Link(Option<links::Link>),

    /// What a language server is busy with, until that is None.
    Progress {
        server: String,
        status: Option<String>,
    },
    /// As the server has it, for the window to style.
    Hover(serde_json::Value),
    Levels(crate::levels::State),
    Uses {
        /// Only the first time.
        about: Option<About>,
        uses: Part<lsp::Use>,
    },
    /// Without a server the symbols come from the text, which the other end has.
    Outline(Option<Vec<Symbol>>),

    Log {
        page: history::Page,
        /// The commits that are completely reviewed.
        reviewed: BTreeSet<String>,
    },
    Commits {
        rows: Vec<Commit>,
        reviewed: BTreeSet<String>,
    },
    /// Without counts for a file that has no lines. In parts, until it is done.
    Commit(#[serde(with = "paths::map")] BTreeMap<String, (Change, Option<Counts>)>),
    Subjects(Vec<(String, String)>),
    Revisions(Box<revisions::History>),
    Choice(revisions::Choice),

    Remotes(Vec<(String, remote::Link)>),
    Checkout(Box<Checkout>),
}

/// Splits a list into parts for one message each. There is always one.
pub fn parts<C>(list: C) -> impl Iterator<Item = C>
where
    C: IntoIterator + Default + Extend<C::Item>,
{
    let mut rest = list.into_iter().peekable();
    let mut first = true;
    std::iter::from_fn(move || {
        (std::mem::take(&mut first) || rest.peek().is_some()).then(|| {
            let mut part = C::default();
            part.extend(rest.by_ref().take(ROWS));
            part
        })
    })
}

/// Some rows of a list.
#[derive(Serialize, Deserialize, Debug)]
pub struct Part<T> {
    pub from: usize,
    pub total: usize,
    pub rows: Vec<T>,
}

#[derive(Serialize, Deserialize)]
pub struct Place {
    /// An empty folder stands for none in particular.
    pub location: Location,
    /// Whether a comparison was named, or this is the last one.
    pub chosen: bool,
    pub file: Option<Position>,
    /// What a link to a hosted file points at.
    pub source: Option<remote::Source>,
    /// A project whose reviews and branches to choose from.
    pub project: Option<remote::Link>,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    /// Also for a link to one.
    pub folder: bool,
}

/// A part of what is in some folders, in the order it was found.
#[derive(Default, Serialize, Deserialize)]
pub struct Listed {
    /// A folder and a link to one end with a slash.
    #[serde(with = "paths::list")]
    pub paths: Vec<String>,
    /// Where the symbolic links among these lead.
    pub links: BTreeMap<usize, Arc<str>>,
    pub warning: Option<String>,
    pub more: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Names(#[serde(with = "paths::list")] pub Vec<String>);

/// Which files became reviewed or no longer are. At first, none is.
#[derive(Default, Serialize, Deserialize)]
pub struct Marked {
    #[serde(with = "paths::map")]
    pub active: BTreeMap<String, bool>,
    /// The same for those that changed since they were marked.
    #[serde(with = "paths::map")]
    pub revised: BTreeMap<String, bool>,
    /// Whether another part belongs to this.
    pub more: bool,
}

/// What is new in a snapshot.
#[derive(Serialize, Deserialize)]
pub struct Scan {
    pub scan: u64,
    pub root: PathBuf,
    pub left: git::Left,
    pub right: Option<String>,
    pub head: Option<String>,
    pub branch: String,
    pub operation: String,
    pub automatic: Option<git::Automatic>,
    pub commit: Option<Commit>,
    /// The project of a hosted review.
    pub project: Option<remote::Project>,
    #[serde(with = "paths::list")]
    pub partial: BTreeSet<String>,
    /// How many there are.
    pub files: usize,
    /// All of them, if they are others than before and at most `NAMED`.
    pub names: Option<Names>,
    /// What is different from the scan before. None is no longer changed.
    #[serde(with = "paths::map")]
    pub changes: BTreeMap<String, Option<Change>>,
    /// How many more of these follow.
    pub coming: usize,
    pub statuses: BTreeMap<char, usize>,
    pub deferred: usize,
    pub bulk: bool,
    pub exact: bool,
    pub since: history::Since,
    /// What was written to since the scan before. None if that may be anything.
    pub touched: Option<BTreeSet<String>>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Compared {
    #[serde(with = "paths::map")]
    pub stats: BTreeMap<String, Counts>,
    /// How many of the changed lines neither moved nor only repeat an edit.
    #[serde(with = "paths::map")]
    pub remaining: BTreeMap<String, usize>,
    pub repeats: Repeats,
    /// Where lines come from. Leaves out files once this gets too long, which
    /// makes it `partial`.
    #[serde(with = "paths::map")]
    pub overlaps: BTreeMap<String, Overlap>,
    pub partial: bool,
    /// Whether another part belongs to this.
    pub more: bool,
}

/// The bytes come with the message, if they do.
#[derive(Serialize, Deserialize, Debug)]
pub struct File {
    /// What to call it on its own.
    pub name: String,
    /// Unknown until something compressed has been read to the end.
    pub size: Option<u64>,
    pub version: u64,
    /// Whether it is small enough to be here. Any other takes a `Download`.
    pub whole: bool,
    /// It is the version that was known, which isn't sent again.
    pub same: bool,
    pub writable: bool,
    /// Where it leads if it is a symbolic link.
    pub link: Option<document::Link>,
    /// These bytes are where the link leads and not what is there.
    pub pointer: bool,
}

/// The text comes with the message.
#[derive(Serialize, Deserialize, Debug)]
pub struct Lines {
    /// The line and the column where it starts.
    pub from: (usize, usize),
    /// Where to go on, unless this is the end.
    pub next: Option<(usize, usize)>,
    /// How many lines there are, once all of them have been read.
    pub total: Option<usize>,
    pub encoding: String,
}

#[derive(Serialize, Deserialize)]
pub struct About {
    pub kind: usage::Kind,
    pub members: Vec<usage::Member>,
    pub owner: Option<(String, usize)>,
    pub limited: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Checkout {
    pub resolved: remote::Resolved,
    pub choices: Vec<checkout::Choice>,
    /// The worktree that has the branch already.
    pub existing: Option<PathBuf>,
    /// A folder for a new worktree.
    pub suggested: PathBuf,
}
