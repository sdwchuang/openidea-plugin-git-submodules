//! Git Submodules for OpenIDEA: every Git worktree of an open workspace — the
//! super-project's own repository and each submodule — in one status bar item
//! and as a note after each folder in the project tree.
//!
//! The IDE exposes one project per window, but `vcs::roots` lists every mapped
//! worktree inside it and `vcs::repository_at` answers the innermost one for a
//! path, so submodules are reachable without opening them as projects. The
//! repository info carries no behind/dirty counts, so `git status` fills them
//! in when the `process:git` capability is granted; without it the plugin still
//! shows branches and ahead counts.
//!
//! Plain single-repository projects are left to the IDE's own branch widget:
//! the plugin only speaks when the workspace holds more than one repository.

use std::collections::HashMap;

use openidea_plugin::host::{self, storage};
use openidea_plugin::{
    Error, Event, Invocation, LogLevel, NotificationLevel, Plugin, Project, StatusItem,
    StatusMenuEntry, register_plugin,
};

const ITEM: &str = "repos";
/// Status bar menus hold at most 64 entries.
const MENU_LIMIT: usize = 62;
/// Settings keys (see `settings.schema.json`).
const SETTING_PARALLEL: &str = "parallel";
const SETTING_UNTRACKED: &str = "includeUntracked";
const DEFAULT_PARALLEL: u32 = 4;

#[derive(Default)]
pub struct GitSubmodules {
    /// The last scan of each open project, keyed by project root. Two windows
    /// keep their own repositories instead of overwriting each other.
    scans: HashMap<String, Vec<Repo>>,
    /// Whether the global status item that earlier versions set was removed.
    legacy_item_cleared: bool,
}

/// One repository of the project: the super-project itself or a submodule.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Repo {
    name: String,
    /// The worktree root as Git reports it; it may enclose the open project.
    root: String,
    /// The path to annotate in the project tree, always inside the open project
    /// (the project root itself when `root` encloses it).
    note_path: String,
    branch: String,
    has_upstream: bool,
    ahead: u32,
    behind: u32,
    dirty: u32,
}

impl Repo {
    /// `core dev ↑1 ↓2 ✎3`; the counts only when the branch has an upstream.
    fn label(&self) -> String {
        let mut out = format!("{} {}", self.name, self.branch);
        if self.has_upstream {
            if self.ahead > 0 {
                out.push_str(&format!(" ↑{}", self.ahead));
            }
            if self.behind > 0 {
                out.push_str(&format!(" ↓{}", self.behind));
            }
        }
        if self.dirty > 0 {
            out.push_str(&format!(" ✎{}", self.dirty));
        }
        out
    }
}

fn short_name(root: &str) -> String {
    root.rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(root)
        .to_owned()
}

fn normalize(path: &str) -> String {
    path.replace('\\', "/")
}

fn same_path(left: &str, right: &str) -> bool {
    normalize(left).eq_ignore_ascii_case(&normalize(right))
}

/// The cache key of a project root.
fn project_key(root: &str) -> String {
    normalize(root).to_lowercase()
}

/// A short, stable annotation-set id per project: each window replaces its own
/// tree notes without clearing another project's set.
fn tree_set(root: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in project_key(root).bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("submodule-status-{hash:016x}")
}

/// The remembered focused path is per project too.
fn focus_key(root: &str) -> String {
    format!("focused-path:{}", tree_set(root))
}

/// Whether `path` is `root` itself or below it.
fn is_within(root: &str, path: &str) -> bool {
    let root = normalize(root).to_lowercase();
    let path = normalize(path).to_lowercase();
    path == root || path.starts_with(&format!("{root}/"))
}

/// A numeric setting, clamped to what the plugin can honour.
fn u32_setting(key: &str, default: u32, min: u32, max: u32) -> u32 {
    host::setting(key)
        .and_then(|value| value.trim().parse::<u32>().ok())
        .map(|value| value.clamp(min, max))
        .unwrap_or(default)
}

