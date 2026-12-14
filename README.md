# Git Submodules for OpenIDEA

**One glance tells you which repository needs a pull, a push or a commit — for every
worktree in the workspace, not just the project root.**

![The project tree: each submodule carries its branch and counts, e.g. dev down 1](docs/tree.png)

The IDE's own git widget follows one repository. A workspace of submodules is a dozen
repositories that each drift on their own, and finding out which one wants attention
means opening a dozen terminals. This plugin answers it in the tree you already have
open.

## What you get

| Where | What |
|---|---|
| **Project tree** | `dev ↓1` right after each repository folder: branch, commits behind, commits ahead, changed files |
| **Status bar** | the repository of the file you are in (`core-api dev ↓2 ✎4`); the workspace summary when focus is elsewhere |
| **Click the item** | every repository, then `git fetch --prune` on the one you pick |
| **While scanning** | the item shows its progress (`⟳ 12/28`), so a background scan is never a mystery |
| **Tooltip** | when the last scan ran, how long it took, and how many worktrees `git status` answered for |

## Requirements

- OpenIDEA 0.1.56 or later (plugin API 1.19).
- The `process:git` capability, approved when the plugin is enabled and pointed at
  your `git` executable. Without it the plugin still shows branches and ahead counts,
  but no behind/dirty counts and no fetch.

### One setting to turn off (0.1.60 and later)

The IDE can also write a repository root's branch into the same slot this plugin uses.
Settings › **Version Control** › **Git** › turn off **"Show the current branch beside
repository roots in the Project view"**. The note carries the branch itself, so nothing
is lost — you trade a bare `dev` for `dev ↓1 ✎4`.

> Screenshots do not render inside the plugin page (the IDE blocks external resources in
> it), so the picture above is visible on GitHub.

## Why the `process:git` capability

The plugin API reports a repository's branch and how far ahead it is, but not how far
behind, nor how many files are dirty. Those two numbers come from
`git status --porcelain=v2 --branch`; `Fetch All` and the per-repository menu entry run
`git fetch --prune`.

Both are read-only with respect to the working tree: `git fetch` updates
remote-tracking refs only, and every scan runs `git --no-optional-locks status` so it
never writes the index. Without the capability the plugin still shows branches and
ahead counts, and the fetch commands report that git is not approved instead of running.

## Settings

| Key | Default | Meaning |
|---|---|---|
| `parallel` | 4 | Concurrent `git status` processes (1 = fully serial) |
| `includeUntracked` | false | Include untracked files in the changed count |
| `minIntervalSeconds` | 60 | A VCS change waits for this long after the last scan |

The schedule is fixed by the manifest: every 10 minutes. A VCS change also asks for a
scan, but never more often than `minIntervalSeconds` — a workspace of two dozen
submodules reports changes faster than a scan finishes, and without the floor the plugin
would scan almost continuously. A change that arrives inside the floor is remembered and
runs on the next event or on the schedule. `Refresh` always scans, and moving the focus
between files never runs git: it only re-renders the last scan.

## Notes and limits

- The changed count excludes untracked files unless `includeUntracked` is on; scanning
  untracked directories is the slowest part of `git status` on a large checkout.
- The tree, the status bar item and the menu are written from the same scan, in the same
  call, so they always describe the same moment.
- The scan is a background task and reports progress once per repository. With the
  default concurrency it takes a few seconds for two dozen repositories.
- A single-repository project shows that repository on its own; a workspace shows the
  summary in the status bar and one note per folder.

## Build

```sh
openidea-plugin build   # or: cargo build --release --target wasm32-wasip2
```

Requires Rust 1.96+ with the `wasm32-wasip2` target. Load the folder with
`openidea-plugin link`, or produce a signed package with `openidea-plugin pack`.

## License

This plugin is MIT licensed. The WebAssembly component it ships is built with the
vendored OpenIDEA plugin SDK (`sdk/openidea-plugin`), which is Apache-2.0 licensed;
the package's `LICENSE` file carries that license text and the SDK's `NOTICE`, as
section 4 of the Apache License requires for a distributed work.
