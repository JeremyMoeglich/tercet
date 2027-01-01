# Where code belongs

The workspace has two crates. The dependency points from the desktop app to
[tercet-repo](../repo/src/lib.rs), and both ship in one executable. The
repository crate reads Git, folders and hosted reviews and draws nothing. It is
private to this workspace, so change its interface freely.

## Following a file from disk to the screen

1. **Identify the source.** [Name](../src/open.rs) turns a path from the
   command line, the picker, a dialog or a drop into a location and a
   position. Nothing else interprets one. [Location](../repo/src/location.rs)
   records what the reader chose. Its place is the folder, file, hosted review
   or [pair](../repo/src/pair.rs) of paths, whichever comparison is showing. A
   [Snapshot](../repo/src/git/snapshot.rs) is the result of a scan. A branch may move
   between scans, so keep the choice in history and read from the snapshot. A
   side of it can be a plain folder. Ask before running Git on it.
   [Checkout](../repo/src/checkout.rs) alone creates and switches worktrees,
   with its final checks right before the change.
2. **Read and position.** The app sends a [Request](../src/document.rs) to the
   [reader](../src/jobs/reader.rs), which owns page reuse, prefetch and the
   small text cache. [Document loading](../src/document/load.rs) chooses the
   bytes, unwraps archive members and table values and calls a decoder. The
   reader may have moved on when the result arrives, so
   [apply it](../src/app/loading.rs) against the current position.
3. **Display and navigate.** [Session](../src/app/session.rs) holds the state
   that travels together when switching comparisons.
   [Viewer](../src/app/viewer.rs) connects it to the active format. A viewer
   moves within a file. [Review](../src/app/review.rs) marks files and decides
   when to cross into an archive member or another file.

## Finding your way in src/app

The window is one type, `App`, whose methods are spread over these files. The
session owns what belongs to a comparison and `App` what belongs to the window.

| File | What it decides |
| --- | --- |
| [commands](../src/app/commands.rs) | Every action, its key, its name and when it is available. Buttons, menus and F1 all run these |
| [file_list](../src/app/file_list.rs) | The filter, folds and rows of the sidebar, which change nowhere else. [sidebar](../src/app/sidebar.rs) draws them |
| [visit](../src/app/visit.rs) | Back, Forward and opening another file |
| [places](../src/app/places.rs) | Recent places and switching between them |
| [list](../src/app/list.rs) | The frame, field, rows and keys that all pickers share. Each picker is one function |
| [chooser](../src/app/chooser.rs), [picker](../src/app/picker.rs), [log](../src/app/log.rs) | Pickers for places in files, for revisions and for commits |
| [results](../src/app/results.rs), [uses](../src/app/uses.rs) | The text search and the uses of a name, which outlive their picker for F4 |
| [edit](../src/app/edit.rs) | Typing, undo and [saving](../src/app/edit/save.rs) |
| [status](../src/app/status.rs) | Messages, warnings and progress |
| [closing](../src/app/closing.rs) | What the window waits for before it closes |
| [fullscreen](../src/app/fullscreen.rs) | How long a picture stays in full screen and when its controls show |

[Preferences](../src/preferences.rs) are how the reader likes to read. The app
owns one set and lends it to whatever is drawn. An option that isn't about one
file or project belongs there and never in a session or view.

## Keeping the page still

Nothing on screen moves unless the reader moved it. What comes and goes on its
own lies over a corner, takes room at the bottom or stands between the path and
the controls of the header. The notes above a file are the exception, and the
text scrolls by their height. Rows of a list stay where they are until the reply
that replaces them. A tooltip in a list opens [beside](../src/theme.rs) its row
and says only what the row doesn't. A dialog gets its width from
[picker_width](../src/theme.rs) to fit any window.

## Sharing a computer with other windows

Every window is a process. One owns each [place](../repo/src/claim.rs) by
holding a file lock, which the system releases if the process dies.
[Windows](../src/app/windows.rs) claims a place before switching to it, or else
leaves a request for the owner, which [comes forward](../src/raise.rs). That
happens off the drawing thread, because a hidden window may draw no frames.