fn bool_setting(key: &str, default: bool) -> bool {
    host::setting(key)
        .map(|value| matches!(value.trim(), "true" | "1" | "yes"))
        .unwrap_or(default)
}

/// `(ahead, behind, dirty)` from `git status --porcelain=v2 --branch`.
fn parse_status(out: &str) -> (u32, u32, u32) {
    let mut ahead = 0;
    let mut behind = 0;
    let mut dirty = 0;
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("# branch.ab ") {
            let mut counts = rest.split_whitespace();
            ahead = counts
                .next()
                .and_then(|v| v.trim_start_matches('+').parse().ok())
                .unwrap_or(0);
            behind = counts
                .next()
                .and_then(|v| v.trim_start_matches('-').parse().ok())
                .unwrap_or(0);
        } else if !line.starts_with('#') && !line.trim().is_empty() {
            dirty += 1;
        }
    }
    (ahead, behind, dirty)
}

/// Runs `git status` for `roots`, `parallel` processes at a time. One status
/// costs hundreds of milliseconds on a large checkout, so the scan is dominated
/// by how many run at once — but concurrent runs compete with the user's own git
/// commands, which is why the default is modest and a setting can serialise it.
/// Repositories whose git cannot run (no `process:git` grant, not a repository)
/// are absent from the map.
fn git_states(project: &Project, roots: &[String]) -> HashMap<String, (u32, u32, u32)> {
    let parallel = u32_setting(SETTING_PARALLEL, DEFAULT_PARALLEL, 1, 8) as usize;
    let untracked = bool_setting(SETTING_UNTRACKED, false);
    let mut states = HashMap::new();
    for batch in roots.chunks(parallel.min(roots.len().max(1))) {
        let mut running = Vec::new();
        for root in batch {
            let mut command = host::Command::new("git");
            command.args = vec![
                "-C".to_owned(),
                root.clone(),
                "--no-optional-locks".to_owned(),
            ];
            command.args.extend([
                "status".to_owned(),
                "--porcelain=v2".to_owned(),
                "--branch".to_owned(),
            ]);
            if !untracked {
                command.args.push("-uno".to_owned());
            }
            if let Ok(child) = host::start(&command, Some(project)) {
                running.push((root.clone(), child));
            }
        }
        for (root, child) in running {
            let mut out = String::new();
            let mut status = None;
            // A status normally ends in well under a second; a hung one must not
            // eat the task's whole budget, so give up on it and keep the rest.
            while let Ok(chunk) = child.wait(2_000) {
                out.push_str(&chunk.stdout);
                if chunk.status.is_some() {
                    status = chunk.status;
                    break;
                }
            }
            if status == Some(0) {
                states.insert(root, parse_status(&out));
            }
        }
    }
    states
}

fn collect_one(
    project: &Project,
    query_path: &str,
    note_path: &str,
    status: Option<(u32, u32, u32)>,
) -> Result<Option<Repo>, Error> {
    let Some(info) = project.vcs_repository_at(query_path)? else {
        return Ok(None);
    };
    let branch = match (&info.branch, &info.commit) {
        (Some(branch), _) => branch.clone(),
        (None, Some(commit)) => commit.chars().take(8).collect(),
        (None, None) => "(no commits)".to_owned(),
    };
    let (ahead, behind, dirty) = status.unwrap_or((info.ahead, 0, 0));
    Ok(Some(Repo {
        name: short_name(&info.root),
        root: info.root,
        note_path: note_path.to_owned(),
        branch,
        has_upstream: info.upstream.is_some(),
        ahead,
        behind,
        dirty,
    }))
}

/// `3 repos ↑2 ↓5 ✎7`, summing the repositories that need attention.
fn summary(repos: &[Repo]) -> String {
    let ahead: u32 = repos.iter().map(|r| r.ahead).sum();
    let behind: u32 = repos.iter().map(|r| r.behind).sum();
    let dirty: u32 = repos.iter().map(|r| r.dirty).sum();
    let mut out = format!("{} repos", repos.len());
    if ahead > 0 {
        out.push_str(&format!(" ↑{ahead}"));
    }
    if behind > 0 {
        out.push_str(&format!(" ↓{behind}"));
    }
    if dirty > 0 {
        out.push_str(&format!(" ✎{dirty}"));
    }
    out
}

