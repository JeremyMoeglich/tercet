# Tercet guide

[Comparisons](#choose-a-comparison) · [Reading](#read-a-change) · [Search](#find-files-and-text) · [Editing](#edit-a-working-file) · [Files](#open-a-file) · [Worktrees](#folders-and-worktrees) · [SSH](#files-on-another-computer) · [Hosted reviews](#hosted-reviews) · [Languages](#language-servers) · [File viewers](#file-viewers) · [Passwords](#encrypted-files) · [Storage](#storage-and-network-access) · [Servers](#run-on-a-server) · [Build](#build-from-source)

Press **F1** to find any command by what it does, by its shortcut or by an alias such as `blame`. On macOS, use Command for Ctrl and Option for Alt, except for Ctrl+Tab. Full screen is Ctrl+Command+F there.

## Choose a comparison

Imagine editing a file, staging it and editing it again. The copy on disk, the one Git will commit and the last committed version can now all differ. The comparison menu at the top of the window tells you which two you're reading.

| What do you want to see? | Choose | Before | After |
| --- | --- | --- | --- |
| Everything I've done on this branch | Branch changes | Branch point | On disk |
| What differs from my last commit | Uncommitted changes | HEAD | On disk |
| What my next commit will contain | Staged changes | HEAD | Staged |
| What I've edited since staging | Unstaged changes | Staged | On disk |
| What one commit introduced | One commit… | First parent | Selected commit |
| Files at one revision | Browse a snapshot… | — | Branch, tag or commit |

**Watch for edits that cancel out.** Suppose you stage a debug print, then delete it from disk. The file may disappear from **Uncommitted changes** even though the next commit would include that print. Click **Review staged changes**, the partial staging count below the file list or **Staged version differs** to see it. You can read merge conflicts here and resolve them in your usual Git tools.

### How the branch point works

Tercet looks for the repository's default branch, or else `main` or `master`. It compares your branch with both the local and the last fetched copy and takes the later commit they share. It never fetches on its own. On the default branch itself, you see what you haven't pushed. Without a branch to compare with, you see uncommitted changes.

**Compare revisions…** lets you choose both ends. Pick the last commit to leave out, then the last one to include. Ctrl+D changes the start of an existing comparison and Ctrl+Shift+D its end.

- A **branch** as the start stands for the point where the other end split from it. To compare with the branch as it is now, choose the commit at its tip.
- A **branch** as the end follows new commits. Choose a commit to stay there.
- **Last fetched** lists the server's branches as this clone last saw them.

### Two files or two folders

`tercet old/ new/` compares two folders and `tercet yesterday.db game.db` two files, inside or outside Git. You can also drop two of them on a window, where the one written last counts as the newer. The newer side can be edited, and changes to either show up as they happen. Two folders read like a comparison in a repository, with search and review marks. If one of them is a repository, files that Git ignores are left out.

To use this from Git, run `git config --global difftool.tercet.cmd 'tercet "$LOCAL" "$REMOTE"'`. Then `git difftool -d -t tercet` opens all changed files together and `git difftool -y -t tercet` one after another.

### Command line

With no argument, Tercet opens the repository you are in or shows recent places. `tercet .` returns to this worktree's last comparison, and these options choose another one.

| Arguments after `tercet .` | Result |
| --- | --- |
| `--working`, `--staged` or `--unstaged` | Uncommitted, staged or unstaged changes |
| `--base main` | Everything since the split from local `main`, including edits on disk |
| `--target topic` | The commits on `topic` since its branch point |
| `--base HEAD~3 --target HEAD` | The last three commits together, without local edits |
| `--base main --target topic --direct` | The two branch tips compared directly |
| `--base v1.0 --staged` | A release tag compared with what is staged |
| `--commit HEAD~2` | Only that commit |
| `--snapshot origin/main` | The last fetched files of that branch |
| `--folder` | This directory without Git, even inside a larger worktree |
| `--inspect` | A summary of the changes in the terminal, without a window |

`tercet src/cart.rs:42:7` opens [one file](#open-a-file) at a line and column. With an option such as `--base main` it opens that place in the comparison, even if the file has since been deleted.

## Read a change

| Key | Action |
| --- | --- |
| Alt+Down / Alt+Up | Read on or back, through this file and then the next |
| Ctrl+Enter | Mark the file reviewed and open the next one |
| Ctrl+Shift+M | Mark or unmark it and stay |
| Alt+Page Down / Alt+Page Up | Next or previous file in the list |
| Alt+S | Unified or Split, for images Side by side or Wipe |
| Alt+C | Collapse unchanged sections |
| Alt+Z | Wrap long lines |
| Ctrl+Plus / Ctrl+Minus / Ctrl+0 | Larger, smaller or normal text and controls |

Keep pressing **Alt+Down** and you see every changed line. It turns the pages of a change longer than the window and reads new files from top to bottom. It passes over reviewed files, those outside the filter and those with nothing to read, which are empty, only moved or shown as bytes.

**Review marks** belong to one comparison or commit and survive a restart. A clock means that the file has changed since you marked it. If the reviewed contents return, so does the check. For uncommitted edits, that works until you close the window. After that, a file written again counts as changed. The check at the end of a folder's row marks every file listed under it, and while a filter is on, the menu beside it marks everything that matches. Click the reviewed count to hide finished files. If another program edits the file out of your sight, Ctrl+Enter shows you those edits before it marks the file.

**All files** lists the directory on disk, including what Git ignores. In a staged or historical comparison it is called **Snapshot** and lists the newer revision. The folder beside it opens the files on disk at the same passage.

On disk, a symbolic link shows the file it leads to, read-only. Click the target beside its name to go there and edit it. If the link itself changed, you see its old and new target instead.

The view menu, named for the current view at the right above the file, also offers either version on its own, whitespace and the minimap. Tercet remembers how you like to read. A choice applies everywhere, and new windows start with it.

### What the colors mean

**Red and green are what there is to read.** Lines are a quiet blue if they only repeat an edit made in four files or ten places, or if they moved without an edit on the way. Follow **Moved to** or **Moved from** to see the other end. Code that only changed its indentation, such as a block with a new `if` around it, says **Reindented**. Moves are found by a few distinctive lines, so check one that matters.

New code says **Same as** if it is a copy of ten or more lines elsewhere in the changed files. Imports, lists, comments and tests don't count.

Within a change, the words that differ are marked, even if a formatter wrapped the statement. Without marks, the lines were either rewritten or only laid out again. If a file was converted between LF and CRLF, a note says so and only its other edits show as changes.

### Large changes

Choose **Largest changes first** in the menu beside the path filter to start where the most happened. Code comes first, then tests, then data and prose, each with the most red and green on top.

When four or more files hold nothing but the same edit, such as a renamed import, they fold into one row at the end of the list, named after the edit: `index → program` or `+ timeout: null`. Hover to read it in full, click to list the files, or use the check to mark them all. In one of them, **Ctrl+Shift+Enter** marks them all and goes on. A file that later changes in another way leaves the row unreviewed.

### Look up code and come back

**F12** or Ctrl+click goes from a name to its definition, also from a comment, a document or a Markdown preview. On the definition itself it lists [the uses](#find-what-uses-a-name). **Alt+Left** or mouse Back returns to where you were, even if the code has moved since. **Alt+Right** goes forward. Right-click either arrow to choose a stop.

After a lookup from a change, press **Ctrl+Enter** or click the return arrow to go back without marking anything. **Alt+Down** continues from the change you left. To review the file you landed in instead, select it in **Changes**.

**Ctrl+Shift+O** lists the symbols of a file, the headings of a Markdown document or the files in a patch. In Rust, TypeScript and JavaScript, the function or type you are in stands beside the file name. Click it to go to its declaration, and again to list its uses.

Hold **Ctrl** over a web address or a path in any text to underline it, then click. A position such as `src/main.rs:12:5` or `guide.md#L12` leads to the line. A path is a link only if the file exists, in an older revision only if that revision has it. A folder outside the project opens as a place of its own, and **Ctrl+Tab** returns.

Files outside the project open read-only. Those in `node_modules` are inside it, so typing in a dependency changes it.

### Read commit by commit

**Ctrl+Shift+G** lists the commits of the comparison, or the history of what you are reading. In a comparison, the oldest one you haven't reviewed is selected. Press Enter to open it, or click one of its files to start there. **Ctrl+Enter** on the last file of a commit brings the list back with the next one selected. Click the comparison name in the toolbar to return to the whole.

If the change you are reading gets committed meanwhile, the commit appears beside **Committed** above the file. Click it to go on at the same place. Files you marked keep their marks if they were committed as they were.

The field above the list searches messages, authors, dates and commit IDs. From three characters on, it also finds the commits that **added or removed** that text, which tells you when a function appeared or disappeared.

**Ctrl+Shift+H** follows one file's history across renames. **Alt+H** shows the commit that last changed the current line.

### Find what uses a name

**Shift+F12** lists every use of a name, sorted by what the code does with it, with tests last. Type to narrow the list by function, path or code. `!test` leaves the tests out. **F4** steps through what is left.

- On a function, the list starts with its **Calls**. **As a value** covers places that hand it to other code. On a method of a trait, interface or base class, **Implemented** leads to each version of it.
- On a type, it starts where the type is **Constructed**, including by object literals that never name it. **Changed** and **Read** cover its fields, and a menu narrows the list to one field or variant. A trait starts with where it is **Implemented**.
- On a variable, it shows where it is changed and read.

In a comparison, **Modified** and **Added** mark the uses that the change reached. The others are the ones it left alone.

The list stays while you or an agent edit, even if you rename the definition first. Fix a use, press F4 and go on. **Shift+F12** on such a use brings the list back.

This works in Rust, TypeScript and JavaScript. Other languages with a [server](#language-servers) get a plain list. Two fields that share a name stay apart. A value changed through another name for it counts as read, and in TypeScript so does one changed by your own methods. An object that is never given the type's name, directly or by where it is passed, isn't listed as constructed.

## Find files and text

| Key | Action |
| --- | --- |
| Ctrl+P | Go to a file, a place such as `src/cart.rs:42`, or a definition by its name |
| Ctrl+Shift+F / F4 / Shift+F4 | Search in files / next result / previous result |
| Ctrl+F / F3 / Shift+F3 | Find in the file / next match / previous match |
| Alt+C / Alt+W / Alt+R | Match case / whole words / a regular expression, while typing what to find |
| Ctrl+G | Go to a line, `line:column`, a relative line like `+10` or an offset in Hex |
| Ctrl+L | Filter the sidebar. Try `src/ .rs !tests` or a rooted folder like `./src/` |
| Ctrl+Shift+E / Ctrl+B | Reveal the current file / toggle the sidebar |
| Ctrl+Shift+C | Copy the path and line, with any selected code |

**Go to file** takes a path the way an agent, a compiler or a web page printed it, such as `src/cart.ts(12,5): error TS2322`, `b/src/cart.rs` from a patch or a file's address on GitHub. If the path isn't there, you get files that resemble it. Files that Git ignores and absolute paths outside the project open as well.

Type a name such as `addItem` or `Cart::add` to go to its definition. It needs no language server and lists every definition with that name. If there is none, Enter searches the text.

**Filtering all files** goes down the folders level by level. What is near the top shows at once, and the rest joins below it while a line at the bottom says that the search goes on. A folder that matches by its name stays folded.

**Search in files** covers what the sidebar lists, so its filter `src/ !test` leaves the tests out here too. It appears above the query, where × clears it. **Search in folder** on a folder's right-click menu sets it for you. In a comparison, you can search either version, only changed files, or only added or removed lines. More than 300 matching lines are grouped by file. Then F4 goes from file to file and F3 through one. Back returns to where you were before the first result.

**Find** starts with the text you selected or else your last query. F3 goes on after Esc has closed the bar.

In lists of commands, branches, commits, uses, reviews and recent places, words match in any order and `!` leaves one out.

## Edit a working file

**Typing saves immediately.** Click in the text, or press **Enter** to type at the marked place, for example a search result or a change. **Ctrl+Z** undoes and **Ctrl+Shift+Z** or **Ctrl+Y** redoes, even after you have visited other files. Undo steps live in memory and end with the window or a checkout.

A vertical caret means you can type. An underline marks a place you are only reading. In Split, edit the right side. In Unified, edit unchanged and added lines.

**Tab** indents by the width the file already uses, and **Shift+Tab** moves the lines back. Without a selection, **Ctrl+C** and **Ctrl+X** take the whole line.

**Revert this change** in the right-click menu of a changed line puts the old lines back, as an edit you can undo. **Copy hunk as patch** in **F1** copies the same lines.

**Agents can write to the rest of the file while you type.** If they change your line or one of the three above or below, typing stops with a message and you continue from the updated text. There is no draft to recover. A program that saves what it read before your edit overwrites what you typed.

Files can be edited up to 2 MiB, 50,000 lines and 128 KiB per line. Links, Git metadata, previews and files in another encoding than UTF-8 are read-only. So is a UTF-8 file with damaged bytes, which show as �.

Right-click a path for **Show in file manager** and **Open with default app**. For an older version, an archive entry or a database value, use **Save a copy…** in **F1**. Pictures, PDFs, recordings and archive lists have it in their own menu too. If you close the window before a copy is complete, it stays open until then.

## Open a file

A file opened from your file manager or a terminal gets a window of its own, with the same viewers and editing but no file list or comparison. **Open worktree** continues in the repository around it at the same line. Outside Git it's **Open folder**. [F12](#look-up-code-and-come-back) needs one of them first.

Drop a file or folder on a window, or choose it with **Ctrl+O**, and it opens there. **Ctrl+Tab** goes back. A file of the project you have open stays in the project and shows its changes. [Two together](#two-files-or-two-folders) are compared. Dropping doesn't work on GNOME with Wayland.

Press **Ctrl+End** to follow a log as it grows. The view stays at the end until you move away.

Installing Tercet adds it to **Open with** and leaves your defaults alone. In Dolphin and on Windows, **Open in Tercet** is also in the right-click menu of every file and folder, and of the empty space in a folder. Windows 11 has it under **Show more options**, and its installer lets you leave it out. To change one, open such a file and choose **Make Tercet the default for .csv** from the view menu or **F1**. Windows asks you to confirm in Settings, which needs the installed version. macOS can't pass files to Tercet from Finder yet. Use the terminal or drop the file on a window.

## Folders and worktrees

**Ctrl+O** lists recent folders, worktrees and hosted reviews. Pin the ones you want at the top. Click × or middle-click to remove one, and **Ctrl+Shift+T** brings it back. **Ctrl+Tab** returns to the previous place in this window.

Start with `/`, `~/` or `./` to open something by its path. **Tab** completes the selected name and goes into a folder. **Enter** opens a file, or the worktree around a folder. **Shift+Enter** browses exactly that folder without Git. Type a dot to list hidden names.

**Each place is open in one window at a time.** Opening a folder, file or review that another window is showing brings that window forward. If it is on [another display](#run-on-a-server), such as the desktop you left before connecting with SSH, the place moves to you.

Each worktree remembers its last comparison. **Keep this comparison in the menu** adds a range or commit to its comparison menu. The branches in it keep following new commits.

Click the branch beside the folder name or press **Ctrl+W** to find a worktree or local branch by its name, path or last commit subject.

| Action | What happens |
| --- | --- |
| Open | Enter an existing worktree, including its local edits |
| View | Read a branch that has no worktree, without touching your checkout. **On disk** still names what is checked out |
| Switch… | Check out that branch in a worktree you choose, or in a new one. Shift+Enter does the same |

Tercet never stashes your work. It doesn't switch a worktree with tracked edits, a lock, an unfinished Git operation or commits that no branch holds. Untracked files can stay if Git wouldn't overwrite them.

When the worktree you're reading is deleted, its commits stay readable and **Open main worktree** appears at the bottom.

### Repositories inside a repository

A submodule, an agent's worktree or any other repository inside this one is a single entry in **Changes**, which names a commit and not the files in it. Press Enter or click **Open repository** to read those. A submodule opens with everything since its recorded commit. **Ctrl+Tab** returns.

## Files on another computer

```sh
tercet ssh://jeremy-pc/~/dev/shop --working
```

This opens a window here for files that stay there, such as those an agent is working on. Install the same version of Tercet on both computers. The connection is an ordinary SSH login, so names and keys from your SSH settings work and no port has to be opened. `ssh://me@host:2222/srv/shop` names a user and a port. In **Ctrl+O**, type `ssh://` to list the computers you know.

Git, searches, language servers and review marks run over there, and only what you look at is sent. A place that is open in a window on that computer moves to you. Point at the place name to see how much has arrived so far.

**Files over 1 MiB don't load by themselves.** You see how large they are and can download them, also in both versions. A download that you stop goes on where it was. Images in a document stop loading after 2 MiB.

**Long lists arrive in parts.** The first changes can be read while the others are still coming, and the list says how many there are. All files, also those of a revision, are listed folder by folder as you open them, up to 50,000 at once. A filter there lists the 1,000 matches nearest to the top.

If the connection is lost, you can go on reading what has already arrived. **Connect** or **Ctrl+R** logs in once more and then gets only what changed. Tercet never does that by itself.

Files there are read-only for now, and checking out a branch isn't possible. SSH asks for a password in the terminal you started Tercet from. Without one, it needs a key, an agent or a program for `SSH_ASKPASS`. To use another program than `ssh`, put its path into `TERCET_SSH`. Windows can't be the other computer yet.

## Hosted reviews

Press **Ctrl+Shift+R** in a checkout to find a pull or merge request, a server branch or a commit. Or paste its link into **Ctrl+O** or a terminal.

```sh
tercet https://github.com/BurntSushi/ripgrep/pull/3672
```

**Everything opens as a preview**, which never touches a worktree. Tercet fetches it over HTTPS into a temporary repository. **Ctrl+Shift+G** starts with the review's description, followed by its commits. For the discussion and checks, choose **Open on GitHub**, GitLab or Forgejo in the comparison menu.

**Check out for review…** is in the same menu if a recent worktree belongs to the project. It fetches into that clone and checks out the commit with detached HEAD, in a worktree you confirm or a new one, so you can build, edit and look up definitions. To see your edits, choose **Uncommitted changes**, and use **Back to** in the comparison menu to return to the review.

Open reviews and server branches are checked for changes every five minutes while you use the window, or on **Ctrl+R**. A checkout stays put until you confirm **Update**. If you move it yourself, the review stays at its commit and **Check out again…** restores it. To share a fixed revision, use **Copy permanent link**.

### Authentication and private instances

Public projects on github.com, gitlab.com and codeberg.org need no login. GitHub then allows 60 requests an hour, and opening a review takes two. For another host, select the provider.

- **GitHub** and **GitLab** use your `gh` and `glab` logins. For your own server, run `gh auth login --hostname HOST` or `glab auth login --hostname HOST`.
- **Forgejo** uses your HTTPS Git credential helper. For private projects, give it a token that can read the repository and reviews. SSH access alone can't list reviews.
- Installations under a path or on a custom port also use the credential helper. For GitLab at `https://host/gitlab`, enter `/gitlab` as the installation path, or add `--instance-path /gitlab` on the command line. A subgroup is not part of it.

## Language servers

Syntax highlighting works offline. **Ctrl+Shift+L** chooses another language or viewer. **Plain Text** turns highlighting off and **Hex** shows bytes. The view menu can also override the encoding.

For definitions, uses and type hovers, install the server on PATH or where its installer puts it, such as `~/.cargo/bin`. Tercet doesn't install servers.

| Language | Server |
| --- | --- |
| Rust | `rust-analyzer` |
| JavaScript, JSX, TypeScript, TSX | `tsrs`, `typescript-language-server` or `vtsls` |
| C, C++ | `clangd` |
| Go | `gopls` |
| Python | `basedpyright-langserver` |
| Nix | `nil` or `nixd` |

Opening a working file in Rust, JavaScript or TypeScript starts its server. Elsewhere, the first F12 or Shift+F12 does, and hovers appear from then on.

A server reads the project on disk. In an older revision it answers for each file that is the same there. Places in files that differ are marked **On disk** and open that way, and Back returns to the revision. Everything else uses labelled text matches, so check where they lead. In RPG, CL and DDS, F12 looks in the same procedure, then the program, then the files it opens.

nil skips flake downloads and input evaluation.

To choose the executable yourself, set a variable named after it to an absolute path, for example `TERCET_LSP_RUST_ANALYZER`. Tercet also finds the rust-analyzer, vtsls and basedpyright that Zed installed.

### What a project's code may do

Macros and build scripts are code of a project, and a language server needs to run them to know what they generate. The **shield** in the toolbar shows how much a project may do here. Tercet never asks. Click the shield to choose, for the project or any folder around it, or right-click a folder in the list.

- **Safe** runs nothing from the project. What its macros and build scripts generate is missing. Everything else works, and nothing is downloaded.
- **Sandboxed** runs them without network, your files or your logins. rust-analyzer downloads packages that are missing, also without your logins. This is the default where there is a sandbox.
- **Host** runs everything as in a terminal, with all that you can do. Git also runs filters that a repository names in its own configuration.

A folder without a level has that of the folder around it, which the menu outlines. One that you chose is filled, and clicking it again takes it back. A folder keeps its own level, also if it is in a project that allows more. A server reads all of a project at once, so the project then does no more than the strictest folder in it.

In a sandbox, a package that needs a login is missing until you have built the project once in a terminal. So is what a macro reads from a database on a server. What a terminal has compiled is used again. Nothing from a sandbox is used outside it. Its files are in `~/.cache/tercet`, `~/Library/Caches/tercet` on macOS or `%LOCALAPPDATA%\tercet` on Windows, and go when the server ends. It also ends when less than 5 GB is free on that disk.

| System | Sandbox |
| --- | --- |
| Linux 6.12 or newer | [Bubblewrap](https://github.com/containers/bubblewrap), usually the package `bubblewrap`. Ubuntu 24.04 and later need an AppArmor profile for it |
| macOS 15 or newer | Seatbelt, which comes with the system |
| Windows 11 24H2 with the update of August 2026, or newer | Process isolation, which comes with the system |

## File viewers

Images, databases and archives are recognized by their contents, whatever they are called. Other files go by their name, also with something added to it, as in `config.json.bak` or `server.log.1`. **Alt+P** or the button beside the view menu switches between a file's source and its preview at the same place. **Open as** in that menu lists the alternatives. If a file can't be shown, you see why, and Alt+P leads to its text or bytes. Buttons for the other version and for another try only appear if they can help.

**Right-click** a picture, page, glyph, cell, column heading, archive entry or JSON field for what you can do with it. In a comparison, that's the version under the pointer.

### Markdown

Markdown opens as source, where you can edit it. Press **Alt+P** to read it as a page and Enter to return to the source of what you're reading. Tercet never downloads an image, so one on the web shows its description as a link. HTML is laid out but never runs.

A comparison of two pages marks the words that differ, and Alt+Down steps through them. Rewrapped lines and renumbered lists don't count, so check the source for those.

### Terminal output and patches

A log written for a terminal shows its colors instead of the escape codes, and a progress bar appears once, as it ended. A comparison starts with the source, because the preview hides a change of color alone. Patches color added and removed lines.

### Formatted code and data

Minified files are readable as **Formatted**. That's in the view menu and **F1** for JSON, XML, CSS, SCSS, LESS, JavaScript, TypeScript, HTML, Vue and Svelte, and beside the view menu for XML and wherever a file has very long lines. You stay at the place you were reading, and comparisons work too, also of two files that are a single line each. The file itself never changes.

In JSON and XML, only the space between the parts changes. The others are laid out by [Oxc](https://oxc.rs), which also unifies quotes, semicolons and the spelling of numbers, so check such a detail in the source.

### JSON and schemas

**F12** goes from a place in the text to the same field in the **Explorer**, and back. In the explorer, Ctrl+F also takes a pointer like `/users/1/name`, and Ctrl+Shift+C copies one. Records are named by what tells them apart, so an agent transcript reads as `user`, `assistant tool_use Bash` and so on. **Related values** lists the selected field in every record that has it, and Ctrl+Up and Ctrl+Down step through them.

In a comparison, **Changes only** hides everything else. Object order, whitespace and comments don't count as changes. Records are paired by a unique `id`, or else by how alike they are.

Hover over a field or select it for help from the file's `$schema`. `package.json` and `tsconfig*.json` need none. A schema on the web loads only when you choose **Load** in the explorer. Documents aren't validated.

### Compressed files and archives

Gzip, Zstandard, xz and bzip2 files open read-only as their contents. **Compressed bytes** shows what is stored. An incomplete file shows what could be read, with a warning.

ZIP, 7z and tar open as a list, as do JAR, DOCX and other formats based on them. Press Enter to go inside, also in nested archives. Repacking an archive or changing its timestamps doesn't count as a change. If only the version in a package's top folder is new, the files in it are still compared. Ctrl+Enter inside an entry returns to the list, and marking the list covers the whole archive.

An entry of any size opens as text or Hex, and you can read its start while the rest is still unpacked. What doesn't fit in memory needs room on the disk with your cache folder. Tercet stops with a message before less than 1 GiB is left there.

A 7z file is often solid, which means that an entry can only be unpacked together with those before it. Opening one far inside can take a moment. What was passed on the way is kept while you read there, so going on is quick, also backwards. What comes after the open entry isn't unpacked before you get to it. If a damaged entry stops the ones after it, the message names it. Deflate64 and a few rare methods can't be read, and neither can an archive that would need more than a quarter of the free memory for its dictionary.

Disc images open the same way, with the files of ISO 9660, UDF and GameCube discs. If those are less than half of a large image, a line above the list says so. Hex shows everything.

From **GameCube and Wii games**, Tercet also reads Yaz0 compression, RARC archives, BTI and TPL textures and the banner of a disc, and with FFmpeg THP videos and AST, BRSTM and BFSTM sound. Models and the formats of a single game show as Hex.

### Bytes

Any file can be shown as **Hex**, whatever its size. A comparison puts the same offsets next to each other and marks each byte that changed, so after an inserted byte everything counts as changed.

- **Select bytes** by dragging over their digits or characters. **Ctrl+C** copies the side you dragged over, and dragging over the offsets copies whole rows. Double-clicking a character takes the text around it. The header says where the selection is and how long.
- **Read a number** by resting the pointer on the byte you clicked or on up to eight selected bytes. It shows the values in both byte orders, and for a change the old and the new one.
- **Follow an offset** by right-clicking it. If four bytes, or those selected, lead to a place in the file, the menu goes there. Alt+Left returns.
- **Ctrl+G** takes `0x200`, `512` or a distance such as `+0x10`. **Ctrl+F** finds text or bytes such as `7F 45`.

### Encrypted files

Open an entry of a ZIP or 7z, or a **PDF** that is encrypted, and Tercet says with what and asks for the password. After that it is like any other file, also in comparisons and nested archives. Two versions can have different passwords. If you don't know both, open the other one on its own. A PDF that anybody may read opens without asking. A 7z file can also hide the names of its entries. Then it asks before the list.

Each password is tried on everything encrypted in the same folder or review, and forgotten once you go to another place or close the window. It stays on this computer, also [over SSH](#files-on-another-computer), where files are decrypted here.

The list of a ZIP or 7z can tell which entries changed from their checksums. Newer encryption of a ZIP hides those. Then `?` marks the entries that need the password first.

These can't be opened, and Tercet names them: PKWARE's strong encryption, PDFs for the owners of certificates, password-protected Office documents, and RAR archives. An encrypted video or sound, and an image that needs FFmpeg, only open on Linux. Elsewhere they would have to be written to disk, so use **Save a copy…** there.

### Tables

**CSV, TSV, Excel** workbooks and **SQLite** databases open as tables, which are read-only. Tercet never runs a macro or trigger, never calculates a formula and never creates files beside a database. While another program uses the database, you see what it saved last.

A database starts with its **Schema**. Press Enter on a row to open that table, or the definition of anything else. In a CSV or Excel file, the first row is the heading. An orange `!` marks a row with more or fewer fields than most. Styles and charts of a workbook are under **Archive**.

A CSV file can be of any size, also in a comparison. While the rest of it is being read, columns in view keep their width. They make room for wider values once you scroll on.

- **Sort** by clicking a column heading, a second time for the largest values first and a third time for the original order. In a CSV file, sizes such as `2 KB`, hex addresses and versions sort by value.
- **Filter** by typing an SQL condition into **Rows where…**, such as `total > 100 AND status = 'open'`, and pressing Enter. **Alt+F** starts from the value of the selected cell. Esc shows all rows again. In a CSV or Excel file, a column without a heading goes by its letter and an empty cell is `NULL`. In a database, subqueries can use other tables.
- **Follow a reference** by pressing Enter or **F12** on an underlined value, which leads to its row in the other table. **Shift+F12** goes the other way and shows the rows that refer to the selected one. **Alt+Left** returns.
- **Read a whole row** by double-clicking its number. It opens as JSON. **Alt+Page Down** and **Alt+Page Up** go on to the next and previous row shown. **Ctrl+Enter** returns to the table.
- **Read a value** that is cut short by pressing Enter on it. JSON is formatted and images show as pictures. In a CSV file, Enter goes to the field in the source instead.
- **Copy whole rows** by selecting their numbers. **Ctrl+C** then includes the column names. Ctrl+F searches all sheets.

A comparison of CSV files starts in the source, where quotes and separators count too. Choose **Table** to compare cells. A database pairs rows by primary key, or else by their contents. Its views aren't compared. Other tables are paired by a first column of unique values and by their headings. If those are ambiguous, check the source. A table with changes can't be sorted or filtered.

### Images and PDFs

Scroll to zoom, drag to move and double-click to fit. **Ctrl+C** copies the picture, in a comparison the version under the pointer. On Wayland this needs `wl-clipboard`, as large selections of text do.

**F11** shows an image or a video in full screen. So does double-clicking one that already fits. Both versions of a comparison stay next to each other, and the keys for the next change or file go on working. The controls go away when nothing moves and come back with the pointer. Esc leaves.

Compare versions **Side by side** or drag the **Wipe** divider. Outlines show **where two images differ**, however small the place, and **Alt+Down** zooms in on one after the other. If one version was cropped or extended, both are aligned first. Resized and SVG images aren't compared. Gray outlines are faint differences, which saving a JPEG again can cause. They aren't shown next to clearer ones.

A comparison of two **PDFs** opens on the first page that changed, and Alt+Down goes on to the next. Pages that look the same stay next to each other when others are added or removed. If something else on every page moved, such as its number, all of them count as changed. The wheel scrolls through a PDF and zooms with Ctrl.

Drag over the **text of a PDF** to select it, also across pages. Double-click for a word and three times for a line. Ctrl+C copies it, and **Ctrl+F** finds text in all pages, even if it goes on in the next line. In a comparison it also finds what only the older version says. A scan only has text if a program has recognized it and saved it with the page. Drag anywhere else to move the page.

**SVG** drawings and PDFs stay sharp however far you zoom in. Turn on **Pixels** to see an SVG in the pixels that it has at its own size, such as an icon in 24 × 24.

AVIF, HEIC, JPEG XL, JPEG 2000, OpenEXR, DDS and PSD images need FFmpeg, as do animations. Very large images are shown at a reduced size.

### Fonts

**TTF, OTF, TTC, WOFF and WOFF2** fonts open with a line of text and all of their glyphs. Type into the field at the top to see your own text. Ctrl and the wheel change its size, and that of the glyphs. Nothing is installed.

A **variable font** has a slider for each of its axes, and everything below follows while you drag. Double-click one to go back to its usual value. The menu beside the size lists the styles that the font has names for, and another one chooses between the fonts of a collection.

**Ctrl+F** finds a glyph by its character, its code such as `U+E001` or its name. Click one to select it, and **Ctrl+C** copies its character. Arrow keys go on to the glyphs around it.

A comparison starts with the glyphs that differ, and **Alt+Down** goes from one to the next. Those of a variable font are compared wherever its designer drew them. Other tables that changed, such as those for kerning, are named above the text. What they do shows in the text itself. Hinting isn't shown, and neither are the colors of fonts that only have them as SVG.

### Video and audio

Both use your local [FFmpeg](https://ffmpeg.org/download.html). Put `ffmpeg` and `ffprobe` with `fd` input support on PATH. What opens depends on that installation.

Space plays or pauses, and Left and Right step through frames. With Shift they skip five seconds. Up and Down set the volume and M mutes. Two versions play together. You hear the new one until you click the speaker beside the other. Tercet doesn't mark where the sound of two videos differs. Playback is limited to 60 frames a second and 1920 × 1080 pixels, so check timing and detail in another player.

An audio file shows the shape of its sound. Left and Right skip five seconds, or half a minute with Shift. A comparison colors the parts that differ and tells you when only the tags changed. Saving a file again in a lossy format changes all of it. On Linux, sound needs PulseAudio or PipeWire.

## Storage and network access

- **Kept on disk** · The user configuration file `tercet/places.json` holds recent and pinned paths, comparisons and hosted targets. `tercet/preferences.json` beside it holds how you like to read and nothing about what you read: Unified or Split and where the page is divided, Side by side or Wipe, wrapping, whitespace, the minimap, collapsed sections, the order of changes, text size, the size of text in fonts, sidebar width, image background and sound volume. `tercet/levels.json` has the folders with a [level](#what-a-projects-code-may-do) of their own. An empty `places.lock` coordinates saves of all three between windows. The recent list holds up to 30 unpinned entries. Files opened on their own and [two compared paths](#two-files-or-two-folders) aren't listed. Review marks are in `tercet/marks` in the user state folder, or the local data folder on Windows and macOS. Each comparison has a file with its number of changes. Each mark holds the path and two hashes, one of the IDs that Git gave the versions compared and one of the size and time of the file on disk. What a file says is never stored, not even as a hash, which could be used to guess a password in it. Viewing a file records nothing. The 500 comparisons marked most recently are kept. If a file of marks is damaged, Tercet leaves it as it is and tells you that new marks won't be saved.
- **While Tercet runs** · `tercet-windows` in the runtime folder, or the cache folder where there is none, has an empty file for each place you open. Its name is a hash. To show something in a window that is already open, its path and comparison are written there until that window has read them. Files that are decompressed, converted from another encoding, read from Git or downloaded over SSH may be too large to handle in one piece, and so may the order of a CSV file that you sort or filter. They stay in memory up to 256 MiB each. Larger ones use a file in the user cache folder that disappears when it is closed, even in a crash. On Windows and macOS, so do videos, images and archives that have to be read as a file. Nothing that was encrypted is ever written there, whatever its size. Folders named `tercet-…` in the system's temporary folder hold copies of the Git index, the commits of a hosted preview and whatever language servers put there. They are removed after use. If Tercet was killed, the next window you open removes them. An edit, or a copy you save, is first written to a temporary file in the same folder. That file stays only if two programs changed the edited one at the same moment, and a message names it.
- **Beyond Tercet** · The system may write memory, including passwords and what they opened, to swap, or to a core dump if Tercet crashes. Git LFS copies a changed file into `.git/lfs` whenever Git compares it, as it does for `git status`. Language servers such as gopls, graphics drivers and clipboard managers keep caches of their own.
- **In memory** · Navigation, filters, undo steps and passwords are gone when you close the window.
- **Over SSH** · What you open from another computer stays in memory here, as described above. That computer keeps the review marks and nothing else.
- **Programs of a repository** · A repository can name programs in its own `.git/config`, such as filters, hooks and credential helpers. Tercet only runs those on the level [Host](#what-a-projects-code-may-do), and hooks never. What you configured for all repositories still applies, and so do Git LFS and git-crypt. Otherwise, a file that needs such a filter shows as changed.
- **Network** · Local viewing needs no account. Hosted browsing contacts the selected service. Tercet stores no access tokens and posts no reviews. Opening JSON makes no schema requests. Loading an HTTPS schema uses curl without forge credentials and keeps the result in memory. Language servers, Git helpers and external applications have their own behavior.

## Run on a server

**Without a GPU** Tercet draws on the processor. A bare Linux server also lacks the window libraries and Mesa's software driver. On Debian or Ubuntu:

```sh
sudo apt install libx11-xcb1 libxcursor1 libxi6 libxkbcommon-x11-0 mesa-vulkan-drivers
```

OpenGL is used when Vulkan is missing or can't draw on that display.

**From another computer**, [open the files over SSH](#files-on-another-computer). Then the server needs neither a GPU nor window libraries.

Without a file dialog, or over SSH, **File…** and **Folder…** list the current folder in **Ctrl+O**.

## Build from source

Install rustup and your platform's build tools. The repository pins Rust. On Debian or Ubuntu install `build-essential pkg-config libdbus-1-dev libfontconfig1-dev libxkbcommon-dev libwayland-dev`. On Windows, run `git config --global core.longpaths true` first, as a dependency has long paths.

```sh
cargo run --locked --release -- /path/to/project
cargo fmt --all --check
cargo clippy --locked --workspace --release --all-targets -- -D warnings
cargo test --locked --workspace --release
# Also exercise local clangd, rust-analyzer and TypeScript servers
cargo test --locked --workspace --release -- --include-ignored
```

See the [architecture guide](architecture.md) for module boundaries. Run `cargo test --locked -p tercet-repo` to test repository access independently of the desktop app.

On Linux, `./tools/install-desktop` builds Tercet and installs it for your user in `~/.local/bin` with a desktop entry. Run it again to update. On macOS, add `/Applications/tercet.app/Contents/MacOS` to PATH to use an installed app from a terminal.

A manual [release workflow](https://github.com/JeremyMoeglich/tercet/actions/workflows/release.yml) run builds and tests packages without publishing. Pushing a `v` tag matching the version in `Cargo.toml` publishes the downloads and `SHA256SUMS` after verification.

## Credits

Tercet uses Noto Sans 2.015 (SIL Open Font License 1.1), Hack from egui and system fonts for fallback. Icons come from [Lucide](https://lucide.dev/) and [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) 5.40.0. Markdown is parsed by [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark). Highlighting uses syntect, [Oniguruma](https://github.com/kkos/oniguruma) and the definitions bundled with two-face. JSON uses [SchemaStore](https://github.com/SchemaStore/schemastore/tree/9953c64ebd074d60d5dd3305a9a41d18fb74dfb7/src/schemas/json) configuration schemas.

See `assets/LICENSE-*` and [Apache-2.0](../LICENSE-APACHE) in the source tree or `THIRD-PARTY.txt` in the distribution. To refresh the bundled icons or schemas, run `python3 tools/import-icons.py` or `python3 tools/import-schemas.py`. Neither importer runs at build time or launch.