[Review marks](../src/marks.rs) rely on this. Only the owner writes them, so
they need no merging, and a session reads them again after its window has been
elsewhere. Anything else saved for a place should follow the same rule. Recent
places and preferences belong to every window. They are merged under a lock,
and a window writes only what it changed.

## Working on another computer

A place on another computer is a [path](../repo/src/host.rs) like
`ssh://host/home/me/shop` wherever a path here would be. No file here has such a
name. A function that isn't prepared for one finds nothing, never the wrong
file. Whatever reads files or runs Git asks `host::away` first and leaves the
work to its counterpart in [ssh](../src/ssh.rs). Above that, the window hardly
knows the difference.

Over SSH runs `tercet --stdio`, which opens no window.
[Messages](../src/stdio/messages.rs) lists all it can be asked. The
[server](../src/stdio.rs) answers with the functions that the jobs of a window
call, so that nothing is searched, compared or saved in a second way.

- **Only what the reader gets to see is sent.** A list answers with its first
  rows and stays open for the others. Tests limit what a search and a refresh
  may cost.
- **Anything that grows with the project goes out in parts.** `Caller::stream`
  holds the next ones back until the other end has taken those before, so that
  other answers get through. Paths only say what is different from the one
  before, and the IDs of objects stay there.
- **Nothing large is sent before the reader asks.** The server refuses it as
  well, whatever the window wants. Something new that reads files, or reads them
  ahead, goes through the [same limit](../src/ssh/files.rs).
- **Only the reader connects.** `ssh::connect` makes one attempt and belongs to
  opening a place, Connect and Ctrl+R. Everything else waits for that one or
  fails with the reason, and what is on screen stays.
- **Never wait for it while drawing.** An answer takes a round trip, or doesn't
  come. That is why typing doesn't work there yet, since every key is saved.
- **Everything goes through one compressed stream**, which remembers the last
  16 MB. Sending something again is as cheap as working out what changed in it.
- **A request ends with exactly one last answer**, also when it is cancelled.
  Until then, later requests can refer to what it found.
- **It owns a place** while it keeps the review marks there, like a window on
  another display.
- Raise `PROTOCOL` with any change to a message or to a type inside one.

## Adding a viewer

Keep parsing, local selection, search and drawing with the format. Add a row to
the table in [format](../src/format.rs), which names the view everywhere, and
detection next to it. Decoding belongs in document loading and presentation in
[render](../src/app/viewer/render.rs), along with the alternative that Alt+P
leads to. Keep the detected type distinct from the chosen display, since an XLSX
workbook can also be read as a ZIP.

- **Text laid out again** belongs to [formatted](../src/formatted.rs), with a
  parser made for the language. One that can crash on a nested file runs in a
  process of its own, as Oxc does.
- **Something between the bytes and their text**, such as compression or
  terminal codes, belongs to the [source](../src/pages/source.rs). Paging, Find,
  selection and comparison then work on the result without knowing.
- **Matches and changes** of a viewer go through the small
  [Navigation](../src/document.rs) interface. The [query](../src/find.rs) and
  its bar belong to the window. The viewer adds a
  [Finder](../src/find/finder.rs) with its own scan.
- **A part of a file**, such as an archive member or a table value, is a
  [place](../src/app/archive.rs) inside it. It holds an address and never the
  contents, so a refresh or Back can read it again.
- **A position with a meaning** can travel as a typed bookmark through Back and
  reload. Finding it again belongs on the reader if it can take long.
- **Its right-click menu** looks and answers to keys like
  [all others](../src/text_menu.rs). It acts on what it was opened on, also if
  the pointer or the file moves on, and runs what a key or button does already.
- **Work of its own**, such as [comparing images](../src/document/media/difference.rs)
  or [PDF pages](../src/document/media/pdf.rs), runs on a worker that can tell
  when nobody waits any more.

Text is [laid out](../src/view/frame.rs) before any of it is
[drawn](../src/view/paint.rs). Hovering, clicking and the menu share
[one answer](../src/view/pointer.rs) to what is under the pointer.
[Track](../src/track.rs) follows the line being read across reloads and between
Unified and Split.