/// The innermost repository containing `path`, the way the IDE resolves a file
/// to its worktree.
fn repo_of_path<'a>(repos: &'a [Repo], path: &str) -> Option<&'a Repo> {
    let path = normalize(path);
    repos
        .iter()
        .filter(|repo| {
            let root = normalize(&repo.root);
            path == root || path.starts_with(&format!("{root}/"))
        })
        .max_by_key(|repo| repo.root.len())
}

/// `dev ↓2 ✎3`, the line shown after the folder name in the project tree.
fn tree_note(repo: &Repo) -> String {
    let mut out = repo.branch.clone();
    if repo.has_upstream {
        if repo.ahead > 0 {
            out.push_str(&format!(" ↑{}", repo.ahead));
        }
        if repo.behind > 0 {
            out.push_str(&format!(" ↓{}", repo.behind));
        }
    }
    if repo.dirty > 0 {
        out.push_str(&format!(" ✎{}", repo.dirty));
    }
    out
}

fn tooltip(repos: &[Repo]) -> String {
    let mut lines = vec![summary(repos), String::new()];
    lines.extend(repos.iter().map(Repo::label));
    lines.push(String::new());
    lines.push("Click to fetch a repository".to_owned());
    lines.join("\n")
}

fn menu(repos: &[Repo]) -> Vec<StatusMenuEntry> {
    let mut entries = vec![StatusMenuEntry::Header(format!(
        "{} repositories",
        repos.len()
    ))];
    for repo in repos.iter().take(MENU_LIMIT) {
        entries.push(
            StatusMenuEntry::action(repo.label(), "fetch-one")
                .with_description(repo.root.clone())
                .with_argument(repo.root.clone()),
        );
    }
    entries
}

/// Puts the focused repository (or the list summary) in the status bar, with
/// the repository list behind a click. A single-repository project shows that
/// repository; a workspace shows how many it holds.
fn render(project: &Project, repos: &[Repo]) -> Result<(), Error> {
    if repos.is_empty() {
        let _ = host::remove_window_status_item(ITEM);
        return Ok(());
    }
    let focused = project
        .root()
        .ok()
        .and_then(|root| storage::get(&focus_key(&root)).ok().flatten());
    let text = focused
        .as_deref()
        .and_then(|path| repo_of_path(repos, path))
        .or_else(|| repos.first().filter(|_| repos.len() == 1))
        .map(Repo::label)
        .unwrap_or_else(|| summary(repos));
    let item = StatusItem {
        text,
        tooltip: Some(tooltip(repos)),
        command: None,
    };
    // A window-level item: a second window showing another project keeps its own.
    host::set_window_status_item_menu(ITEM, &item, &menu(repos))
}

/// Writes the status of every repository after its folder in the project tree.
/// The IDE renders one annotation per path, and a note is the only form that
/// carries the branch and the counts, so the text wins over a badge and colour.
fn decorate(repos: &[Repo], set: &str) {
    let _ = host::clear_file_decorations(set);
    for repo in repos {
        let tooltip = format!("{}\n{}", repo.root, repo.label());
        if let Err(e) = host::set_file_note(&repo.note_path, set, &tree_note(repo), Some(&tooltip))
        {
            host::log(LogLevel::Warn, &format!("note {}: {e}", repo.note_path));
        }
    }
}

