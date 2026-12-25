# Tercet guide

[Comparisons](#choose-a-comparison) · [Navigation](#read-a-change) · [Search](#find-files-and-text) · [Editing](#edit-a-working-file) · [Files](#open-a-file) · [Worktrees](#folders-and-worktrees) · [Hosted reviews](#hosted-reviews) · [Languages](#language-servers) · [File viewers](#file-viewers) · [Storage](#storage-and-network-access) · [Build](#build-from-source)

Press **F1** or **Ctrl+Shift+P** for commands available where you are. Search by action, shortcut or an alias such as `blame`. Matching commands that need something else open follow, dimmed. On macOS, use Command for Ctrl and Option for Alt, except for Ctrl+Tab.

## Choose a comparison

Imagine editing a file, staging it and editing it again. The copy on disk, the one Git will commit and the last committed version can now all differ. The comparison menu at the top of the window tells you which two you're reading.

| What do you want to see? | Choose | Before | After |
| --- | --- | --- | --- |
| Everything I've done on this branch | Branch changes | Branch point | Files on disk |
| What differs from my last commit | Uncommitted changes | HEAD | Files on disk |
| What my next commit will contain | Staged changes | HEAD | Git index |
| What I've edited since staging | Unstaged changes | Git index | Files on disk |
| What one commit introduced | One commit… | First parent | Selected commit |
| Files at one revision | Browse a snapshot… | — | Branch, tag or commit |

**Watch for edits that cancel out.** Suppose you stage a debug print, then delete it from disk. The file may disappear from **Uncommitted changes** even though the next commit would include that print. Click **Review staged changes**, the partial staging count below the file list or **Staged version differs** to see it. Use Back to return. You can inspect merge conflicts here and resolve them in your usual Git tools.

### How the branch point works

Tercet looks for the repository's default branch, falling back to `main` or `master`. It compares the forks with the local and last fetched copies, taking the later shared commit and preferring local on a tie. On the default branch itself, it uses the tracking branch to show unpushed work. It doesn't fetch. Without a usable base, a live comparison shows uncommitted changes and a branch viewed separately opens as a snapshot.

**Compare revisions…** lets you choose both ends. Pick the last commit to leave out, then the last commit to include. The blue bar marks included commits. Click the start to revise it. Ctrl+D changes the start of an existing comparison and Ctrl+Shift+D changes the end.

- Selecting a **branch** as the start follows its branch point with the end. Selecting the commit at its tip uses that exact revision. **Last fetched** lists the remote-tracking refs in this clone.
- Selecting a **branch** as the end follows new commits. Pick a commit ID to fix the end. A merge commit opened on its own compares against its first parent. A root commit compares against an empty tree.

### Two files or two folders

`tercet old/ new/` compares two folders and `tercet yesterday.db game.db` two files, inside or outside Git. So does dropping two of them on a window, where the one written last counts as the newer. Everything reads like a comparison in a repository, including search, review marks and edits in the newer version. There is no history, and the older side is read-only.

Both sides are read from disk and followed as they change, also when a program deletes a folder and writes it again. A link to a file counts as that file and is read-only. Changed permissions don't count. If a folder is a repository, files that Git ignores are left out. A file is shown as renamed only if it is identical.

To use this from Git, run `git config --global difftool.tercet.cmd 'tercet "$LOCAL" "$REMOTE"'`. Then `git difftool -t tercet` opens one file after another and `git difftool -d -t tercet` all of them together.

### Command line

Revision options override the remembered comparison. For example, to see the net effect of the last three commits along the first-parent chain, use `tercet . --base HEAD~3 --target HEAD`. This leaves local edits out.

| Arguments after `tercet .` | Result |
| --- | --- |
| `--working`, `--staged` or `--unstaged` | Choose the corresponding working comparison |
| `--base main` | Start at the split with local `main` and include edits on disk |
| `--target topic` | Review the commits on `topic` from the automatic branch point |
| `--base main --target topic --direct` | Compare the two branch tips directly |
| `--base v1.0 --staged` | Compare a release tag with the current staging area |
| `--commit HEAD~2` | Inspect only that commit |
| `--snapshot origin/main` | Browse the last fetched files for that branch |
| `--folder` | Browse this directory even inside a larger worktree |

`tercet src/cart.rs:42:7` opens [one file](#open-a-file) at a line and column. Add any of these options to see it in that comparison instead, even if it has since been deleted. For example, `tercet src/cart.rs:42 --base main` opens the diff at that line. Use `--inspect` to print a summary without opening a window. With no argument Tercet opens the current repository or shows recent places.

## Read a change

**Changes** lists the Git comparison, including deletions. **All files** reads the directory on disk, including untracked, ignored and hidden files, empty directories, Git metadata and nested repositories. Ignored paths are dimmed when Git can identify them. In a staged or historical comparison, the second list is **Snapshot** and reads the right-hand revision.

A symbolic link names what it leads to, as in `CLAUDE.md → AGENTS.md`, in the list and above the open file. Opening it shows the contents of that file, read-only. Click the target above to go there, for example to edit it. If the link itself changed in Git, the comparison shows its old and new target instead. An older revision shows only the target. A link to a folder selects that folder in the list, or opens it as a place of its own if it is outside this one.

Switching lists keeps the document and reading position. The folder beside **Snapshot** opens the working copy at the nearest matching passage. Hover to check which directory you'll enter. Back returns to the snapshot.

For a large change, choose **Largest changes first** in the menu beside the path filter. Code comes first, then tests, then data and prose, each with the most changed lines on top. Files without line counts are last.

When four or more files only repeat the same edit, such as a renamed import, they fold into one row at the end of the list. The row is named after the edit, `index → program` or `+ timeout: null`, and never holds a file that changes anything else. If some of its files share a second or third edit, the name lists those too. Hover to read every edit in full. Moving files counts as an edit to their paths. Click to list the files, or use the check at the end of the row to mark them all reviewed. With one of them open, **Mark all** or **Ctrl+Shift+Enter** does the same and continues with the next file or commit. If a file later changes in another way, it returns to its folder and loses its mark.

- **Alt+Down** reads on, so pressing it again and again shows every changed line. It goes to the next change and turns the pages of one that is longer than the window, then continues with the next file in Changes order. New and deleted files are read from top to bottom, except for binary ones. Reviewed files and those with nothing to read, because they are empty or only moved, are passed over. Filters apply and collapsed folders are included. From a file without changes it goes to the first one. **Alt+Up** goes the same way back, reaching a long change at its end. **Alt+Page Down / Alt+Page Up** skip the rest of a file and follow the active file list, which includes the files passed over.
- A comparison opens at the first file in the list that you haven't reviewed. **Ctrl+Enter** marks it reviewed and advances. Files with nothing to read come last. **Ctrl+Shift+M** toggles the mark without moving. The check at the end of a folder's row marks every file listed under it. While a filter is on, the menu beside it marks everything it lists. Click the reviewed count to hide completed files. A conflict or a file that has left Changes advances without a mark.
- A clock indicates a change since review. If the reviewed contents return, so does the mark. Marks belong to one comparison or commit and are still there after a restart. Tercet clears marks on writes or full refreshes of working files over 8 MiB. In ordinary working text, Ctrl+Enter visits unseen external edits before marking the file.
- **Alt+S** switches Unified and Split, or Side by side and Wipe. The menu named for the current view also offers either version on its own, whitespace markers, a minimap and other viewers. **Alt+Z** toggles wrapping.
- **Alt+C** collapses unchanged sections. The row in place of each one counts its lines and names the blocks around the next change, such as a class and its method, going by indentation. Click it to show the lines. The change you are on keeps its place on the screen, and the section stays open while the file changes.
- **Ctrl+Plus / Ctrl+Minus** make text and controls larger or smaller. **Ctrl+0** resets them.
- Within a change, the words that differ are marked, even if a formatter wrapped or joined the statement. When nothing is marked, the lines were either only laid out again or rewritten.
- If a file was converted between LF and CRLF, only its other edits show as changes. A note above the text names the line endings, unless Git would convert them back in a commit.
- Code that moved, to another file or within one, has a quiet blue background in both places and is blue in the minimap. − and + still show which end you are reading. A line that was edited on the way keeps its red or green. Code that only changed its indentation, such as a block with a new `if` around it, is marked **Reindented** in the same way. Follow a **Moved to** or **Moved from** link to read the other end. Matches need a few distinctive lines and are approximate.
- Right-click a changed file to copy its patch, or press **F1** for the hunk you're reading.

Tercet remembers how you like to read: Unified or Split, Side by side or Wipe, wrapping, whitespace, the minimap, collapsed sections, the order of changes, text size, sidebar width, image background and sound volume. A choice applies to every comparison and file. New windows start with the latest choices from any window. Double-click the edge of the sidebar to reset its width. Filters stay with their comparison.

### Look up code and come back

Press **F12** or Ctrl+click a name to follow its definition. On the definition itself, this lists [its uses](#find-what-uses-a-name), as **Shift+F12** does from anywhere. A name with several definitions, such as a field that every type in a union has, lists them with the type or function around each. **Ctrl+Shift+O** lists the symbols declared in this file, the headings of a Markdown document or the files in a patch, starting with the one you are in. A definition in a dependency outside the folder opens read-only. A file opened on its own has no project to look in, so **Open worktree** or **Open folder** comes first.

Hold Ctrl over a web link or a path to underline it, then click to open it. This works in any text, including logs, comments, strings and Markdown previews. The right-click menu has the same links. A path is a link only if it exists, so Ctrl+click on anything else still follows the definition. Relative paths start at the file's folder, then each folder above it up to the project or worktree. Positions such as `src/main.rs:12:5`, `src/main.rs:12-20`, `main.ts(12,5)`, `guide.md#L12` and Python's `", line 12` go to that line. A folder is selected in **All files** and a file outside the project opens read-only. A folder outside the project opens as a place of its own, and **Ctrl+Tab** returns. In an older revision, a path inside the project links only to what that revision contains. In code, a bare name such as `main.rs` needs a folder in front, as in `./main.rs`, because it could be a field.

In Rust, TypeScript and JavaScript, the function or type you are in stands beside the file name. Click it to go to its declaration, and again to list its uses. Repeat this to climb from caller to caller.

**Alt+Left** or mouse Back returns to the call site. **Alt+Right** goes forward. Back also retraces comparison changes within the worktree. Right-click either arrow to choose a stop. If another tool moved your code, Tercet looks for the surrounding lines and falls back to the original line number when the match is ambiguous.

After a lookup, press **Ctrl+Enter** or click the return arrow to go back without marking anything. The arrow shows the file you left, or the line number for a jump within that file. **Alt+Down** continues from the change you left. To start reviewing the result itself, select its row in **Changes**.

### Read commit by commit

**Ctrl+Shift+G** lists the commits in the comparison, or the history leading to the selected revision, with the files and lines each one changed. A check means you have reviewed all of its files. In a comparison, the oldest commit you haven't reviewed is selected. Press Enter to open it, or click one of its files to start there. The same keys bring the list back where you left it.

When the change you are reading is committed, the commit appears beside **Committed** above the file. Click it, or press **Ctrl+Enter** once nothing else is left to review, to go on at the same place in the commit. Files you had marked keep their marks there if they were committed as they were.

**Ctrl+Enter** on the last unreviewed file of a commit opens the list again with the next newer one selected. Press Enter or Ctrl+Enter to go on. Click the comparison name in the toolbar to return to it.

The field above the list searches messages, authors, dates and the start of commit IDs. From three characters on it also finds commits that **added or removed** that text, which tells you when a function appeared or disappeared. These follow the other matches and open at the first such line. This part ignores case and searches the entire history, which can take a few seconds.

**Ctrl+Shift+H** follows one file's history across renames in the same kind of list, with the lines changed in that file. **Alt+H** shows the origin of the current line.

### Find what uses a name

**Shift+F12** lists every use of the name at the cursor, sorted by what the code does with it. Uses in tests come last. Type to narrow the list by function, path or code, such as `!test` to leave the tests out. **F4** steps through what is left.

- On a function, the list starts with its **Calls**. **As a value** covers places that hand the function to other code. On a method of a trait, interface or base class, **Implemented** leads to each version of it.
- On a type, the list starts where it is **Constructed**. This includes object literals that never name the type. **Changed** and **Read** cover its fields. Choose a field or an enum variant from the menu to see only that one. A trait has no values of its own and starts with where it is **Implemented**. Types that extend another are listed there too.
- On a field or enum variant, the list covers its type with that one chosen in the menu.
- On a variable, the list shows where it is set, changed and read.

In a comparison, a use that the change reached is marked **Modified** or **Added** on the right. Any line of the call, literal or implementation counts. The uses without a mark are the ones it left alone.

The list stays while you or an agent edit the files, so you can fix a use, press F4 and go on. Uses move with their code and drop out once the name is gone from there, even if you renamed the definition first. On a use you came to from the list, or where there is no name, **Shift+F12** brings the list back. Click a name first to ask again.

A field belongs to the type its value has where the field is used. Two fields that share a name stay apart. In TypeScript a value can be passed as another type that it satisfies, and what happens to it there is listed under that other type. For a field read through a union, the list covers that field in each type of the union. An object that never gets the type’s name, directly or from what it is passed to, isn't listed as constructed.

This works in working files in Rust, TypeScript and JavaScript. Other languages with a server get a plain list. A change made through another name for the same value counts as a read. TypeScript counts `push`, `set` and similar built-in methods as changes, but it can't tell whether your own methods change a value.

## Find files and text

| Key | Action |
| --- | --- |
| Ctrl+P | Go to a file, a place such as `src/cart.rs:42`, or a definition by its name |
| Ctrl+G | Go to a line, `line:column`, a relative line like `+10` or a hex offset |
| Ctrl+L | Filter the sidebar. Try `src/ .rs !tests` or a rooted folder like `./src/` |
| Ctrl+Shift+E / Ctrl+B | Reveal the current file / toggle the sidebar |
| Ctrl+F / F3 / Shift+F3 | Find in the file / next match / previous match |
| Alt+C / Alt+W / Alt+R | Match case / whole words / a regular expression, while typing what to find or search |
| Ctrl+Shift+F / F4 / Shift+F4 | Search across files / next result / previous result |
| Ctrl+Shift+C | Copy the path and line, with any selected code, or a JSON pointer in the explorer |

Lists of commands, branches, commits, uses, reviews and recent places find words in any order and leave out what follows a `!`. Tab moves from a query to the controls around it, and an arrow key returns to the results.

Both searches list what they have found while the spinner turns. In **All files**, or until the changes have been read, they look in the folder on disk. Ignored paths come after the project and are dimmed. In **Changes**, Ctrl+P finds added and deleted files even when you're reading an older version. Of files with the name you type, those you had open come first.

Paste a place into Ctrl+P the way an agent, a compiler or a web page printed it. It takes every form that [works as a link](#read-a-change), with or without quotes, plus the paths in a patch (`b/src/cart.rs`) and the address of a file on GitHub or GitLab. The line around a path may come along, as in `src/cart.ts(12,5): error TS2322`. If the path doesn't exist from the top of the project, Tercet looks for files whose path resembles it. A file that Git ignores opens as well, and so does an absolute path outside the project, read-only.

Type a whole name such as `addItem`, `addItem()` or `Cart::add` to go to its definition. Definitions follow the files. They are found in the text of the project's own code, so several can share a name. If nothing has the name, as with fields and local values, Enter searches the text for it.

Text search lists code first, then tests, then data and prose. It covers what the sidebar filter lists, so `src/ !test` in the filter leaves the tests out. The filter appears above the query, where × clears it. **Search in folder** on a folder's right-click menu sets the filter to that folder. In a comparison, search can use either version and stay within changed files, added lines or removed lines.

Find works the same in text, tables, the JSON explorer and Markdown previews. It starts from where you are, with the text you selected or else your last query. Its bar opens below the page, so what you are reading stays in place. Esc closes it, and F3 goes on from the last match. When the file changes, the matches follow without moving you.

More than 300 matching lines are grouped by file. Use F4 between files and F3 within one. Back returns to the position before the first result. Start a project search from Find to carry the query over.

Click the filename to copy its path. On Unix, copy a name containing invalid bytes or line breaks and paste the Git-quoted spelling directly into Ctrl+P.

## Edit a working file

**Typing saves immediately.** A vertical caret means you can type. Click in writable text, or press **Enter** to type at the marked reading position, for example a search result, a Find match or a change. Going to a line with Ctrl+G or Ctrl+P (`src/cart.rs:42`) places the caret at the start of its text. You can start typing before a large file has opened. Back and Forward can restore the caret when the text still matches.

**Tab** indents by the width the file already uses, with a tab if the lines around it do. With a selection it indents those lines, and **Shift+Tab** moves them back. Without a caret, Tab moves between controls. **Home** goes to the start of the text on a line, then to the start of the line. Without a selection, **Ctrl+C** copies the whole line and **Ctrl+X** cuts it. Paste it at the start of another line to put it above.

In Split, edit the right pane. In Unified, edit context and added lines. A selection crossing a deletion is read-only.

An underline marks a reading position or text you can't edit. You can navigate, select and copy from there. Clicking the sidebar stops typing and keeps the selection available to copy. Double-click selects a word. Triple-click or click a line number for a line. Drag to extend the selection. Other exact matches highlight as you scroll.

**Revert this change** in the context menu of a changed line, or in the commands (**F1**), puts the old lines back in place of the whole block that Alt+Down stops at. It is an edit like any other, available wherever you could type.

**Ctrl+Z** undoes an edit in the current file. **Ctrl+Shift+Z** or **Ctrl+Y** redoes it. You can visit other files and come back. Undo history is bounded, lives in memory and clears on checkout.

Agents can write to the rest of the file while you type, and undo keeps working. If they change one of the three lines above or below your caret, or the line itself, typing stops with a message and you continue from the updated text. There is no draft to recover. A file that another program keeps open for writing can't be saved. A program that writes back what it read before your edit overwrites what you typed.

Only writable UTF-8 working files up to 2 MiB, 50,000 lines and 128 KiB per line can be edited. Bytes that aren’t UTF-8 show as � and make a file read-only, as do links, Git metadata and previews. The byte-order mark and line endings are preserved.

Right-click a path for **Show in file manager**. **Open with default app** hands the actual working file to the associated program for supported documents, media, archives and design formats such as Excel and Blender. It doesn't export older revisions or archive entries. If Tercet is the default itself, another program listed for that type opens.

## Open a file

Open a file from your file manager or a terminal and it gets a window of its own, with the same viewers and editing but no file list or Git comparison. A file or folder dropped on a window or chosen with **Ctrl+O** opens there instead, and **Ctrl+Tab** goes back. [Two together](#two-files-or-two-folders) are compared. Of more, the first one opens. Dropping doesn't work on GNOME with Wayland.

A file of the project in that window stays in the project. You see its changes, or the file in **All files**. A snapshot gives way to the files on disk, and Back returns to it.

**Ctrl+O** and the command line also take a path with a position, such as `/work/shop/cart.rs:42:7` or `cart.ts(42,7)`.

**Open worktree** continues in the repository around the file, at the same line. Outside Git it's **Open folder**.

To follow a log of any size as it grows, press **Ctrl+End**. The view stays at the end until you move away from it.

Installing Tercet adds it to **Open with** and leaves your defaults alone. To change one, open such a file and choose **Make Tercet the default for .csv** from the menu beside the filename. Windows asks you to confirm in Settings, which needs the installed version. macOS can't pass files to Tercet from Finder yet. Use the terminal or drop the file on a window.

## Folders and worktrees

**Ctrl+O** lists recent folders, worktrees and hosted reviews. Search by name, branch, path or revision. **Ctrl+Tab** returns to the previous place in this window.

Start with `/`, `~/` or `./` to open something by its path. The list shows what is in that folder. **Tab** completes the selected name and goes into a folder. **Enter** opens a file, or the worktree around a folder. **Shift+Enter** browses exactly that folder without Git. Type a dot to list hidden names.

**Each place is open in one window at a time.** Opening a folder, file or review that another window is showing brings that window forward where you left it. A file and the worktree around it count as separate places. If the other window is on [another display](#run-on-a-server), such as the desktop you left before connecting with SSH, the place moves to you instead, and **Ctrl+Tab** over there takes it back.

Each worktree remembers its last comparison. **Keep this comparison in the menu** adds a range or commit to the top of that worktree's comparison menu, and branches in it continue to advance. **Pin to recent places** keeps the worktree at the top of the list. Click × or middle-click to remove an entry. **Ctrl+Shift+T** reopens the last one removed.

Click the branch beside the folder name or press **Ctrl+W**. Search by branch, the subject of its last commit or path. When you view another local branch, **On disk** names your actual checkout. **Ctrl+W**, then **Enter**, returns to its last working or staged comparison in this window.

| Action | What happens |
| --- | --- |
| Open | Enter an existing worktree, including its local edits. Back can recover the comparison you had open there |
| View | Read a local branch that has no worktree. Enter opens its committed changes without touching the checkout. Back returns |
| Switch… | Choose a worktree to check out that branch in. Shift+Enter opens the same confirmation |

Tercet checks the destination again before switching. It blocks tracked edits, locks, unfinished Git operations and detached work that needs saving. Untracked and ignored files can stay if Git can switch without overwriting them. Tercet never stashes your work.

When the worktree you're reading is deleted, its commits stay readable and **Open main worktree** appears at the bottom. The comparison continues by itself if the worktree is created again.

### Repositories inside a repository

A submodule, an agent's worktree or any other repository inside this one is a single entry in **Changes**. It names a commit, not the files in it. Click **Open repository** or press Enter to read those. A submodule opens from its recorded commit to what is there now, a new repository with its own last comparison. **Ctrl+Tab** returns. New commits in it show up here by themselves. Press Ctrl+R after other edits.

If Git won't read a repository, for example because it belongs to another user, Tercet shows Git's explanation and can still browse the files. In a partial clone, contents that were never downloaded are named with the `git fetch` command that gets them. Without them only identical files are paired as renames.

## Hosted reviews

Press **Ctrl+Shift+R** in a checkout and choose a remote. Look up a pull or merge request by number, including closed ones, choose a server branch or paste a full commit ID. You can also paste a link into **Ctrl+O** or pass it to the CLI.

```sh
tercet https://github.com/BurntSushi/ripgrep/pull/3672
```

A link to one commit in a review opens that commit. On github.com, gitlab.com and codeberg.org you can leave out `https://`, and a link to the project or its issues, comparisons and other pages lists its reviews and branches.

**Everything opens as a preview**, which never touches a worktree. Tercet reads committed files from a temporary Git repository. It copies the commits that a recent worktree of the same project already has and fetches the rest over HTTPS. The toolbar says when a review is a draft, merged or closed.

**Ctrl+Shift+G** starts with the review's description, followed by all of its commits. In the history of a branch or commit, **Load older history** fetches more into the preview. For the discussion and checks, choose **Open on GitHub**, GitLab or Forgejo in the comparison menu.

**Check out for review…** is in the same menu if a recent worktree belongs to the project. Use it to edit, build or ask a language server. It fetches missing objects into that clone and checks out the previewed commit with detached HEAD. Confirm an existing worktree or choose a separate directory. A worktree already at that commit opens without switching. The comparison still shows committed files. To make an edit, choose **Uncommitted changes** and use **Back to** in the comparison menu to return.

Open reviews and server branches are checked for changes every five minutes while you use the window, or on **Ctrl+R**. Merged and closed reviews are checked on Ctrl+R. A checkout stays put until you confirm **Update**. If the checkout moves independently, the saved review stays at its saved commit. Choose **Check out again…** to restore it. Use a full commit ID or **Copy permanent link** to share a fixed revision.

### Authentication and private instances

Public projects on github.com, gitlab.com and codeberg.org work with Git and curl. Without a login, GitHub allows 60 requests an hour. Opening a review takes two. For an unfamiliar host, select the provider. Tercet doesn't probe several services to guess it.

- **GitHub** and **GitLab** can use existing `gh` and `glab` logins. For your own server, use `gh auth login --hostname HOST` or `glab auth login --hostname HOST`.
- **Forgejo** uses your HTTPS Git credential helper. For private projects, give the helper a token that can read the repository and reviews. SSH access alone can't list reviews. No application registration is required.
- For installations under a path or on a custom port, use the HTTPS helper and curl. Check the installation path before connecting. For example, on `https://host/gitlab/group/project` enter `/gitlab` if that's where GitLab is installed. On the CLI add `--instance-path /gitlab`. A GitLab subgroup belongs to the project path.

## Language servers

Syntax highlighting works offline. In a long file it starts with the lines on screen, judging by their indentation, and corrects them once it has read the file from the top. **Ctrl+Shift+L** opens the language and viewer picker. Automatic goes by the name, then by a `#!` line or contents that are JSON, JSON Lines, XML or SVG. This includes Nix, WGSL, RPG, CL and `.env` files. Pick **Plain Text** to turn highlighting off or **Hex** to inspect bytes. In Hex, **Ctrl+F** finds text and bytes wherever they are in the file, also across rows. Pairs of digits such as `7F 45 4C 46` or `7f454c46` find those bytes as well as that text. In a regular expression, `\xFF` is a byte. The view menu also has an encoding override.

For type hovers, definitions and uses, install the appropriate server on PATH. Tercet also looks for programs in `~/.local/bin`, `~/.cargo/bin`, `~/go/bin`, `/usr/local/bin` and `/opt/homebrew/bin`, which a desktop may leave out of PATH. Use servers and projects you trust. Tercet doesn't install servers or look for executables inside the reviewed project.

| Language | Server |
| --- | --- |
| Rust | `rust-analyzer` |
| JavaScript, JSX, TypeScript, TSX | `tsrs`, `typescript-language-server` or `vtsls` |
| C, C++ | `clangd` |
| Go | `gopls` |
| Python | `basedpyright-langserver` |
| Nix | `nil` or `nixd` |

Opening a working file in Rust, JavaScript or TypeScript starts its server. In other languages, and in a commit, branch or snapshot, the first F12 or Shift+F12 does. Hovers appear from then on, and until then Ctrl+Shift+O goes by the syntax. A server stops ten minutes after its last use.

Tercet requests offline, locked Cargo metadata with build scripts, procedural macros and save checks disabled. Generated Rust types can be missing. It asks nil to skip flake downloads and input evaluation.

To override discovery, set an absolute executable path, for example `TERCET_LSP_RUST_ANALYZER`, `TERCET_LSP_TSRS`, `TERCET_LSP_TYPESCRIPT_LANGUAGE_SERVER` or `TERCET_LSP_NIL`. Tercet can also reuse Zed installations of rust-analyzer, vtsls and basedpyright.

A server reads the project on disk. In a commit, branch or snapshot it answers for each file that is the same there as in your working copy. Places in files that differ are marked **On disk** and open that way, and Back returns to the revision. Files that differ, the old side of a diff and files without a server use labelled text matches.

## File viewers

The menu beside the filename shows the active view. Use **Open as** for alternatives. **Alt+P** or the button beside the menu switches between the source and its preview at the same place. Whether a file opens as text or as a preview depends on its contents, not its name. HTML, Svelte and other components stay source, also around a single SVG. An SVG that can't be drawn opens as source, also in a comparison, and its preview says what's wrong. Any other file that can't be shown gives the reason, and **Alt+P** shows its source, or the bytes if it isn't text. If only one side fails, you can also open the other version on its own. Tercet doesn't download Git LFS objects for previews.

### Markdown

Markdown opens as source, where you can edit it. Press **Alt+P** or choose **Preview** to read it as a page, with tables, task lists, footnotes, alerts and highlighted code. Enter returns to the source of what you're reading.

A comparison shows both versions of each changed paragraph, list item, table row or line of code, with the words that differ marked. Alt+Down steps through them. Rewrapped lines and renumbered lists don't count, so check the source for those.

Click a link or a web address to follow it. Headings, web pages and files in the project work, and another Markdown file opens as a preview as well. Images come from the project, in the same revision as the text. Tercet never downloads one. An image on the web shows its description as a link instead. Common HTML is laid out and never runs. A `<placeholder>` stays as written. Previews are read-only and limited to 2 MiB per version.

### Terminal output and patches

A log that a program wrote for a terminal shows its colors instead of the escape codes. A progress bar that rewrote its line appears once, as it ended. Find, links and copying see the plain text. This is a read-only view. Pick **Plain Text** to see and edit what the file really contains.

A comparison starts with the codes, because a change of color alone would be invisible without them. So does a file over 64 MiB. Search for `ansi` in the picker to see either as **Terminal output**. Search across files also reads the codes.

Patches and `diff` code blocks color added and removed lines.

### JSON and schemas

Use **Formatted JSON** to read minified data. **F12** or **Explorer** takes you to the field at your reading position. Press F12 again to return to it in source or formatted text. A selected string reads as plain text with its line breaks, and a selection in it copies that text. Ctrl+F also takes a pointer like `/users/1/name`. Ctrl+Shift+C copies the pointer.

Records and other array items show their type, name and the start of their message, and fields that vary in the array where those don't tell them apart. An agent transcript reads as `user`, `assistant tool_use Bash` and so on. **Related values** lists the selected field in every record that has it, through nested arrays too. Ctrl+Up and Ctrl+Down step through that list.

**Changes only** keeps changed fields and their parents, and only changed related values. Alt+Down steps through changes. Object order, whitespace and comments don't count as field edits. Arrays and JSON Lines align on unique `id` values when possible, otherwise on items that are the same or more than half alike. What is left between those pairs by position if both sides have as many.

Hover over a field in a small file or select it in the explorer for schema help. A top-level `$schema` overrides the bundled associations for `package.json` and `tsconfig*.json`. Relative paths resolve in the same project and revision. For an HTTPS schema, inspect the address and choose **Load** in the explorer. Tercet follows internal references, skips external ones and shows descriptions, choices and deprecations. It doesn't validate the document.

### Compressed files and archives

Gzip, Zstandard, xz and bzip2 streams open read-only as their decoded contents, even without an extension. **Hex** shows decoded bytes and **Compressed bytes** shows the stored stream. An incomplete stream can leave readable pages with a warning. Expanded streams have a 1 GiB limit per version.

ZIP and tar open as a list, including JAR, DOCX, `.tar.gz`, `.tar.zst`, `.tar.xz` and `.tar.bz2`. Ctrl+F filters entries. Click or press Enter to go inside, including nested archives. Back restores your filter and position. Tercet doesn't extract entries into the project or follow member links. Encrypted entries can't be opened.

Comparison uses paths, sizes, CRC32, link targets and executable flags. Repacking or changing timestamps alone doesn't count. If only the version of a package's top folder changed, the list compares what's inside. Alt+Down follows changed entries. Ctrl+Enter inside a member returns to the outer list. Marking that list covers the whole archive.

### Tables

**CSV and TSV** open as a table for a single version. A comparison starts in source so quoting and separator changes stay visible. Choose **Table** to compare cells. Enter or double-click jumps to the field in source. Row numbers follow source lines, including embedded newlines. A file with more than 500,000 cells or 32 MiB shows its first rows, and the bar above says how many. Find covers only those, so search in **Source** for the rest. Files this large can't be compared as tables.

**Excel** workbooks (`.xlsx`, `.xlsm`, `.xltx` and `.xltm`) show saved values and formulas. Tercet neither calculates formulas nor runs macros. Use **Archive** to inspect styles, charts and other changed parts. A workbook can change with every cell value unchanged.

**SQLite** databases open by their contents, whatever the extension. **Schema** lists every table, view, index and trigger with its definition. Press Enter or double-click a row to open that table, or its definition to read all of it. The menu lists the tables as well. Hover over a column heading for its key and references. Large tables are read as you scroll. Views show at most 100,000 rows and stop after two seconds of computing.

Click a column heading to sort by it, again to put the largest values first and a third time for the original order. This works in every kind of table. In a CSV or Excel file the first row is the heading and stays at the top. Numbers come before text and empty cells last. The selected record stays selected when you sort, filter or go back, and when the file changes. If it's the first row, the first row stays selected instead. A database column with more than 512 MB shows only the first 256 rows of its order. Tables with changes in a comparison can't be sorted.

Underlined values refer to another table. Press Enter or **F12**, double-click or Ctrl+click one to go to its row, and **Alt+Left** to come back. If there is no such row, Tercet says so. **Shift+F12** goes the other way and shows the rows that refer to the selected one, as does Enter on a key that others refer to. If they are in several tables, choose one from the list.

Type an SQL condition into the field beside the table's name to show only the rows that meet it, such as `total > 100 AND status = 'open'`. Any condition that can follow `WHERE` works, including `LIKE` and subqueries on other tables. **Alt+F** starts from the value of the selected cell, so Enter shows the rows that share it, and typing replaces it. Enter applies the condition and Esc shows all rows again. If SQLite rejects it, its message appears beside the field and the rows stay as they were. Tables with changes in a comparison can't be filtered.

A comparison pairs rows by primary key and columns by name. Tables without a primary key are paired by their contents. Views aren't compared. Past 200,000 cells, a table lists only its changed rows. Tercet never writes to a database, runs its triggers or creates files beside it. While another program has the database open, its latest saved changes appear too. A database in Git or an archive can be up to 256 MiB.

Columns that are cut short share the spare width of the window, and columns of numbers align to the right. When you scroll sideways, the primary key or else the first column stays at the edge, unless it's too wide for that.

Hover over a value that is still cut short to read the start of it. In a database or Excel file, press Enter or double-click to open the whole value on its own. JSON is formatted and works in the explorer, images show as pictures and other binary data as Hex. Archives, video and audio also show as Hex. A changed value opens as a comparison of both versions. **Alt+Left** or **Ctrl+Enter** returns to its cell, and Alt+Down goes on to the next change in the table. The value stays read-only and in memory. If the file changes meanwhile, Tercet reads the same record again or says that it's gone.

Drag or hold Shift to select. Dragging past the edge scrolls. Click or drag row numbers to select whole rows. Ctrl+C copies tab-separated cells. Ctrl+F searches across sheets. Alt+Down steps through changed cells. Tercet can align records by a unique first column and match inserted columns by the surrounding headings. When that's ambiguous, check the source or worksheet addresses. Tables are read-only. Excel files are limited to 500,000 cells and 32 MiB per side.

### Images, PDFs, video and audio

Scroll to zoom, drag to move the image and double-click to fit. A reduced image shows the exact average of the light under each screen pixel, so fine text and patterns don't break up. An enlarged image keeps its pixels distinct. Compare versions **Side by side** or drag the **Wipe** divider. **Alt+S** switches between the two. Toggle between SVG and XML to inspect an illustration's source.

**Ctrl+C** copies the picture, which you can paste into a chat or an editor as PNG. In a comparison it takes the version under the pointer, and a border shows for a moment which one that was. SVG images and PDF pages come out 2048 pixels long, everything else with the pixels of the file or video frame. No file is written.

Two versions of an image with the same dimensions are compared pixel by pixel. Thin outlines show **where they differ**, in both versions and however small the place is, and the caption above says how many places there are or that both have the **same pixels**. **Alt+Down** zooms in on one after the other, leaving out any that fill most of the image, and then opens the next file. Double-click to see the whole image again. Differences as faint as the errors that AVIF and other lossy formats leave aren't outlined next to clearer ones. If there are no others, the image **differs faintly** and the outlines are gray. A strongly compressed JPEG can have clearer errors. SVG images aren't compared this way.

A **PDF** scrolls from page to page with the wheel, a drag, the arrow keys, Space, Page Up and Page Down. Ctrl and the wheel zoom. A comparison opens on the **first page that changed**. Alt+Down goes on to what differs further down on it, if that is out of view, and then to the next such page. Outlines show what differs on it, and the marks beside the scroll bar where such pages are. Pages that look the same stay next to each other when others are added or removed between them. If something else on every page moved, such as its number, all of them count as changed and are paired in order. A manual with a thousand pages takes a few seconds to compare. You can read on meanwhile.

Tercet itself reads PNG, JPEG, WebP, GIF, BMP, ICO, TIFF, TGA, QOI, Radiance HDR and binary PPM. AVIF, HEIC, JPEG XL, JPEG 2000, OpenEXR, DDS and PSD need FFmpeg, as video does, and what it supports differs between versions. The images before and after the current file are decoded in advance, so stepping through screenshots doesn't wait for them. Photos are turned the way the camera was held. HDR and OpenEXR images appear as on an ordinary screen, with everything brighter than white cut off. Animations show their first frame.

An image with a side longer than your graphics driver allows, often 16,384 pixels, or with more than 134 million pixels is **reduced** to a half, a third and so on. The size above it stays that of the file. Images that need more than 1 GiB to decode aren't shown.

Video uses your local [FFmpeg](https://ffmpeg.org/download.html). Put `ffmpeg` and `ffprobe` with `fd` input support on PATH. MP4, MOV, WebM, Matroska and AVI support depends on that installation's codecs.

Space plays or pauses. Left and Right step through preview frames. Hold Shift to skip five seconds. Both sides share a clock and the shorter clip holds its last frame. Tercet samples at a fixed rate up to 60 fps and scales large frames to fit 1920 × 1080 or the portrait equivalent. Use the original player to check frame timing and full resolution.

The slider beside the speaker sets the volume, as do Up and Down. When both versions have sound, you hear the new one. Click the speaker beside the other to switch without losing your place. Tercet doesn't mark where the sound of two videos differs. M mutes. On Linux, sound needs PulseAudio or PipeWire.

**Audio** files (MP3, AAC, M4A, FLAC, WAV, Ogg, Opus, AIFF and others) also use FFmpeg and show the shape of the sound. Click or drag to move through it. Left and Right skip five seconds, or half a minute with Shift. A comparison stacks both versions, colors the parts that differ and tells you when only the tags changed. Saving a file again in a lossy format changes all of it.

## Storage and network access

- **Kept on disk** · The user configuration file `tercet/places.json` holds recent and pinned paths, comparisons and hosted targets. `tercet/preferences.json` beside it holds [how you like to read](#read-a-change) and nothing about what you read. An empty `places.lock` coordinates saves of both between windows. The recent list holds up to 30 unpinned entries. Files opened on their own and [two compared paths](#two-files-or-two-folders) aren't listed. Review marks are in `tercet/marks` in the user state folder, or the local data folder on Windows and macOS. Each comparison has a file with its number of changes. Each mark holds the path and two hashes, one of the file and one of the change it was part of. Viewing a file records nothing. The 500 comparisons marked most recently are kept. If a file of marks is damaged, Tercet leaves it as it is and tells you that new marks won’t be saved. `tercet-windows` in the runtime folder, or the cache folder where there is none, has an empty file for each place you open. Its name is a hash.
- **While Tercet runs** · Files that are decompressed, converted from another encoding, read from Git or copied may be too large to handle in one piece. They stay in memory up to 256 MiB each. Larger ones use a file in the user cache folder that disappears when it is closed, even in a crash. On Windows and macOS, so do videos, images and archives that have to be read as a file. Folders named `tercet-…` in the system’s temporary folder hold copies of the Git index, the commits of a hosted preview and whatever language servers put there. They are removed after use. If Tercet was killed, the next window you open removes them.
- **Beyond Tercet** · The system may write memory to swap, or to a core dump if Tercet crashes. Git LFS copies a changed file into `.git/lfs` whenever Git compares it, as it does for `git status`. Language servers such as gopls, graphics drivers and clipboard managers keep caches of their own.
- **In memory** · Navigation, filters and undo steps last only while retained in the window. Returning to a review rechecks the files. A failed refresh leaves the previous view visible with a warning. Ctrl+R retries.
- **Network** · Local viewing needs no account. Hosted browsing contacts the selected service. Tercet stores no access tokens and posts no reviews. Opening JSON makes no schema requests. Loading an HTTPS schema uses curl without forge credentials and keeps the result in memory. Language servers, Git helpers and external applications have their own behavior.

## Run on a server

**Without a GPU** Tercet draws on the processor. Windows and macOS need nothing extra. A Linux desktop usually has what it needs. A bare server lacks the window libraries and Mesa's software driver. On Debian or Ubuntu:

```sh
sudo apt install libx11-xcb1 libxcursor1 libxi6 libxkbcommon-x11-0 mesa-vulkan-drivers
```

OpenGL is used when Vulkan is missing or can't draw on that display.

**To see the window** on another computer, use a remote desktop. `ssh -X server tercet .` also works, but only a local network is fast enough for it. Every frame waits for about twenty answers from your display before it is sent, so with 20 ms between the computers the window falls seconds behind while you scroll. From a Wayland desktop, `waypipe ssh server tercet .` should avoid that wait. It has not been tested with Tercet yet.

**File…** and **Folder…** need a file dialog, which a server rarely has. Without one, or over SSH, they list the current folder in **Ctrl+O** so you can [go on from there](#folders-and-worktrees).

## Build from source

Install rustup and your platform's build tools. The repository pins Rust. On Debian or Ubuntu install `build-essential pkg-config libdbus-1-dev libfontconfig1-dev libxkbcommon-dev libwayland-dev`.

```sh
cargo run --locked --release -- /path/to/project
cargo fmt --all --check
cargo clippy --locked --workspace --release --all-targets -- -D warnings
cargo test --locked --workspace --release
# Also exercise local clangd, rust-analyzer and TypeScript servers
cargo test --locked --workspace --release -- --include-ignored
```

See the [architecture guide](architecture.md) for module boundaries. Run `cargo test --locked -p tercet-repo` to test repository access independently of the desktop app.

On Linux, `./tools/install-desktop` builds Tercet and installs it for your user in `~/.local/bin` with a desktop entry. Run it again to update. Install `wl-clipboard` to copy pictures and large selections on Wayland. On macOS, add `/Applications/tercet.app/Contents/MacOS` to PATH to use an installed app from a terminal.

A manual [release workflow](https://github.com/JeremyMoeglich/tercet/actions/workflows/release.yml) run builds and tests packages without publishing. Pushing a `v` tag matching the version in `Cargo.toml` publishes the downloads and `SHA256SUMS` after verification.

## Credits

Tercet uses Noto Sans 2.015 (SIL Open Font License 1.1), Hack from egui and system fonts for fallback. On desktops that leave the title bar to programs, such as GNOME, [sctk-adwaita](https://github.com/PolyMeilex/sctk-adwaita) draws it and includes Cantarell (SIL Open Font License 1.1). Icons come from [Lucide](https://lucide.dev/) and [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) 5.40.0. Markdown is parsed by [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark). Highlighting uses syntect, [Oniguruma](https://github.com/kkos/oniguruma) and the definitions bundled with two-face. JSON uses [SchemaStore](https://github.com/SchemaStore/schemastore/tree/9953c64ebd074d60d5dd3305a9a41d18fb74dfb7/src/schemas/json) configuration schemas.

See `assets/LICENSE-*` and [Apache-2.0](../LICENSE-APACHE) in the source tree or `THIRD-PARTY.txt` in the distribution. To refresh the bundled icons or schemas, run `python3 tools/import-icons.py` or `python3 tools/import-schemas.py`. Neither importer runs at build time or launch.