- **A font from a file** never goes to egui. Every step of a slider
  would leave its glyphs in the texture that all text shares. [Fonts](../src/font.rs) are shaped and drawn by the
  libraries that egui uses, into one picture of what is on screen. The layout of
  the page comes back with that picture, so that both always belong together.

## Answering questions about code

A [language server](../src/lsp.rs) resolves names. It reads the project from
disk, so one check decides for every kind of question whether the version on
screen is what the server sees. No server knows RPG, CL and DDS, where
[one rule](../src/ibm_i.rs) says what a line declares.

[Usage](../src/usage.rs) parses the source around each reference to say what it
does there and never resolves anything itself. [Uses](../src/lsp/uses.rs) joins
the two. [Symbols](../src/symbols.rs) takes the declarations of the open text
from the same grammars, for the header, the list of symbols and Back. Supporting
another language means adding its grammar and the node names it uses. Nothing is
indexed ahead of time or saved.

A project's code is someone else's, and [levels](../src/levels.rs) say for each
folder how much of it may run. Every level takes the strictest view of what a
project names, such as a compiler, unless the user chose Host for it. In a
[sandbox](../src/sandbox.rs), rust-analyzer has network and reads the project,
and none of its code runs there. Macros and build scripts run in a second one,
which has no network. No system lets a sandbox start another, so Tercet stands
in for both programs in the first and [passes them on](../src/sandbox/relay.rs)
to the window. No login is in either. That is the whole promise, so that nothing
depends on what Cargo does with one. What is in them comes from
[one place](../src/sandbox/rust.rs). How they are built differs on
[Linux](../src/sandbox/linux.rs) and
[the others](../src/sandbox/container.rs).

A text search runs again after a change. A list of uses is only
[followed](../src/search/follow.rs), because asking again would lose what is
left to do as soon as the definition has a new name.

[Paths](../src/search/paths.rs) ranks files for Go to file, and
[search](../src/search.rs) looks through their text. What is on disk is read
directly. Only revisions and the index are searched by Git.

[Links](../src/links.rs) is the only place that reads a path with a position
from text, for links on screen, Go to file and the command line. Teach a new
spelling there.

## Comparing the changed files with each other

[Overlap](../src/overlap.rs) reads all changed files once after each scan and
hands them to [moves](../src/moves.rs), which finds copies too, and
[repeats](../src/repeats.rs). From these it decides which lines are left to
read, for the page, the minimap and the order by size. Anything else that needs
all the files at once belongs there. A line recedes only if nothing else
happened to it. When in doubt it keeps its color.

## Adding background work

[Jobs](../src/jobs.rs) owns scheduling and cancellation. A ticket identifies one
request in a stream of replaceable work. Use the same ticket for the worker's
cancellation checks and every result it sends. The
[inbox](../src/jobs/delivery.rs) checks again at delivery, because handling one
event can invalidate another already queued. A confirmed checkout must deliver
its result even if the reader starts a new search.

A view that waits for one result holds it as [Work](../src/work.rs), which is
done in the current frame, in a small pool or on its own thread. Keep blocking
I/O off the first two.

- A result never undoes what the reader did while it was on its way. Only the
  reader's own choices close a picker or a message.
- A decoder can panic on a file that nobody has tried before. Run it through
  [caught](../src/work.rs), so that it costs only that one result.
- Pass [whoever watches a folder](../repo/src/watch.rs) the time when reading it
  started. What was written in between counts as a change.

**Contents stay in memory.** Scope a cache to the source that makes it valid.
Decoded content of any size goes into a [Spool](../src/pages/spool.rs), which
turns to the disk only for the largest. What was
[encrypted](../src/pages/secret.rs) never goes there, and neither does a
password. Its source is marked as secret, which everything made from it has to
pass on. A program that needs a path gets a
[scratch folder](../repo/src/scratch.rs), which the next window removes after a
crash. What this leaves on disk is a promise in the
[guide](guide.md#storage-and-network-access). Change both together.