/// `git fetch --prune` in every worktree, in one cancellable task.
fn fetch_all(project: &Project, repos: &[Repo]) -> Result<Option<String>, Error> {
    if repos.is_empty() {
        return Ok(Some("The project has no Git repository.".to_owned()));
    }
    let task = host::begin_task("Fetching repositories", true);
    let total = repos.len() as u32;
    let mut fetched = 0;
    let mut denied = false;
    let mut last_error = None;
    for (index, repo) in repos.iter().enumerate() {
        if task.is_cancelled() {
            return Err(Error::Cancelled);
        }
        task.report(index as u32, Some(total), Some(&repo.name));
        match fetch_one(project, repo) {
            Ok(()) => fetched += 1,
            Err(Error::Denied(_)) => {
                denied = true;
                break;
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => {
                host::log(LogLevel::Warn, &format!("fetch {}: {e}", repo.root));
                last_error = Some(e);
            }
        }
    }
    task.report(total, Some(total), None);
    if denied {
        return Err("git is not approved. Grant process:git in Settings > Plugins.".into());
    }
    match last_error {
        Some(e) if fetched == 0 => Err(e),
        _ => Ok(Some(format!("fetched {fetched} of {total} repositories"))),
    }
}

fn fetch_one(project: &Project, repo: &Repo) -> Result<(), Error> {
    let args = [
        "-C".to_owned(),
        repo.root.clone(),
        "fetch".to_owned(),
        "--prune".to_owned(),
        "--quiet".to_owned(),
    ];
    let out = project.run_process("git", &args, None)?;
    if out.status == Some(0) {
        Ok(())
    } else {
        Err(Error::Failed(format!(
            "{}: {}",
            repo.name,
            out.stderr.trim()
        )))
    }
}

impl GitSubmodules {
    /// The cached scan of `project`, when it has one.
    fn cached(&self, project: &Project) -> Option<&Vec<Repo>> {
        project
            .root()
            .ok()
            .and_then(|root| self.scans.get(&project_key(&root)))
    }

    /// Rescans when this project has no scan yet.
    fn ensure_scanned(&mut self, project: &Project) -> Result<(), Error> {
        if self.cached(project).is_none() {
            self.refresh(project)?;
        }
        Ok(())
    }

    /// Removes the global status item that earlier versions set for every window.
    fn clear_legacy_item(&mut self) {
        if !self.legacy_item_cleared {
            host::remove_status_item(ITEM);
            self.legacy_item_cleared = true;
        }
    }

    /// Rescans every worktree of the project. `git status` runs once per
    /// repository, past the ordinary call budget, so the scan is a task.
    fn refresh(&mut self, project: &Project) -> Result<(), Error> {
        let task = host::begin_task("Scanning Git repositories", false);
        let project_root = project.root()?;
        let mut roots = project.vcs_roots()?;
        roots.sort();
        roots.dedup();
        let total = roots.len() as u32;
        task.report(0, Some(total), None);
        // The git calls dominate the scan and run in batches; the per-repository
        // details come from the host afterwards.
        let states = git_states(project, &roots);
        let mut repos = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            if task.is_cancelled() {
                return Err(Error::Cancelled);
            }
            task.report(index as u32, Some(total), None);
            // `vcs_roots` also returns a worktree that encloses the open project
            // (a workspace opened below its super-project). That root is outside
            // the project, where `vcs_repository_at` refuses to look, so ask for
            // the repository through the project root and annotate it there.
            let (query_path, note_path) = if is_within(&project_root, root) {
                (root.as_str(), root.as_str())
            } else {
                (project_root.as_str(), project_root.as_str())
            };
            if let Some(repo) =
                collect_one(project, query_path, note_path, states.get(root).copied())?
            {
                repos.push(repo);
            }
        }
        task.report(total, Some(total), None);
        // Several enclosing roots can resolve to the same repository.
        repos.sort_by(|a, b| a.root.cmp(&b.root));
        repos.dedup_by(|a, b| a.root == b.root);
        repos.sort_by(|a, b| a.name.cmp(&b.name));
        let set = tree_set(&project_root);
        if repos.is_empty() {
            let _ = host::clear_file_decorations(&set);
        } else {
            decorate(&repos, &set);
        }
        self.scans.insert(project_key(&project_root), repos.clone());
        drop(task);
        render(project, &repos)
    }
}

