# Git Submodules for OpenIDEA

Shows every Git worktree of an open workspace — the super-project itself and
each submodule — with its branch, ahead/behind and dirty counts.

- **Status bar**: one item. Shows the repository holding the focused file, or the
  workspace summary when focus is elsewhere.
- **Click the item**: the list of every repository; picking one runs
  `git fetch --prune` on that repository only.
- **Project tree**: each repository folder carries a note such as `dev ↓6 ✎2`.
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

Refresh cadence is fixed by the manifest: every 10 minutes, on any VCS change,
and on demand. Moving the focus between files never runs git.

## Notes and limits

- The dirty count excludes untracked files unless `includeUntracked` is on;
  scanning untracked directories is the slowest part of `git status` on a large
  checkout.
- The scan is a background task and reports progress once per repository. With
  the default concurrency it takes a few seconds for two dozen repositories.
- A single-repository project shows that repository on its own (the IDE's own
  branch widget may sit beside it); a workspace shows the repository count and
  one line per repository.
- The IDE renders one annotation per path, so the project tree shows text rather
  than colour.

## Build

```sh
openidea-plugin build   # or: cargo build --release --target wasm32-wasip2
```

Requires Rust 1.96+ with the `wasm32-wasip2` target. Load the folder with
`openidea-plugin link`, or produce a signed package with `openidea-plugin pack`.

## License

MIT.
