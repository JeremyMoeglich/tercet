# Bough

A native, read-only Git review window for Linux. It uses Vulkan through wgpu, with Vello for SVGs and the icon atlas. It requires a hardware Vulkan adapter, a Wayland or X11 session, and recent Git. Git operations, syntax highlighting, text comparison and image decoding run on worker threads. No webview, account, or remote service is required.

## Run

```sh
~/dev/bough/bough ~/dev/example-project
~/dev/bough/bough . --base main
~/dev/bough/bough . --base HEAD~5 --target HEAD
~/dev/bough/bough . --base HEAD --direct
```

With no path, Bough opens the current repository or prompts for a directory. The launcher builds a missing release binary. Rebuild after source edits with `cargo build --release --locked` in the project directory. Rust 1.95 or later is required to build.

The default live comparison starts at the merge base of HEAD and the first available ref among main, master, origin/HEAD and HEAD. It includes committed, staged, unstaged and untracked changes in the net diff. A pair of CLI revisions uses direct comparison. The comparison dialog lets you choose either mode. A blank target selects the working tree. Successful changes from the dialog are remembered per worktree in `$XDG_CONFIG_HOME/bough/reviews.json` (normally under `~/.config`).

## Controls

| Key | Action |
| --- | --- |
| Ctrl+O | Open a repository by directory |
| Ctrl+W | Switch between existing worktrees without changing their checkouts |
| Ctrl+D | Choose a base and target revision |
| Ctrl+L | Filter the current tree by a case-insensitive substring of a file, folder or path |
| Escape | Close a picker, close in-file find, or clear the tree filter |
| Ctrl+P | Fuzzy file search across the target, with an optional `:line` |
| Ctrl+Shift+F | Search target file contents, with optional fuzzy matching |
| Ctrl+F | Find in the open diff. Enter advances and Shift+Enter goes back |
| Ctrl+click or F12 | Jump to a symbol definition |
| Alt+Left | Go back to the previous file or location |
| Alt+Up / Alt+Down | Previous or next change in this file |
| Ctrl+R | Refresh the comparison |

Choose **Changes** or **All files** above the filter. All files keeps deleted paths visible for review. The icon on the left identifies the file type. The right edge shows counts and Git status. Click the path above the diff to copy it, or right-click a source line to copy its text.

Each view contains a single file. Switch between unified and split views for text. For PNG, JPEG, WebP, GIF, BMP, ICO or SVG, choose side by side or drag the wipe divider. SVG also has a source toggle. Vello has incomplete support for SVG masks, complex clipping, embedded images, filters and patterns.

## Navigation

The live side starts a local language server on demand for Rust, C/C++, JS/TS, Python or Go. Bough uses rust-analyzer, clangd, typescript-language-server, basedpyright-langserver or gopls. It can reuse local Zed installations of rust-analyzer, vtsls and basedpyright. To select a specific executable set e.g. `BOUGH_LSP_RUST_ANALYZER` or `BOUGH_LSP_TYPESCRIPT_LANGUAGE_SERVER`. Use trusted projects and servers.

Historical revisions and failed server lookups use a declaration search in the relevant Git snapshot. These matches can be ambiguous. No checkout or temporary worktree is created. File search returns up to 200 paths. Content search returns up to 300 matches, with fuzzy mode ranking up to 3,000 matching lines.

## Large repositories

- The tree and code panes only draw visible rows. Live mode coalesces inotify events in known project and Git directories. Use Ctrl+R for missed events, including files added under previously empty unwatched paths.
- Working-tree rename detection uses a private temporary index with intent-to-add entries. Above 4,096 untracked paths, or if preparing the index fails, new files are listed separately. A move can then appear as deletion and addition. Inexact rename detection is limited to 250 candidates.
- Mark generated paths in `.gitattributes` with `linguist-generated=true` or `generated`. Their counts are deferred. Above 5,000 changes the same applies to extensions occurring over 1,000 times. If over 5,000 candidates remain, the automatic counts are skipped. The totals cover counted files only.
- Files over 4 MiB require an explicit load. Review is capped at 64 MiB per side and a million combined text lines. Lines display up to 16 KiB. Paths and source text must be UTF-8.
- `./bough /path/to/repo --inspect` measures Git listing, tree construction, and line counts without opening the window.

## Development

```sh
cargo fmt --check
cargo clippy --release --all-targets -- -D warnings
cargo test --release
# Includes the local clangd, rust-analyzer and TypeScript integration tests
cargo test --release -- --include-ignored
```

Controls and status icons use [Lucide](https://lucide.dev/) under the [Lucide and Feather licenses](assets/LICENSE-Lucide). File types use [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme) 5.40.0 under its [MIT license](assets/LICENSE-Material). The checked-in bundle contains only SVG data and file associations. Run `python3 tools/import-icons.py` to recreate it from the pinned, checksum-verified npm archive. Neither builds nor launches need the importer.
