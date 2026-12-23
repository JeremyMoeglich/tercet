<p align="center"><img src="assets/icon/128.png" width="80" alt=""></p>

# Tercet

A native file viewer and Git review window for Linux, Windows and macOS. See everything your branch has changed since it split from the base branch, including uncommitted edits. Commit as often as you like and keep the whole change in view.

- Switch worktrees, inspect staged or unstaged changes, or choose a range from the commit graph. Preview a GitHub, GitLab or Forgejo review or check it out in a separate worktree.
- Read one file at a time in unified, split, previous or current view. Follow moved code between files and jump to definitions.
- Search a project, explore JSON by field, inspect bytes in hex or compare images, SVGs and PDF pages with linked zoom and a wipe divider.

## Install

Download a build from [GitHub Releases](https://github.com/JeremyMoeglich/tercet/releases). For comparisons, install a recent Git on your PATH. Tercet uses wgpu and requires a hardware GPU. Local projects need no account or remote service. Hosted reviews use Git over HTTPS and a provider CLI or curl.

- **Windows x64** · Install Git for Windows, then run the per-user installer or extract the portable ZIP and open `tercet.exe`. The builds are unsigned. SmartScreen may show a warning or block them. Requires DirectX 12 or Vulkan.
- **macOS** · Extract the universal ZIP and drag `tercet.app` to Applications. This Metal build supports Apple silicon and Intel. It is ad hoc signed and unnotarized, so Gatekeeper may block it. For the CLI, add `/Applications/tercet.app/Contents/MacOS` to PATH.
- **Linux** · Extract the x64 or ARM64 tarball. Run `./tercet` directly or `./install.sh` for a desktop entry, icons and a binary in `~/.local/bin`. Requires glibc, Vulkan, and a Wayland or X11 desktop. Install `wl-clipboard` for large copies on Wayland.

## Run

```sh
tercet /path/to/project
tercet --folder /path/to/project/assets
tercet . --base main
tercet . --base HEAD~5 --target HEAD
tercet . --working
tercet . --staged
tercet . --unstaged
tercet . --commit HEAD
tercet . --snapshot origin/main
tercet https://github.com/BurntSushi/ripgrep/pull/3672
```

With no path, Tercet opens the current repository or shows **Open project** with your pinned and recent projects. Use **Open folder…**, drop a directory on the window or pass a directory on the command line. Tercet opens the containing worktree when it finds one. Other directories open in All files. Use `--folder` to browse the exact directory with no comparison.

## Projects and comparisons

Click the project name or press Ctrl+O. Search by project, branch, path or revision, or paste a directory or review link. Tercet reads branch names from local Git when the menu opens. An exact branch name takes priority over a matching comparison base. Recent review titles are searchable while in memory. Opening the menu never contacts a server. Paths may start with `~/`, `./` or `../`. For a path, Enter opens its Git worktree when available. Shift+Enter opens the exact directory without a comparison. Right-click a folder and choose **Open this folder separately** for its own file tree and search.

- Ctrl+Tab returns to the previous project or comparison in this window, skipping missing folders. Back and Forward retrace files, definitions and comparisons inside a worktree. Right-click either arrow to skip directly to the adjacent comparison.
- Each worktree remembers its most recent local comparison. On a first switch between comparisons, Tercet keeps the line you were reading if it still shows a change. A snapshot or range opened from a linked worktree stays with that directory. Removing the directory makes those entries unavailable. A plain folder can share its path with a comparison.
- New entries go to **Recent**. Choose **Pin this comparison** to keep an extra comparison in the list. A pinned branch still follows new commits. Use a commit ID to fix a revision.
- Click × or middle-click a row to remove it from the list. Ctrl+Shift+T reopens the last one removed. Files and Git history stay untouched.

The local configuration file `tercet/scopes.json` keeps up to 30 recent entries plus pins. It stores paths and revisions for local work, provider and project URLs with targets for hosted reviews, and both for checked-out reviews. An empty `scopes.lock` coordinates saves across windows. Tercet imports the old project and comparison lists if the file is absent.

Up to five inactive reviews stay in memory, sharing a budget of 500,000 file and change entries. Each keeps its current file, filter, expanded folders and reading marks. File and comparison history share a limit of 256 steps. Small text files and diffs stay ready to display while Tercet rechecks their contents. Large files, images, PDFs and JSON explorers reopen on demand. Only the active review receives live updates. On return, the sidebar spinner shows when Git is checking for changes.

## Worktrees and branches

Click the branch next to the project name or press Ctrl+W to switch worktrees. When no branch is shown, use **Worktrees & branches…** in the project menu. The list shows commits since the default branch and uncommitted changes separately.

- **Open** returns to the last working comparison in that directory, or its saved review if the detached commit still matches. On a first visit, **Branch changes** includes both commits and local edits. If opening the working comparison replaces a saved range, Back restores that range.
- **Switch…** checks out a local branch in the directory you confirm and opens its branch changes. Just viewing a comparison or inspecting a commit leaves files on disk alone.

For a hosted review, Tercet suggests a clean worktree still at a saved review commit, or a new sibling such as `project-review`. You can select your current checkout, another available worktree or a new path. New worktrees are ordinary Git directories. Use `git worktree list` to see them and `git worktree remove <path>` when finished.

When the selected worktree is already detached at the requested commit, **Open review** reads the committed files without switching, even if you have local edits.

Tercet checks again just before switching. It blocks staged and modified files, locks, unfinished Git operations and detached work that needs saving on a branch. Untracked files can stay if Git can switch without overwriting them. Ignored files get the same protection. Tercet never stashes or discards edits for you.

## Hosted reviews and branches

In a checkout, open **Pull requests & branches…** or **Merge requests & branches…** in the project menu, or press Ctrl+Shift+R. Choose a remote and a pull request, merge request or branch. Filter loaded results, enter a review number (including closed reviews), or paste a full commit ID. Ctrl+O also accepts HTTPS links. Tercet can reuse the most recent first page for 30 seconds in memory. Ctrl+R requests it again and keeps the filter. Enter follows the highlighted result. An exact number or branch name comes first.

- **Check out for review** fetches missing Git objects into the matching clone over HTTPS, then checks out the selected commit with detached HEAD in the directory you confirm. Local branches and remote-tracking refs stay put. **Checked out** beside the project name means the worktree is at this commit.
- To edit a checked-out file, open the comparison menu and choose **Uncommitted changes**. Tercet keeps the current file open when available. Use **Back to** in the same menu or Ctrl+Tab to return to the committed review.
- **Preview only** opens the commit shown in the dialog in a read-only view. Command-line links and links without a matching remote in the active repository also open as previews. Previews share a temporary Git repository per project and start with 16 levels of history. When you select a review or branch from a matching clone, Tercet copies available commits for the initial preview from that clone and fetches the rest over HTTPS. If a commit list, file history or line origin reaches that limit, **Load older history** fetches 64 more levels into the preview. It never deepens your local clone.
- **Changes** compares the merge base with the proposed head. **Snapshot** shows committed files at the head. Open the review title or branch menu for the head commit, its details and the server link. Hover to see the address and exact revisions.
- Right-click a line or selection and choose **Copy permanent link** to share its exact revision and line numbers. Paste a permanent file link into Ctrl+O or pass it to `tercet`. If the commit is already on either side of the open review, Tercet selects the source there. Otherwise it opens a read-only commit preview. A directory link with a full commit ID opens **Snapshot** filtered to that folder. Paths and line selections stay out of the project list.
- Active reviews and server branches check for updates once a minute. Returning to a preview or checkout keeps that schedule. Ctrl+R checks immediately. Previews follow the server automatically and can reopen files from the last loaded revision while offline. Returning from edits rechecks the worktree immediately. To advance a checkout, choose **Update** in the status bar and confirm the destination. Updating in the same worktree keeps the filter and reading position. A full commit ID stays fixed.
- If another checkout replaces the review, **Checkout changed** marks the saved comparison. **Check out again…** lets you choose where to put the current server version. Reopening the review never switches the directory back. If the directory is gone, opening the saved review uses a preview.

Public projects on github.com, gitlab.com and codeberg.org work without a vendor CLI. Tercet uses an existing `gh` or `glab` login for the selected instance when available. For a self-hosted GitHub or GitLab server, sign in with `gh auth login --hostname HOST` or `glab auth login --hostname HOST`. For an ambiguous clone URL, choose the provider. Tercet can reuse that choice for the same project URL from a recent listing or a saved review. Click the provider name to change it. Tercet does not try several APIs to identify a host.

For private Forgejo projects, configure an HTTPS Git credential helper with a token that can read the repository and reviews. Tercet reuses that login through Git, requires no OAuth application registration and saves no credentials. SSH-only access cannot list reviews. Hosts on a custom port or installation path also use the HTTPS helper and curl. When a GitLab URL could contain nested groups or an installation path, check the project path before connecting. Leave the field blank for a server at the root, or enter its prefix (for example `/gitlab`). On the command line use `--instance-path /gitlab`.

## Choosing a comparison

Open the comparison menu beside the project. Choose a working view directly or open the graph with **One commit**, **Compare revisions** or **Browse a snapshot**. **Branch changes** uses the default branch's local and last-fetched refs. Tercet chooses whichever shares more recent history with your checkout, favoring the local ref on a tie. On the default branch itself, it uses the tracking ref so you can see your unpushed commits. No fetch runs. Without a distinct branch with shared history, a new view opens on **Uncommitted changes**.

| View | Before | After | CLI |
| --- | --- | --- | --- |
| Branch changes | Last shared commit with the default branch | Working tree, including uncommitted changes | `--base main` (for `main`) |
| Uncommitted changes | HEAD | Working tree, including untracked files | `--working` |
| Staged changes | HEAD | Git index | `--staged` |
| Unstaged changes | Git index | Working tree, including untracked files | `--unstaged` |

**Uncommitted changes** shows the net change. If you stage an edit and then undo it on disk, a commit would still include it. Click **Review staged changes** or the partially staged file count to see what would be committed. **Staged version differs** takes you to the staged copy of the current file. Back returns to the working tree. Viewing, searching, editing and exporting patches leave the Git index untouched.

**Snapshot** browses all files at a branch, tag or commit. Choose a branch to follow the local ref as it moves, or a commit row to stay at that exact revision. For example, `--snapshot origin/main` shows the last fetched version. Ctrl+Shift+G shows history leading to this snapshot.

**One commit** inspects what the selected commit introduced. A merge is compared with its first parent, an initial commit with an empty tree. Selecting a branch resolves its current commit once. Use `--commit REF` to open a commit directly.

**Compare revisions** asks for both ends before changing the view. Start with the last commit to leave out, then choose the final version to include. The blue bar in the graph shows the commits included by your choice, even across merges. Click the start to revise it. Escape cancels the whole choice. To change just the start or end of the current comparison, press Ctrl+D or Ctrl+Shift+D.

For example, **Start after HEAD~3** and **Through HEAD** shows the net change made by the last three commits along the first-parent chain. Choose **Staged** as the end or use `--base REF --staged` to include work up to the index.

**Local branches** lists branches in the repository. **Last fetched** lists the remote-tracking refs that Git has stored here. Neither contacts a server. The graph lists up to 1,000 recent commits. Search by name, commit message, author or hash, or type a Git revision such as `HEAD~3`. Use Up and Down to navigate and Enter to select. Hover a disabled choice for its reason.

- **Branch point with** a branch starts after the last commit shared with the target. Click its label to follow that split point, or click a commit row for an exact snapshot. Tercet recognizes `origin/HEAD` or a single remote default, then falls back to `main` or `master`.
- A branch selected as the end follows its latest commit. Live branch comparisons refresh when either reference moves. To freeze an endpoint, choose a commit ID.
- Opening a directory without revision flags restores its last comparison. Explicit Git flags ignore that history. `--target REF` alone starts at the split from the default branch. `--base BRANCH` follows that branch’s split point. Add `--direct` to use its tip instead. The CLI accepts direct comparisons in either direction.

## Investigating a commit

Right-click a commit in the range picker for its details. Ctrl+Shift+G lists the commits in a range or pull request. Inspect a commit and use Ctrl+Shift+G again to step through the same list with your filter and selection. On a snapshot or standalone commit it shows history through that revision. In the uncommitted, staged and unstaged views it shows history through HEAD. Ctrl+Shift+H follows the file across renames, including staged moves. In a diff, file history, Go to Line and symbol lookup use the side with the caret, selection or active Find match. Filter either list by author, date, hash or message. Lists start with the latest 500 commits. **Show older commits** expands the list and keeps your filter and selection. Right-click a source line or press Alt+H for the commit that last changed it.

Choosing **One commit** in the graph or **Inspect commit** in history leaves your saved comparison intact. Switching projects and back with Ctrl+Tab resumes the inspection while it is in memory. Restarting opens the saved comparison. Click the subject to read the full message. The left arrow beside the project names the comparison you can return to in one click. Back and Forward retrace each file and commit in order. To keep the commit in the switcher, open the commit menu and choose **Pin this commit**.

## Controls

On macOS use Command in place of Ctrl and Option in place of Alt.

| Key | Action |
| --- | --- |
| Ctrl+Shift+P or F1 | Search available actions and shortcuts |
| Ctrl+O / Ctrl+Tab | Open a project / return to the previous project or comparison |
| Ctrl+Shift+T | Reopen the last removed entry |
| Ctrl+Shift+R | Browse hosted reviews and live branches |
| Ctrl+W | Find a worktree or switch local branches |
| Ctrl+D / Ctrl+Shift+D | Change the excluded start / included end |
| Ctrl+Shift+G / Ctrl+Shift+H / Alt+H | Commit history / file history / line origin |
| Ctrl+L | Filter paths. Use Up/Down to select, Left/Right to navigate folders and Enter to open |
| Ctrl+B / Ctrl+Shift+E | Toggle the sidebar / reveal the current file |
| Alt+Page Down / Alt+Page Up | Next or previous file in Changes or All files. On disk, walks the files already listed |
| Ctrl+Shift+M / Ctrl+Enter | Toggle reviewed / mark reviewed and open the next unread file, or resume a review after a lookup |
| Ctrl+Shift+L | Choose a viewer or text language for the current file |
| Escape | Close a picker, cancel definition lookup, close Find or clear the focused path filter |
| Ctrl+P | Fuzzy file search with an optional `:line:column` suffix |
| Ctrl+Shift+O | Find a symbol in the open file |
| Ctrl+G | Go to a line, `line:column`, relative line (`+10`, `-5`) or hex-view byte offset |
| Ctrl+Shift+C | Copy the current path and line |
| Ctrl+Shift+F / F4 / Shift+F4 | Search files / next result / previous result |
| Ctrl+F / F3 / Shift+F3 | Find in this file / next occurrence / previous occurrence |
| Arrows, Home, End, Page Up, Page Down | Move the caret. Hold Shift to select or Ctrl with Left/Right to move by word |
| Ctrl+C / Ctrl+A | Copy the selection or current line / select the entire active side (the right-hand version in a unified diff) |
| Ctrl+click or F12 | Jump to a symbol definition. F12 in JSON switches between a source position and its field |
| Shift+F12 | Find references to a symbol |
| Alt+Left / Alt+Right or mouse Back / Forward | Return to a previous location or go forward. Right-click either arrow to jump through history |
| Alt+Z / Alt+C | Toggle line wrapping / collapse unchanged lines |
| Alt+Up / Alt+Down | Previous or next change. From the previous version, step into the diff |
| Ctrl+R | Refresh the comparison |

## Reviewing files

**Changes** lists the selected Git comparison, including deletions. Hover over **Changes** for line totals and limits. Click the conflict count to isolate paths still unmerged in the Git index. The file header calls out changes in permissions, symlink targets, submodule pointers, rename similarity, line endings and missing final newlines.

**All files** reads the actual folder on disk, including untracked and ignored files, hidden entries, empty directories, nested repositories and Git metadata. Symlinks show their target text. Ignored files and folders are dimmed when Git can identify them. Nested repositories and submodules use their own ignore rules.

Switching lists keeps the open file and your place. Clicking its highlighted row in **All files** keeps the diff if it already shows the working copy. A different file opens from disk. When Git knows the file, you can open its history and switch to **Diff** if both versions exist and differ. Deleted files stay in **Changes**.

In historical and staged comparisons, **Snapshot** lists the files in the right-hand revision. Click the folder beside **Snapshot** to open the working copy in **All files**. Tercet looks for the same passage on disk and restores your last working comparison, falling back to **Uncommitted changes**. Click in the text to edit. Back returns to the snapshot.

In a standalone folder or snapshot the path filter sits at the top of the sidebar. The browser reads directories as you expand them. A filter walks the whole folder unless you give it a rooted prefix. Tercet watches the open file’s parent folders inside the project, even when they are collapsed. It also watches up to 2,048 folders it has read. Working comparisons watch known Git paths and up to 2,048 other folders for new files. There is no directory index on disk.

Filter paths with spaces or commas between terms. All terms must match. Prefix a term with `!` to exclude it. For example, `src/, .rs, !tests` finds Rust files under `src/` outside tests. Renames match either name. **Filter to folder** uses a literal prefix such as `./src/`. This also works for folder names with spaces or commas. Escape in the filter clears the text and keeps your review filters. If filters hide every match, the list offers to show those files.

The path filter follows you between lists. **Changes** remembers its own change type, **Hide reviewed files** and **Hide generated files**. These never hide files in **All files** or **Snapshot**. Choose a folder tree, a flat list by path or **Largest changes first**. Size is added plus removed lines. Files without counts come last. Hover over a folder for totals. Right-click a row for file actions, history and path copying.

Use Alt+Up and Alt+Down or the header arrows to step through changes. A bar marks the active change. If it already fits on screen, the text stays in place. On a long line, Tercet scrolls to the first highlighted edit. Alt+Z toggles wrapping around your reading position.

At a file boundary, the arrows follow the order and filters in **Changes**, even with **All files** or **Snapshot** open. They skip reviewed files and include files in collapsed folders. Additions, deletions and previews are single stops. If no other file qualifies, the arrows wrap within the file. Alt+Page Up and Alt+Page Down follow the visible list, including reviewed files. If the current file is missing from that list, they start from the last file you visited there.

When a definition or search takes you to another file, the file header shows a left arrow with the name of the file you were reviewing. Click it or press Ctrl+Enter to return without marking anything. Alt+Down and Alt+Up continue from the change you left. Back still retraces each jump. To review a result instead, open its row in **Changes**.

The header checkmark or Ctrl+Enter marks the file reviewed and opens the next unreviewed file. On a conflict or a file that has left Changes, the right arrow or Ctrl+Enter continues without marking. In a live text diff, Ctrl+Enter first visits edits made off screen by other programs. Once they are in view, the checkmark returns. In **Changes**, hover over the checkmark to see the next path. To mark a file without moving, use its checkmark in the sidebar or Ctrl+Shift+M. Click the progress count to hide reviewed files. Unchanged diffs keep their marks as a branch or PR advances. A clock marks files that changed since review. Returning to the reviewed contents on both sides restores the check, including after Undo. For working files over 8 MiB, a write or full scan clears the mark instead of rereading the file. Marks last only while the review stays in memory. They have no effect on Git or any remote review.

Switch pickers with their shortcuts. For example, Ctrl+P goes straight from history to **Go to file**, and Ctrl+O opens the project menu. Press Ctrl+P again to select the file query. In a query, Ctrl+W deletes the previous word. F1 searches commands by name, shortcut or terms like `pr`, `blame` and `working tree`.

Ctrl+P suggests recent files first, followed by changed files and other paths. On disk, suggestions start at the root and sample up to 32 folders, skipping hidden folders. Type a fuzzy name to search the entire tree, including hidden and ignored files on disk. The list shows up to 200 paths and matches either name of a rename. Exact paths win. For matching filenames, stems and prefixes, files under review come first in either list. In **Changes**, the picker always includes new and deleted paths, even when reading an older version. Absolute paths inside the project and paths starting with `./` require an exact match. Append `:line:column` or use `:line` alone for the open file. If a number after a colon is part of an existing filename, the literal name wins.

On Unix, both Git and disk views show invalid filename bytes as `\xFF` and double literal backslashes. Copied paths use their native spelling when possible. For names with invalid bytes or line breaks, Tercet copies a Git-quoted path such as `"src/ab-\211.rs":4`. Paste it directly into Ctrl+P. Project root paths still require UTF-8.

Reopening a file restores your reading position unless you specify a line. When the layout changes Tercet uses the source line to find your place. With the same base revision, the open file and navigation history follow renames detected by Git. Click before editing at the new path. Files opened from disk follow their literal path. The picker can reuse up to 8 MiB of filenames from a complete folder scan. A watched directory change, Ctrl+R or closing the picker discards the list.

Ctrl+Shift+F searches across files. Select text or start from an open Find bar to reuse its query and options. Right-click a folder for **Search in folder**. Click the folder above the query to remove the restriction. Ctrl+R repeats the search.

Plain text and regex searches show individual matching lines in path order. Above 300 lines, each matching file gets one row with its first match and a line count. Tercet keeps up to 3,000 matching files in path order and puts known changed files first within that set. A **300+** line count means there are more matches in that file. Fuzzy search ranks up to 3,000 candidate lines. When they exceed 300 rows, the top match from each file comes before repeats.

F4 and Shift+F4 step through the list even after you switch sidebar tabs. Back returns to where you were before opening the first result. With grouped results they move between files. F3 and Shift+F3 continue within the open file using the same case, whole-word and regex settings. For fuzzy results, F3 uses the highlighted text. Ctrl+C copies the match and Ctrl+F finds the selected text. Click in the file to edit a result.

- **All files** searches the folder on disk, including hidden and ignored files. Content search reads regular text files, skips binary data and lines of 16 MiB or longer, and uses Rust regular expressions.
- **Changes** lets you choose either version. **Project files** searches tracked and non-ignored untracked files in the working tree. **Entire revision** searches a snapshot. Restrict results to **Changed files**, **Added lines** or **Removed lines** using the menu beside the version. Line filtering uses the exact comparison, including whitespace. Regex mode uses Git extended regular expressions.

Ctrl+F starts at the selection or caret. It supports literal text and Rust regular expressions, with case and whole-word options. Enter and Shift+Enter step between occurrences. Back returns to where you started looking. Click in the working file to edit while Find stays open.

Click the file path to copy it. Hover for source sizes, file modes and line endings. Sizes refer to the original files, including in formatted JSON.

Right-click a path or use F1 to **Show in file manager**. For common documents, media, design files and archives, **Open with default app** opens the actual working file in its associated application. For example, `.blend` can open in Blender and `.xlsx` in Excel. This requires a regular file on disk. Links, executables, snapshots, previous versions and archive members are excluded. Open only files you trust. Edits and lock files appear like other changes on disk.

Drag to select text or double-click a word. Triple-click or click a line number to select a line, then drag or Shift+click another number to extend it. Ctrl+C copies the selection. With just a caret, it copies the line without its final line break. Right-click for **Find selection**, **Go to definition** or **Find references** where available.

Other exact matches highlight as you scroll, including in the other pane and in JSON fragments. Tercet checks visible text for selections of up to 16 KiB. Larger selections and Select all skip highlighting.

Open the view menu in the file header and choose **Show whitespace** to see spaces, tabs and line endings. Trailing spaces stand out in red. If the final newline changes, the affected line shows **No newline** or a circled minus when space is tight. Use **Ignore whitespace in diff** in the same menu to ignore whitespace changes. This affects the text diff, minimap, change navigation and the right-hand gutter. It ignores spaces, tabs and carriage returns even within strings. Split panes and copies retain the original text. Click **Ignoring whitespace ×** to return to an exact diff. Git file counts and search stay exact.

Split lines up related statements when a block gains or loses lines. In both layouts, a stronger highlight marks edits within similar lines. Reindenting a block keeps the line colors without highlighting every indent.

Press Alt+C to fold long unchanged sections, keeping at least three lines of context around edits. Click a hidden section to reveal it. Find, line jumps and keyboard navigation reveal their destinations automatically. Collapsing a section clears a caret or selection endpoint inside it. A selection that spans a hidden section still copies the underlying lines. Paged files keep their full context.

Text wraps to the pane width by default. Press Alt+Z or turn off **Wrap long lines** in the view menu to switch to horizontal scrolling. Each split pane wraps independently and matching lines stay aligned. Wrapping leaves copied text and line numbers intact. Hex rows keep their fixed columns.

Choose **Show minimap** from the view menu to switch between the minimap and a narrow scrollbar for every text file in the window. Both show deletions and additions along the edge of a diff. The minimap uses red and green for changes, lavender where both overlap, and syntax colors when reading one version. Click to jump or drag to scroll. You can scroll far enough to bring the last line to the top.

Right-click a changed source line for **Copy hunk as patch** or a changed file in the tree for **Copy file patch**. Both are available from the command menu. Git generates the patch against the selected base. A single hunk includes three lines of context on each side when available. File patches include mode changes and binary data. Neither operation changes the index or working tree.

Double-click to select a word, or triple-click to select a line. Keep the button down to extend by whole words or lines. Selection can cross blocks. Ctrl+Home and Ctrl+End reach the file boundaries. Ctrl+A stores a selection without reading the whole file or changing the clipboard. Ctrl+C copies decoded UTF-8 text or the displayed hex dump. Over 1 MiB, Tercet spools the transfer to temporary storage. Windows and macOS then load the text for the native clipboard. Linux streams it over X11 INCR or `wl-copy` on Wayland. Keep Tercet open until you paste on Linux. Over 64 MiB, Tercet asks first and offers to save directly to a file. Clipboard managers and paste targets may load the full selection into memory.

The menu beside the path names the active view. Click it or press Alt+S to switch between Unified and Split. Choose either version in that menu to read it on its own. The version choice applies to this file. Use **Diff** or Back to return. Opening another file from **Changes** shows its diff in your last Unified or Split layout. **Branch point** is the last shared commit. **First parent** is the starting point for a single commit, including a merge. Hover a version or the comparison to see its resolved commit ID. Changing layouts keeps your place and preserves selections that show the same lines from the same version. The right-hand version compares text in the background when a previous version exists. Green bars mark additions, lavender bars mark edits and red triangles mark lines removed at that point. Added and deleted files show their only available side. Unchanged files open in one pane, even when you prefer split diffs. Returning to a changed file restores the chosen layout. Searches in the left-hand version include deleted paths and the original names of renamed files.

## Small edits

Click in a working file and type. Tercet saves directly and updates the diff. To edit with the keyboard, press Ctrl+G, enter a location or keep the current one, and press Enter. An explicit `file:line` in **Go to file** also places the caret.

An underline marks your reading position. You can move with the arrow keys, select with Shift or Ctrl+A and copy without risking a change. A vertical caret in writable text means you can type. Clicking the sidebar stops typing and leaves your selection available to copy. Escape clears it.

Select text to replace it, cut or paste. Enter carries the current indentation. Ctrl+Backspace and Ctrl+Delete remove a word. Edit the right pane in a split diff or context and added lines in a unified diff. A selection that includes a deletion is read-only.

Back, Forward and version changes restore a visible caret only if its surroundings still match. Switching projects keeps a visible selection in a cached working file and clears Select All or an offscreen editing position.

Ctrl+Z undoes an edit in the open file. Ctrl+Shift+Z or Ctrl+Y redoes it. Both commands are on F1. Rapid typing or deletion on one line forms one undo step. Pasting stays separate. You can edit other files and come back. Undo history is held in memory across the window, up to 100 steps or 4 MiB of changed text. While a file is open, undo steps follow unrelated edits on disk. A conflicting step and older steps beyond it are dropped. Checking out a revision clears the history.

Editable files are writable UTF-8 text up to 2 MiB, with at most 50,000 lines and 128 KiB per line. Larger files open in the read-only paged viewer. Saving preserves the byte-order mark and untouched line endings. On Linux, saves also preserve user attributes and file ACLs. Hard-linked files are read-only. On Unix this also applies to files with set-ID bits or a different owner. Old revisions, staged files, links, Git metadata, formatted JSON and other previews are read-only. A live refresh keeps selected text as it moves. If another program changes that text or edits near the caret, click in the file to resume editing. Tercet checks the bytes on disk before each save. If another program has edited a separate part of the file, Tercet retries once against the newer copy when the position and surrounding lines are unambiguous. If the save fails, it reloads the file and shows the reason. Click where you want to retry and retype the rejected edit. Tercet keeps no draft.

## File views

Choose **Open as** in the view menu (Ctrl+Shift+L) and search by language or extension. **Automatic** uses the filename, first line and byte signature. Highlighting works offline, including CSS, HTML, YAML, XML, WGSL, Nix and `.env` files. Choose **Plain Text** to turn it off or **Hex** to inspect bytes. Use **Encoding** to override the detected encoding. Changing the language keeps your cursor, selection and scroll position. Navigation history remembers the viewer for each file and version.

### Compressed files and archives

Gzip and Zstandard streams open read-only, including files with no extension. Tercet detects the header, decompresses one layer and uses the inner name for highlighting. Diffs compare the decoded versions. Choose **Hex** to inspect decoded bytes or **Compressed bytes** for the original stream. Large text streams open as they are indexed. Each side can expand to 1 GiB, with a 64 MiB limit for previews that need all expanded bytes in memory. An incomplete stream leaves its readable pages available with a warning.

ZIP and tar archives open as a list in the viewer. Tercet detects headers, including ZIP-based formats such as JAR and DOCX and compressed tarballs such as .tgz and .tar.zst. Ctrl+F filters paths with the same terms as the sidebar. Click or press Enter to read a member, including a nested archive. Back restores the list, filter and scroll position. Click a parent name in the header to return there.

A comparison pairs paths and checks sizes, CRC32, links and executable flags. It ignores compression and timestamps. If only the version of a package folder changes, Tercet shows the rename and compares matching files inside it. Alt+Down and Alt+Up follow changed entries. Alt+Page Down and Alt+Page Up step through files in the surrounding list. Ctrl+Enter in a member returns to the outer list. Marking that list reviewed covers the whole archive.

Tercet never extracts files into the project or follows member links. The active viewer uses temporary files for large streams. Lists support up to 100,000 entries and nesting up to six levels. ZIP supports stored, deflate and Zstandard entries. Encrypted entries are listed but cannot be opened. File search stays outside archives.

### Tables

**CSV and TSV** open as a read-only table when viewing one version. A two-version diff starts in source so changes to quoting, separators and line endings stay visible. Choose **Table** to compare cells. Press Enter or double-click a cell to jump to its field in **Source**, where ordinary editing rules apply. Row numbers refer to source lines, including line breaks inside quoted fields.

**Excel workbooks** (`.xlsx`, `.xlsm`, `.xltx`, `.xltm`) open as tables. Pick a sheet by name. Gaps mark omitted blank rows and columns. Tercet shows saved values and formulas without calculating formulas or running macros. Choose **Archive** to inspect other parts, including styles, charts and macros.

- Use the arrows to move, Shift or drag to select, Ctrl+A for the displayed sheet and Ctrl+C to copy. Multiple cells copy as tab-separated text.
- Ctrl+F searches across sheets. Alt+Down and Alt+Up follow changed cells. A new or removed row or sheet counts as one stop.
- Tercet aligns records by a unique, mostly shared first column. Otherwise it compares worksheet addresses or matches CSV records by content. In rectangular tables, inserted or removed columns count once when the other headings are unique and stay in order. The column letters show the old and new addresses. Formula edits count even when the result stays the same.

Each side supports up to 500,000 cells and 32 MiB each of input and cell text. Workbooks can contain up to 256 worksheets and 64 MiB of expanded parts. Larger delimited files open in the text reader.

### JSON

JSON opens as highlighted source. Choose **Formatted JSON** from the view menu for a read-only preview. Tercet formats each revision locally with Oxc, preserving comments and literal spelling and omitting trailing commas. Ctrl+G counts the displayed lines. Choose **Formatted → JSON source** for original line numbers, move links and editing.

Ctrl+click a JSON field to inspect it. **Explore** and F12 use the caret, Find result or visible reading position in source or formatted JSON. Press F12 again to return to the same field in the view you came from, even in a one-line file. Back and Forward remember the field and source caret. Use the arrow keys to navigate, click a parent in the path to go back, or use Ctrl+Up and Ctrl+Down to follow a field across records.

Hover a key or value in a small JSON file for schema help. The explorer shows the same descriptions, types, choices and deprecation notes alongside the selected value. A top-level `$schema` takes precedence over the bundled `package.json` and `tsconfig*.json` associations. Relative paths resolve inside the project, in the same revision as the field.

For an HTTPS schema, choose **Load** in the explorer. Tercet uses curl without forge credentials and keeps up to four downloads in memory for the session. Opening a document makes no schema requests. Schema files have a 4 MiB limit. Field help follows JSON Pointer fragments and local `$ref` links within a schema. It skips external references and does not validate or modify the document.

**Find** searches keys and values on both sides. Paste a JSON pointer such as `/users/1/name` to jump to it. When that position refers to different records, Find shows the current match first. Use F3 and Shift+F3 to step through matches. Ctrl+Shift+C copies the current pointer or the previous one for a deletion. Ctrl+C copies selected preview text or the field value. Strings are decoded and numbers keep their spelling. The preview also offers original and formatted JSON.

In Compare, **Changes only** shows changed fields and their parents. Alt+Up and Alt+Down step through changed fields and continue to the next file. Added, removed or replaced subtrees count once. The explorer compares object keys and scalar spellings, ignoring key order, comments, trailing commas and whitespace between tokens.

Arrays keep their order. The explorer aligns records with unique string or numeric `id` fields. Otherwise it uses unchanged entries as anchors and compares equal-length stretches between them by position. Unequal stretches appear as removals and additions. A path like `37 → 38` shows both indices. **JSON Lines** (`.jsonl` and `.ndjson`) uses the same rules, skipping blank and comment-only lines. Records start at `/0`. Formatted JSON expands each record independently. Both views also recognize newline-separated records in other files.

Formatting and the explorer accept line comments, block comments, trailing commas and up to 128 levels per document or record. The explorer requires unique object keys. If one version fails, open the other version on its own or press F12 to show the problem in the source. Both views run in memory on a worker. Use source for larger or deeper files.

### Images, PDFs and videos

If one side of a comparison cannot be decoded, open the other version directly from the error. A Git LFS pointer compared with a binary file offers the same option. Tercet does not download LFS objects for previews.

Images, PDFs and videos share zoom and pan. Scroll to zoom around the pointer, drag to pan and double-click to fit. In a comparison, drag the divider to resize the panes in **Side by side** or reveal either version in **Wipe**. Double-click the divider to center it.

- For PNG, JPEG, WebP, GIF, BMP, ICO and SVG previews, **1:1** maps each source pixel to a physical display pixel. The swatches change the background. Choose **XML** for SVG source or **SVG preview** for the drawing.
- For PDFs, use Page Up and Page Down to turn pages, Home and End to jump to the first and last pages, or enter a page number. Comparisons pair pages by number.
- For videos, press Space or use the play button to play or pause without audio. Drag the timeline to seek. The thumb follows your input and the clock shows the displayed frame. Left and Right step through preview frames, Shift skips five seconds, and Home and End jump to the ends. Both revisions share a clock. The shorter one holds its last frame. Each side shows its original dimensions when space allows. A muted speaker indicates an audio track. Tercet does not play or compare audio. Hover over the filename for codec, frame rate and duration.

Video previews use an optional local [FFmpeg](https://ffmpeg.org/download.html) installation. Put `ffprobe` and `ffmpeg` with `fd` input support on PATH. On macOS, Tercet also checks the standard Homebrew locations. MP4, MOV, WebM, Matroska and AVI support depends on the codecs in that installation. Tercet passes a file handle to the decoder and limits previews to 1920 × 1080 (1080 × 1920 in portrait) and 60 frames per second. Variable frame rates are sampled at a fixed rate.

## Following moved code

A thin blue bar beside the line numbers marks code moved between files. Click the bar, the sign beside a line or the inline label to follow it. Click the number itself to select the line. Alt+Left returns to the previous view. Right-click the filename and choose **Moved code** to browse the linked ranges.

In a diff, additions and deletions keep their usual colors. When viewing one version, a blue-gray background marks lines carried over intact. In a new or deleted file, green or red marks edits within a moved block. A link beside the first line names the other file when space permits.

Tercet matches distinctive lines and three-line sequences across changed text files, ignoring indentation and blank lines. A range needs at least three matching content lines. One file can contribute to several files and receive ranges from several others. Repeated text, retained copies and extensive rewrites can prevent a match. Links are inferred from the two snapshots.

## Navigation

Ctrl+Shift+O lists the file’s symbols in source order. Filter by name, kind or container, then press Enter to jump. In a diff, choose which version to search. Live sources use the local language server when available. **From syntax** means the outline comes from the displayed version’s grammar. This also works for historical files, Markdown headings, TOML sections, Nix bindings and keys in YAML or `.env` files. The outline is limited to 10,000 entries and 16 MiB. Syntax lookup skips lines over 4 KiB.

Ctrl+click or press F12 to follow a definition. A local dependency or standard library source outside the project opens read-only in the same window. It stays out of project search and recent projects. F12 and Shift+F12 use the selected name, caret or active Find match.

Alt+Left or mouse Back returns to the call site. Alt+Right goes forward. If the file changed during the jump, Back uses the surrounding lines to find a moved call. It keeps the old line number when the match is ambiguous. Click before replacing a restored selection.

Hover over an identifier in a working file for its type, signature or documentation. Rust and JavaScript/TypeScript start a local language server in the background. For other supported languages, use F12, Shift+F12 or Ctrl+Shift+O once to start the server. Switching worktrees closes the old servers.

- Rust uses rust-analyzer. Tercet requests offline, locked Cargo metadata and disables build scripts, procedural macros and checks on save. Some generated types may be unavailable.
- JavaScript and TypeScript prefer [Oxc tsrs](https://github.com/oxc-project/tsrs) on PATH or in Tercet’s local data directory under `tercet/languages/node_modules/.bin`. Set `TERCET_LSP_TSRS` to an absolute path to use a specific installation. Tercet also supports typescript-language-server and vtsls.
- C/C++ uses clangd, Python uses basedpyright-langserver, and Go uses gopls.
- Nix uses [nil](https://github.com/oxalica/nil) or [nixd](https://github.com/nix-community/nixd) on PATH, in that order. To choose one, set `TERCET_LSP_NIL` to its absolute path. Tercet asks nil to skip flake downloads and input evaluation.

Tercet can reuse Zed installations of rust-analyzer, vtsls and basedpyright. Executable overrides such as `TERCET_LSP_RUST_ANALYZER` and `TERCET_LSP_TYPESCRIPT_LANGUAGE_SERVER` take priority.

Use trusted projects and servers. Tercet does not install servers or search the reviewed repository for executables. Paged files skip automatic startup. Sources larger than 16 MiB use declaration search without sending the full file to a server.

Shift+F12 lists up to 300 references inside the project. Some servers also return declarations. Each occurrence has a separate result, even on the same line. Enter opens a result and F4 or Shift+F4 steps through the list. Choose **Search as text** to include comments and other uses of the same spelling.

With historical code or an unavailable server, F12 shows possible definitions **from text** and Shift+F12 shows **Word matches**. This case-sensitive search uses the displayed revision and returns one match per line. An empty answer from a running server leaves the caller in place.

## Large repositories

- A failed refresh leaves the previous comparison visible with a warning until Tercet can check it again. Hover over the warning for details. Ctrl+R retries the comparison and refreshes the disk listing when open. If Tercet cannot watch all folders, it keeps the working subscriptions and shows **Live updates limited**.
- When the open file changes, Tercet tries to keep the visible caret or selection endpoint at the same height. If you scrolled away, it follows the text near the middle of the pane. In large files it checks a limited number of blocks, so a distant move can be missed. Selections spanning blocks can be lost on reload.
- Working-tree diffs use a private temporary copy of the index so Git can refresh its file timestamps without writing to your index. For rename detection, Tercet adds intent-to-add entries to that copy. Above 4,096 untracked paths, or if adding them fails, new files are listed separately. A move can then appear as deletion and addition. Inexact rename detection is limited to 250 candidates.
- Automatic move analysis runs separately from file loading and uses one Git batch reader. It skips deferred files, binary and image previews, and files over 16 MiB. It skips the analysis for comparisons above 5,000 eligible files or a million nonblank lines across both sides. These budgets apply only to move discovery.
- Mark generated paths in `.gitattributes` with `linguist-generated=true` or `generated`. Their counts are deferred. Above 5,000 changes the same applies to extensions occurring over 1,000 times. If over 5,000 candidates remain, the automatic counts are skipped. Binary files and files over 4 MiB on either side also skip automatic counts.
- Large text opens incrementally. Working-tree UTF-8 files use a sparse line index. Hex reads live files directly in 16 KiB blocks. Historical and transcoded streams use temporary storage in the user cache directory. Pages are released when the document is closed.
- The minimap and scrollbar cover the indexed file and grow as indexing progresses. For large files the minimap samples the indexed blocks in the background, so the outline and change positions are approximate. Drag it to jump, scroll continuously between blocks, or use Ctrl+F to search the whole file. The large-file reader splits very long source lines into segments of up to 4 KiB before layout. Text comparison aligns both streams in blocks and carries unmatched lines forward. Changes beyond the lookahead can still affect alignment. Change navigation follows edits across blocks. In a single-version view it stays within that file. In the right-hand version, a deletion at the end of the file jumps to the final surviving line. Hex comparison checks raw blocks on demand. Syntax coloring runs on the active block and its neighbors. Find matches across display segments and reads up to 64 KiB ahead at a block boundary. A pattern that needs more context beyond that boundary can miss or split a match.
- Automatic mode falls back to hex for unsupported previews and image or PDF inputs over 64 MiB. Explicitly choosing **PDF pages** also tries larger PDFs. Tercet parses the file locally and converts the selected page of each revision to SVG.
- SVG previews use embedded data and local fonts. External image references are ignored. Vello redraws the visible region on the GPU. SVGs with text, embedded images, filters, masks or complex compositing use resvg. For resvg, the last preview stays visible while a worker renders a sharper image. The texture limit is 2,048 pixels along the longest edge of the visible region for Vello or the whole image for resvg.
- `tercet /path/to/repo --inspect` measures Git listing, tree construction and line counts without opening the window.

## Development

Install Rust with rustup and your platform build tools. On Debian or Ubuntu install `build-essential pkg-config libdbus-1-dev libfontconfig1-dev libxkbcommon-dev libwayland-dev`. The repository pins its Rust toolchain. Run from source with `cargo run --locked --release -- /path/to/project`. On Linux, `./tools/install-desktop` builds the release binary and registers it directly with `desktop-file-utils`. Rebuild after source changes.

```sh
cargo build --locked --release
cargo fmt --check
cargo clippy --release --all-targets -- -D warnings
cargo test --release
# Includes the local clangd, rust-analyzer and TypeScript integration tests
cargo test --release -- --include-ignored
```

## Releases

A manual run of the [Release workflow](https://github.com/JeremyMoeglich/tercet/actions/workflows/release.yml) packages and tests all platforms without publishing. Pushing a `v` tag matching the version in `Cargo.toml` publishes the five downloads and `SHA256SUMS` after verification.

## License

Tercet is licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

The interface uses [Noto Sans 2.015](assets/LICENSE-Noto) under the SIL Open Font License 1.1 and the Hack font bundled with egui. Missing glyphs use system fonts. Syntax highlighting uses syntect with the [syntax definitions bundled by two-face](assets/LICENSE-Syntaxes). JSON uses a dedicated highlighter and the [Oxc formatter](assets/LICENSE-Oxc). The bundled [SchemaStore configuration schemas](https://github.com/SchemaStore/schemastore/tree/9953c64ebd074d60d5dd3305a9a41d18fb74dfb7/src/schemas/json) use the [Apache 2.0 license](LICENSE-APACHE).

Controls and status icons use [Lucide](https://lucide.dev/) under the [Lucide and Feather licenses](assets/LICENSE-Lucide). File types use [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) 5.40.0 under its [MIT license](assets/LICENSE-Material). The checked-in bundle contains only SVG data and file associations. Run `python3 tools/import-icons.py` to recreate it from the pinned, checksum-verified npm archive. Neither builds nor launches need the importer.
