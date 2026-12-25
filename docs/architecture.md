# Where code belongs

The workspace has two crates. The dependency points from the desktop app to
[tercet-repo](../repo/src/lib.rs). Both ship in one executable. The repository
crate is private to this workspace. The boundaries below are intended to
survive new features, with no promise of compatibility for outside callers.

## Following a file from disk to the screen

1. **Identify the source.** [Name](../src/open.rs) turns a path from the
   [command line](../src/cli.rs), the picker, a dialog or a drop into a
   location and a position. Nothing else interprets one, and its errors give
   the reason and the path. [Location](../repo/src/location.rs) records what
   the user chose. Its place is the folder, file, hosted review or pair of
   paths, whichever comparison is showing. A comparison gets its full ref names
   where they are typed, so that every window knows it by the same ones. A
   [Snapshot](../repo/src/git/snapshot.rs) describes the result of a scan. A branch may
   move between scans. Preserve the choice in history and use the resolved
   snapshot for reads. A very large list is [kept](../repo/src/git/kept.rs) as
   it is between two commits, and each scan lays the edited files over it. The
   older side is a revision or a plain folder.
   [Pair](../repo/src/pair.rs) compares two paths that no repository relates.
   Ask the snapshot what a side is before running Git on it. Git runs in the
   worktree, or in its repository once the worktree is gone. All files reads
   the directory independently of Git. [Checkout](../repo/src/checkout.rs)
   owns worktree creation and switching, including the final checks immediately
   before mutation.
2. **Read and position.** The app sends a [Request](../src/document.rs).
   The [reader](../src/jobs/reader.rs) owns page reuse, prefetch and the small
   text cache. Then it decodes the images that a step could open next. The
   decoder keeps pictures by the exact bytes of the file, and how they compare.
   [Document loading](../src/document/load.rs) chooses sources, unwraps
   archive members, reads single [values and rows](../src/table/entry.rs) of a table
   and dispatches to a decoder. The result carries the document, any position
   mapping and the bookmark used for the read.
   A refresh can finish after the reader moves again. [Apply the result](../src/app/loading.rs)
   against the current position. The frame that opens a file
   [waits briefly](../src/app/events.rs) for the result, so files that load
   quickly replace each other without an empty page in between.
3. **Display and navigate.** [Session](../src/app/session.rs) holds the state
   that travels together when switching comparisons. Its
   [list of files](../src/app/file_list.rs) alone changes the filter, the folds
   and the rows, which the sidebar draws. [Viewer](../src/app/viewer.rs)
   connects the session to the active format. Text is [laid out](../src/view/frame.rs)
   before any of it is [drawn](../src/view/paint.rs). Hovering, Ctrl+click and
   the menu share [one answer](../src/view/pointer.rs) to what is under the
   pointer. A viewer can move within a file.
   [Review](../src/app/review.rs) marks files and decides when to cross into an
   archive member or another file and when to wrap.

## Sharing a computer with other windows

Every window is a process. One owns each [place](../repo/src/claim.rs) by
holding a file lock, which the system releases if the process dies. A window
owns only the place it is showing. [Windows](../src/app/windows.rs) claims a
place before switching to it and otherwise leaves a request for the owner,
which [comes forward](../src/raise.rs) off the drawing thread because a hidden
window may draw no frames. An owner on another display releases the place on
that same thread, and its drawing thread follows once it runs.

[Review marks](../src/marks.rs) rely on this. Only the owner writes them, so
they need no merging. When changes are committed, their marks are copied to
the commit if it holds exactly what was marked. A session reads them again
after its window has been elsewhere. The [commit list](../src/app/log.rs) reads
those of every commit it lists to show which ones are done. Anything else saved
for a place should follow the same rule. The list of [recent places](../src/app/places.rs)
belongs to every window and is merged under a lock. It knows a commit by its ID
and asks Git for the subject.

[Preferences](../src/preferences.rs) are how the reader likes to read. The app
owns one set and lends it to whatever is drawn. A new option that isn't about
one file or project belongs there rather than in a session or view. A window
reads them once, when it opens, and saves only those it changed. A view does
remember whether its positions count rows of Unified or Split, and carries
them over before drawing if the preference has changed since.

