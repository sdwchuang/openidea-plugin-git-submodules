# Git Submodules for OpenIDEA

Shows every Git worktree of an open workspace — the super-project itself and
each submodule — with its branch, ahead/behind and dirty counts.

- **Status bar**: one item. Shows the repository holding the focused file, or the
  workspace summary when focus is elsewhere. While a scan runs it shows that scan
  instead (`⟳ 12/28`), so the plugin's real behaviour is visible.
- **Hover the item**: when the last scan ran, how long it took, how many
  worktrees `git status` answered for, and one line per repository.
- **Click the item**: the list of every repository, `Refresh now`, and
  `Fetch all`; picking a repository runs `git fetch --prune` on that one only.
- **Project tree**: each repository folder carries a counted state icon in place of
  the folder icon: a red circle with the count of commits behind, an amber one
  with the number of uncommitted files, a green one with the count ahead (behind
  wins over dirty, dirty over ahead; above nine the icon shows `9+`). A clean
  repository keeps its own folder icon. Hover it for the branch, the root and all
  three counts. The branch label beside the name is the IDE's own: a note set here
  is replaced by it, and the tree keeps one annotation per path, so a badge and an
  icon cannot both sit on the same folder — the number therefore rides inside the
  icon.
- **Commands**: `Git Submodules: Refresh`, `Fetch All`, `Fetch One Repository`.

## Requirements

- OpenIDEA 0.1.56 or later (plugin API 1.19).
- The `process:git` capability, approved when the plugin is enabled and pointed
  at your `git` executable. Without it the plugin still shows branches and
  ahead counts, but no behind/dirty counts and no fetch.

## Why the `process:git` capability

The plugin API reports a repository's branch and how far ahead it is, but not
how far behind, nor how many files are dirty. Those two numbers come from
`git status --porcelain=v2 --branch`; `Fetch All` and the per-repository menu
entry run `git fetch --prune`.

Both are read-only with respect to the working tree: `git fetch` updates
remote-tracking refs only, and every scan runs `git --no-optional-locks status`
so it never writes the index. Without the capability the plugin still shows
branches and ahead counts, and the fetch commands report that git is not
approved instead of running.

## Settings

| Key | Default | Meaning |
|---|---|---|
| `parallel` | 4 | Concurrent `git status` processes (1 = fully serial) |
| `includeUntracked` | false | Include untracked files in the dirty count |
| `minIntervalSeconds` | 60 | A VCS change waits for this long after the last scan |

The schedule is fixed by the manifest: every 10 minutes. A VCS change also asks
for a scan, but never more often than `minIntervalSeconds` — a workspace of two
dozen submodules reports changes faster than a scan finishes, and without the
floor the plugin would scan almost continuously. A change that arrives inside
the floor is remembered and runs on the next event or on the schedule. `Refresh`
always scans, and moving the focus between files never runs git: it only
re-renders the last scan.

## Notes and limits

- The dirty count excludes untracked files unless `includeUntracked` is on;
  scanning untracked directories is the slowest part of `git status` on a large
  checkout.
- The status bar item and the tree icons are written from the same scan, in the
  same call, so they always describe the same moment; the icon says which state
  and how many, the item and the menu list every repository.
- The scan is a background task and reports progress once per repository: in the
  status bar, in the tooltip and in the task list. With the default concurrency
  it takes a few seconds for two dozen repositories.
- A single-repository project shows that repository on its own (the IDE's own
  branch widget may sit beside it); a workspace shows the repository count and
  one line per repository.
- The IDE renders one annotation per path, and for a repository root it draws the
  branch itself; a note from a plugin loses to that, a badge does not. That is why
  the tree shows a badge rather than text like `dev ↓6 ✎2`.

## Build

```sh
openidea-plugin build   # or: cargo build --release --target wasm32-wasip2
```

Requires Rust 1.96+ with the `wasm32-wasip2` target. Load the folder with
`openidea-plugin link`, or produce a signed package with `openidea-plugin pack`.

## License

MIT.