impl Plugin for GitSubmodules {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let project = ctx.project().ok_or("no project is open")?;
        self.clear_legacy_item();
        match id {
            "refresh" => {
                self.refresh(&project)?;
                Ok(None)
            }
            "fetch-all" => {
                self.ensure_scanned(&project)?;
                let repos = self.cached(&project).cloned().unwrap_or_default();
                let message = fetch_all(&project, &repos)?;
                self.refresh(&project)?;
                Ok(message)
            }
            "fetch-one" => {
                let root = arg.ok_or("fetch-one needs a repository path")?;
                self.ensure_scanned(&project)?;
                let repos = self.cached(&project).cloned().unwrap_or_default();
                let repo = repos
                    .iter()
                    .find(|repo| same_path(&repo.root, root))
                    .cloned()
                    .ok_or_else(|| Error::NotFound(root.to_owned()))?;
                fetch_one(&project, &repo)?;
                self.refresh(&project)?;
                Ok(Some(format!("fetched {}", repo.name)))
            }
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        let Some(project) = ctx.project() else {
            return;
        };
        self.clear_legacy_item();
        let root = project.root().unwrap_or_default();
        let mut rescan = self.cached(&project).is_none();
        for event in events {
            match event {
                Event::EditorFocused(Some(path)) => {
                    let _ = storage::set(&focus_key(&root), path);
                }
                Event::Scheduled | Event::VcsChanged(_) => rescan = true,
                _ => {}
            }
        }
        // A focus change only re-renders this project's last scan; git runs on
        // schedule, on a VCS change and on the first event after activation.
        let result = if rescan {
            self.refresh(&project)
        } else {
            match self.cached(&project) {
                Some(repos) => render(&project, repos),
                None => Ok(()),
            }
        };
        if let Err(e) = result
            && e != Error::Cancelled
        {
            host::notify(NotificationLevel::Warning, "Git Submodules", &e.to_string());
        }
    }
}

