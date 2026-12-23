# Where code belongs

The workspace has two crates. The dependency points from the desktop app to
[tercet-repo](../repo/src/lib.rs). Both ship in one executable. The repository
crate is private to this workspace. The boundaries below are intended to
survive new features, with no promise of compatibility for outside callers.

## Following a file from disk to the screen

1. **Identify the source.** [Location](../repo/src/scope.rs) records what the
   user chose. A [Snapshot](../repo/src/git.rs) describes the result of a scan.
   A branch may move between scans. Preserve the choice in history and use
   the resolved snapshot for reads. All files reads the directory independently
   of Git. [Checkout](../repo/src/checkout.rs) owns worktree creation and
   switching, including the final checks immediately before mutation.
2. **Read and position.** The app sends a [Request](../src/document.rs).
   The [reader](../src/jobs/reader.rs) owns page reuse, prefetch and the small
   text cache. [Document loading](../src/document/load.rs) chooses sources,
   unwraps archive members and dispatches to a decoder. The result carries
   the document, any position mapping and the bookmark used for the read.
   A refresh can finish after the reader moves again. [Apply the result](../src/app/loading.rs)
   against the current position.
3. **Display and navigate.** [Review](../src/app/review.rs) holds the state
   that travels together when switching comparisons. [Viewer](../src/app/viewer.rs)
   connects that state to the active format. A viewer can move within a file.
   [Review navigation](../src/app/location.rs) decides when to cross into an
   archive member or another file and when to wrap.

## Adding a viewer

Keep parsing, local selection, search and drawing with the format. Register
detection in [pages](../src/pages.rs), decoding in document loading and
presentation in [viewer](../src/app/viewer/render.rs). The document variants
and the viewer picker are expected to change as formats are added. Keep the
detected file type distinct from the chosen display, since an XLSX workbook
can also be read as a ZIP.

Use the small [Navigation](../src/document.rs) interface for a viewer that owns
its own Find and change positions. JSON and tables implement it. A format
with a meaningful position can carry a typed bookmark through Back and reload.
Keep specialized actions such as copying a JSON pointer local to that format.
Text has its own paging and selection rules. Media shares a playback or page
position across revisions.

## Adding background work

[Jobs](../src/jobs.rs) owns scheduling and cancellation. A ticket identifies
one request in a stream of replaceable work. Use the same ticket for the
worker's cancellation checks and every result it sends. The [inbox](../src/jobs/delivery.rs)
checks again at delivery because handling one event can invalidate another
already queued. A confirmed checkout must deliver its result even if the
user starts a new search.

Keep blocking I/O off the UI thread and the small CPU pool. Use
[Work](../src/work.rs) for bounded calculations that can finish in the
current frame or continue in the pool. Keep caches in memory, scoped to
the source that makes them valid. New viewer state needs no entry in
the recent-projects file.