## Keeping the page still

Nothing on screen moves unless the reader moved it. What comes and goes on its
own lies over a corner, as messages and progress do, takes room at the bottom,
as warnings, the bar of Find and the notes under the file list do, or stands
between the path and the controls of the header. The rows in view of a file
list keep their place, but a list at its top shows new files there unless the
pointer is over it. The notes above a file are the exception. Text scrolls by
their height, so they cover lines instead of pushing them down. Tooltips of a
list open [beside](../src/theme.rs) the row, not over the next ones, and say
only what the row doesn't. An error goes below the rows of a picker, which gets
its width from [picker_width](../src/theme.rs) to fit any window.

## Adding a viewer

Keep parsing, local selection, search and drawing with the format. Add a row
to the table in [format](../src/format.rs), which names the view everywhere,
and detection next to it. Decoding belongs in document loading and
presentation in [viewer](../src/app/viewer/render.rs), along with the
alternative that Alt+P leads to. Keep the detected file type distinct from
the chosen display, since an XLSX workbook can also be read as a ZIP. A file
that fails to open keeps what was detected, so its text stays reachable.

A part of a file, such as an archive member or one value of a table, is a
[place](../src/app/archive.rs) inside that file. It holds an address and never
the contents, so that a refresh or a return through history can read it again.
A table stays open while one of its values is on screen. What the reader
already has in memory is also [paged](../src/pages.rs) from memory.

What only stands between the bytes and their text belongs to the
[source](../src/pages/source.rs). Compression and [terminal output](../src/pages/terminal.rs)
are undone while it is read, so paging, Find, selection and comparison work
on the result without knowing. It also decides when a symbolic link stands for
the file it leads to. Only a link that changed in Git is read as its own text.
A hex view is a way to draw bytes. [Find](../src/find/hex.rs)
searches those and never the dump.

Use the small [Navigation](../src/document.rs) interface for a viewer that owns
its matches and change positions. JSON, tables and Markdown implement it. What
Find looks for and whether it is open belong to the window, which also shows the
bar. Such a viewer adds a [Finder](../src/find/finder.rs) with its own scan. That of
[text](../src/find/text.rs) only lists the matches of one page. A format
with a meaningful position can carry a typed bookmark through Back and reload.
Finding it again can take long, so do that on the reader, which can tell when
nobody waits any more. On the window's thread, leave it for later.
Keep specialized actions such as copying a JSON pointer local to that format.
Text has its own paging and selection rules. Media shares a playback
position across revisions. [Difference](../src/document/media/difference.rs)
finds where two images differ while they are loaded, and where one
[lies](../src/document/media/align.rs) on the other if their sizes differ. The
view remembers which place it last went to, so a reload keeps it.

A [PDF](../src/document/media/pdf.rs) opens without its pages. Its viewer asks
the [worker](../src/document/media/worker.rs) for those on screen in every
frame, which replaces what it asked for before, and
[compares](../src/document/media/pdf/compare.rs) all of them on other threads.
The position is relative to the page in the middle of the window, so nothing
moves when the comparison finds out that other pages belong together.

## Answering questions about code

A language server resolves names. It reads the project from disk, so
[one check](../src/lsp.rs) decides for every kind of question whether the
version on screen is what the server sees, and which of the places it returns
are in that version. Nothing watches the disk behind a fixed version, so a jump
or a list of uses makes that check again. A hover or a list of symbols is about
one file and relies on the last check until that file is written. The window
only knows whether there is a project to ask about. An empty answer is final
for code. A name in prose is then [searched for](../src/jobs/language.rs) as in
Go to file. No server knows RPG, CL and DDS. [One rule](../src/ibm_i.rs) says
what a line of these declares, for definitions, symbols and Go to file.

