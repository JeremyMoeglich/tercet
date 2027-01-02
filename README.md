# Tercet

Tercet is a native file viewer for reviewing Git changes on Linux, Windows and macOS. See everything since your branch split from the base, including uncommitted edits. Read each diff in the full file, follow a call to its definition and press Back to return to the call. Tercet also opens almost any file on its own, from JSON, spreadsheets and SQLite databases to images, fonts, PDFs, video and archives.

![Tercet showing a TypeScript diff on the free-shipping branch, with two of eleven files reviewed](docs/review.png)

## Install

[Download a release](https://github.com/JeremyMoeglich/tercet/releases) or [build from source](docs/guide.md#build-from-source). Tercet uses a GPU if there is one and works without. Install Git on your PATH for comparisons. You can browse a folder without Git.

- **Linux** · Extract the x64 or ARM64 tarball. Run `./tercet` or use `./install.sh` for a desktop entry and a binary in `~/.local/bin`. Requires glibc 2.34 (Ubuntu 22.04, Debian 12, RHEL 9 or newer), Vulkan or OpenGL, and Wayland or X11. [A server without a GPU](docs/guide.md#run-on-a-server) may need a few packages.
- **Windows** · Run the x64 installer or extract the portable ZIP and open `tercet.exe`. Requires DirectX 12 or Vulkan. SmartScreen may flag the unsigned build.
- **macOS** · Extract the universal ZIP and drag `tercet.app` to Applications. Requires Metal. Gatekeeper may block the unnotarized build.

## Review a change

Drop a file or directory on the window, or press Ctrl+O to open one or paste a pull request link. You can also start in a terminal.

```sh
tercet .                       # Reopen this worktree's last comparison
tercet . --staged              # See what a commit would record
tercet . --commit HEAD         # Inspect the latest commit
tercet . --target feature      # Read a local branch without checking it out
tercet --folder ./assets       # Browse a directory on disk
tercet prices.csv              # Open one file in its own window
tercet old/ new/               # Compare two folders, or two files, outside Git
tercet ssh://pc/~/dev/shop     # Review what is on another computer
```

1. **Pick a comparison.** Start with **Branch changes**, or choose **Uncommitted**, **Staged** or **Unstaged**. Ctrl+W lists worktrees and local branches. Ctrl+Shift+R opens GitHub, GitLab and Forgejo reviews.
2. **Read the diff.** Keep pressing Alt+Down to read every change. Red and green are what there is to read. Code that only moved and edits that many files repeat stay a quiet blue. Alt+S switches between unified and split views. F12 follows a definition and Alt+Left takes you back. Ctrl+P finds a file.
3. **Keep your place.** Ctrl+Enter marks a file reviewed and moves on. After a lookup, it first takes you back to the change. Marks stay on this computer.

**Typing in a working file saves directly to disk.** Click in the text to edit. Ctrl+Z undoes an edit. Snapshots, staged content and hosted reviews are read-only. Viewing a branch leaves your checkout alone. **Switch…** and **Check out for review** ask where to change files before proceeding.

**Open projects you don't trust.** What their macros and build scripts generate is there, and that code runs in a [sandbox](docs/guide.md#what-a-projects-code-may-do) without network, your files or your logins. Click the shield to allow more or less.

Use F1 to find commands and shortcuts. On macOS, use Command for Ctrl and Option for Alt.

The [guide](docs/guide.md) covers [comparisons](docs/guide.md#choose-a-comparison), [private servers](docs/guide.md#hosted-reviews), [other computers](docs/guide.md#files-on-another-computer), [language servers](docs/guide.md#language-servers), [file viewers](docs/guide.md#file-viewers) and [what Tercet stores and sends](docs/guide.md#storage-and-network-access).

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). See [credits](docs/guide.md#credits).