register_plugin!(GitSubmodules);

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::RepositoryInfo;
    use openidea_plugin::mock::MockHost;

    fn repository(root: &str, relative: &str, branch: &str) -> RepositoryInfo {
        RepositoryInfo {
            root: root.to_owned(),
            relative_path: relative.to_owned(),
            branch: Some(branch.to_owned()),
            commit: Some("0123456789abcdef".to_owned()),
            upstream: None,
            ahead: 0,
            remotes: Vec::new(),
        }
    }

    fn repo(name: &str, ahead: u32, behind: u32, dirty: u32) -> Repo {
        Repo {
            name: name.to_owned(),
            root: format!("/p/{name}"),
            note_path: format!("/p/{name}"),
            branch: "dev".to_owned(),
            has_upstream: true,
            ahead,
            behind,
            dirty,
        }
    }

    #[test]
    fn labels_count_only_with_an_upstream() {
        assert_eq!(repo("a", 0, 0, 0).label(), "a dev");
        assert_eq!(repo("a", 1, 2, 3).label(), "a dev ↑1 ↓2 ✎3");
        let local = Repo {
            has_upstream: false,
            ahead: 4,
            behind: 5,
            ..repo("a", 0, 0, 0)
        };
        assert_eq!(local.label(), "a dev");
    }

    #[test]
    fn tree_notes_show_the_branch_and_counts() {
        assert_eq!(tree_note(&repo("core", 0, 0, 0)), "dev");
        assert_eq!(tree_note(&repo("core", 1, 2, 3)), "dev ↑1 ↓2 ✎3");
    }

    #[test]
    fn status_lines_are_parsed() {
        let out = "# branch.oid 0123\n# branch.head dev\n# branch.ab +1 -2\n1 .M N... 100644 100644 100644 abc abc file.rs\n";
        assert_eq!(parse_status(out), (1, 2, 1));
        assert_eq!(parse_status("# branch.head main\n"), (0, 0, 0));
    }

    #[test]
    fn summary_sums_the_repositories() {
        let repos = [repo("a", 1, 0, 2), repo("b", 0, 2, 0)];
        assert_eq!(summary(&repos), "2 repos ↑1 ↓2 ✎2");
        assert_eq!(summary(&[repo("c", 0, 0, 0)]), "1 repos");
    }

    #[test]
    fn the_innermost_repository_owns_a_file() {
        let repos = [
            repo("root", 0, 0, 0),
            Repo {
                root: "/p/root/core".into(),
                ..repo("core", 0, 0, 0)
            },
        ];
        assert_eq!(
            repo_of_path(&repos, "/p/root/core/src/Main.java").map(|r| r.name.as_str()),
            Some("core")
        );
        assert_eq!(
            repo_of_path(&repos, "/p/root/README.md").map(|r| r.name.as_str()),
            Some("root")
        );
        assert_eq!(
            repo_of_path(&repos, "/p/root-other/x").map(|r| r.name.as_str()),
            None
        );
    }

    #[test]
    fn windows_paths_match_a_repository() {
        let repos = [Repo {
            root: "C:\\work\\core".into(),
            ..repo("core", 0, 0, 0)
        }];
        assert!(repo_of_path(&repos, "C:\\work\\core\\src\\Main.java").is_some());
        assert!(repo_of_path(&repos, "C:\\work\\core_other\\src\\Main.java").is_none());
    }

    #[test]
    fn paths_compare_ignoring_separators_and_case() {
        assert!(same_path("C:\\Work\\Core", "C:/work/core"));
        assert!(!same_path("C:\\work\\core", "C:\\work\\core2"));
    }

    #[test]
    fn paths_are_within_a_root() {
        assert!(is_within("/p/workspace", "/p/workspace"));
        assert!(is_within("/p/workspace", "/p/workspace/vendor/core"));
        assert!(is_within("C:\\work", "c:/work/core"));
        assert!(!is_within("/p/workspace", "/p"));
    }

    /// A workspace opened below its super-project: `vcs_roots` returns the
    /// enclosing worktree too, and querying it directly is outside the project.
    #[test]
    fn an_open_subdirectory_reports_its_enclosing_superproject() {
        let host = MockHost::install();
        host.set_project_root(Some("/project/workspace"));
        host.set_vcs_repositories(vec![
            repository("/project", "", "main"),
            repository("/project/workspace/vendor/core", "vendor/core", "dev"),
        ]);

        let mut plugin = GitSubmodules::default();
        plugin
            .run_command("refresh", &host.invocation(), None)
            .expect("an enclosing worktree root must not abort the refresh");

        let items = host.status_items();
        let item = items.get("repos").expect("a status item is installed");
        assert!(item.text.contains("2 repos"), "{}", item.text);
    }

    /// Two projects keep their own scan: switching the window shows that
    /// project's repositories, and going back re-renders the first project's
    /// cached list instead of the other one's.
    #[test]
    fn two_projects_keep_their_own_scan() {
        let host = MockHost::install();
        host.set_project_root(Some("/workspace"));
        host.set_vcs_repositories(vec![
            repository("/workspace", "", "dev"),
            repository("/workspace/sub", "sub", "dev"),
        ]);

        let mut plugin = GitSubmodules::default();
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        assert!(
            host.status_items()["repos"].text.contains("2 repos"),
            "the workspace reports its repositories"
        );

        host.set_project_root(Some("/plain"));
        host.set_vcs_repositories(vec![repository("/plain", "", "main")]);
        plugin.handle_events(
            &[Event::EditorFocused(Some("/plain/src/main.rs".into()))],
            &host.invocation(),
        );
        let item = &host.status_items()["repos"];
        assert!(item.text.contains("plain"), "{}", item.text);

        // Back to the first project: its own list comes back from the cache.
        host.set_project_root(Some("/workspace"));
        plugin.handle_events(&[], &host.invocation());
        assert!(
            host.status_items()["repos"].text.contains("2 repos"),
            "the first project keeps its own scan"
        );
    }
}