[Usage](../src/usage.rs) parses the source around each reference to say what it
does there, and never resolves anything itself. It also tells overloads of one
name from [separate definitions](../src/lsp/navigation.rs) when a server
returns several places. [Uses](../src/lsp/uses.rs) joins the two and asks for
the fields of a type one by one. Supporting another language means adding its
grammar and the node names it uses. Nothing is indexed ahead of time or saved.

[Symbols](../src/symbols.rs) takes the declarations of both versions of the open
text from the same grammars. The header, the list of symbols and Back read that
one list. A server is only asked for the symbols of other languages.

A list of uses is asked for once and then only [followed](../src/search/follow.rs).
Asking again would lose what is left to do as soon as the definition has a new
name. After a change, each use is found by the text of its line, and the
comparison says whether it touched the use. A text search has no such problem
and runs again.

[Links](../src/links.rs) is the only place that reads a path with a position
from text, for links on screen, Go to file and the command line. Teach a new
spelling there. [Paths](../src/search/paths.rs) ranks files for a name that
isn't an exact path. It reads a folder on disk from the top down and goes on
from there for the next query. [Text](../src/search.rs) on disk is read
directly, and only revisions and the index are searched by Git. Both answer
with what they have so far. Until the first scan is done, the folder stands in
for a comparison with the files on disk.

## Comparing the changed files with each other

[Versions](../src/pages/versions.rs) reads either side of one changed file
after the other. [Overlap](../src/overlap.rs) reads all of them once, after
each scan. It counts the changed lines with the page's own
[diff](../src/diff.rs) and hands the files to [moves](../src/moves.rs) and
[repeats](../src/repeats.rs). From both it decides which lines are left to
read, for the page, the minimap and the order by size. Anything else that needs
all the files at once belongs there. The first list of a comparison waits
briefly for it, so that nothing rearranges itself. Later results replace the
previous ones and never arrive before their snapshot. A repeated edit is a
promise that nothing else happened to a line, so when in doubt it keeps its
color.

## Adding background work

[Jobs](../src/jobs.rs) owns scheduling and cancellation. A ticket identifies
one request in a stream of replaceable work. Use the same ticket for the
worker's cancellation checks and every result it sends. The [inbox](../src/jobs/delivery.rs)
checks again at delivery because handling one event can invalidate another
already queued. A confirmed checkout must deliver its result even if the
user starts a new search.

A result never undoes what the reader did while it was on its way. Every
request belongs either to the open picker or to a lookup, never to both, and
is cancelled together with it. [Picker](../src/app.rs) holds all that one
needs, so closing it is a single assignment. Every dialog is one function, and
they share their [rows and keys](../src/app/list.rs). Only the reader's own
choices call `close`. Opening a file or changing its mode calls `interrupt`,
which leaves pickers and messages alone. So does any key or click while a
definition, a link or the next result is on its way.
[Messages](../src/app/status.rs) go away with time, Esc or the next command.
Rows stay on screen until the reply that replaces them. The [text search and
the uses of a name](../src/app/results.rs) are the only lists kept after their
picker closes. The session owns both, and the dialog and F4 work on the one
shown last.

A decoder can panic on a file that nobody has tried before. A worker runs
such code through [caught](../src/work.rs), which turns the panic into an error
for whatever waits, so it costs that one result.

A folder is watched only after it was read. [Whoever watches it](../repo/src/watch.rs)
passes the time that reading started, and what was written in between counts as
a change.

Keep blocking I/O off the UI thread. Only the block of a
[delimited file](../src/table/delimited.rs) that comes into view is read in
place, which takes less than drawing it. [Filtering](../src/table/filter.rs)
shows each of its rows to SQLite and keeps none. A view that waits for one result holds
it as [Work](../src/work.rs), which is done in the current frame, in a small
pool or on its own thread. Keep caches in memory, scoped to the source that
makes them valid. New viewer state needs no entry in the recent places file.
Decoded content of any size goes into a
[Spool](../src/pages/spool.rs), which turns to the disk only for the largest. A program
that needs a path gets a [scratch folder](../repo/src/scratch.rs), which the
next window removes after a crash. Nothing else leaves temporary files.
