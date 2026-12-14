//! Git Submodules for OpenIDEA: every Git worktree of an open workspace — the
//! super-project's own repository and each submodule — in one status bar item and
//! in a tool window of its own (`[[contributes.views]]`).
//!
//! The IDE exposes one project per window, but `vcs::roots` lists every mapped
//! worktree inside it and `vcs::repository_at` answers the innermost one for a
//! path, so submodules are reachable without opening them as projects. The
//! repository info carries no behind/dirty counts, so `git status` fills them
//! in when the `process:git` capability is granted; without it the plugin still
//! shows branches and ahead counts.
//!
//! The project tree is deliberately left alone. The IDE draws a repository root's
//! branch itself and keeps one annotation per path, so a note loses to it, a badge
//! lands in the wide right-hand slot, and an icon has to replace the folder's own.
//! The view gives all three counts as columns instead, and one scan feeds it, the
//! status bar item and the menu. A VCS change asks for a rescan, but never more
//! often than the configured floor, so a busy workspace does not keep the plugin
//! scanning.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use openidea_plugin::host::{self, storage};
use openidea_plugin::views::{Body, Button, Table, View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    Error, Event, Invocation, LogLevel, NotificationLevel, Plugin, Project, StatusItem,
    StatusMenuEntry, register_plugin,
};

const ITEM: &str = "repos";
/// Status bar menus hold at most 64 entries; the header, the two commands and
/// the separators take the rest.
const MENU_LIMIT: usize = 55;
/// Settings keys (see `settings.schema.json`).
const SETTING_PARALLEL: &str = "parallel";
const SETTING_UNTRACKED: &str = "includeUntracked";
const SETTING_MIN_INTERVAL: &str = "minIntervalSeconds";
const DEFAULT_PARALLEL: u32 = 4;
const DEFAULT_MIN_INTERVAL: u32 = 60;
/// The schedule declared in `plugin.toml`, shown in the tooltip.
const SCHEDULE_SECONDS: u64 = 600;

#[derive(Default)]
pub struct GitSubmodules {
    /// The last scan of each open project, keyed by project root. Two windows
    /// keep their own repositories instead of overwriting each other.
    scans: HashMap<String, Scan>,
    /// Projects whose rescan a VCS change asked for while the floor held it
    /// back; the next event, or the schedule, runs it.
    pending: HashSet<String>,
    /// Whether the global status item that earlier versions set was removed.
    legacy_item_cleared: bool,
}

/// One project's last scan, with what the UI needs to describe it.
#[derive(Clone, Debug, Default)]
struct Scan {
    repos: Vec<Repo>,
    /// When the scan finished (unix millis) and how long it took.
    finished_ms: u64,
    duration_ms: u64,
    /// How many of the project's worktrees `git status` answered for.
    status_ran: usize,
    worktrees: usize,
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// `just now`, `12s ago`, `3m ago`, `1h 5m ago`.
fn ago_text(now: u64, then: u64) -> String {
    let seconds = now.saturating_sub(then) / 1000;
    match seconds {
        0..=2 => "just now".to_owned(),
        3..=59 => format!("{seconds}s ago"),
        60..=3599 => format!("{}m ago", seconds / 60),
        _ => format!("{}h {}m ago", seconds / 3600, (seconds % 3600) / 60),
    }
}

/// `0.4s`, `9s`, `1m 12s`.
fn took_text(ms: u64) -> String {
    match ms {
        0..=999 => format!("{:.1}s", ms as f64 / 1000.0),
        1_000..=59_999 => format!("{}s", ms / 1000),
        _ => format!("{}m {}s", ms / 60_000, (ms % 60_000) / 1000),
    }
}

/// Whether a project may be scanned at `now`: no scan yet, or the last one is
/// older than the floor. `git status` is the expensive part, and a workspace
/// emits VCS changes far faster than a scan finishes.
fn due(last: Option<&Scan>, now: u64, floor_ms: u64) -> bool {
    match last {
        Some(scan) => now.saturating_sub(scan.finished_ms) >= floor_ms,
        None => true,
    }
}

/// Shows the scan in flight in the status bar, so the plugin's real behaviour is
/// visible without opening the task list.
fn show_scanning(done: usize, total: usize) {
    let item = StatusItem {
        text: format!("⟳ {done}/{total}"),
        tooltip: Some(format!("Scanning Git repositories: {done} of {total}")),
        command: None,
    };
    let _ = host::set_window_status_item(ITEM, &item);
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
fn git_states(
    project: &Project,
    roots: &[String],
    mut on_batch: impl FnMut(usize),
) -> HashMap<String, (u32, u32, u32)> {
    let parallel = u32_setting(SETTING_PARALLEL, DEFAULT_PARALLEL, 1, 8) as usize;
    let untracked = bool_setting(SETTING_UNTRACKED, false);
    let mut states = HashMap::new();
    let mut done = 0usize;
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
        done += batch.len();
        on_batch(done.min(roots.len()));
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

/// How much of the project `git status` could answer for: the difference between
/// a full picture and a branch-only one is the `process:git` grant.
fn coverage(scan: &Scan) -> String {
    if scan.status_ran >= scan.worktrees {
        format!("git status for all {} worktrees", scan.worktrees)
    } else {
        format!(
            "git status for {} of {} worktrees (no process:git?)",
            scan.status_ran, scan.worktrees
        )
    }
}

/// The scheduled interval as the tooltip writes it, kept from `plugin.toml`.
fn schedule_text() -> String {
    format!("{}m", SCHEDULE_SECONDS / 60)
}

fn tooltip(scan: &Scan, now: u64) -> String {
    let mut lines = vec![
        summary(&scan.repos),
        format!(
            "scanned {} in {} · {}",
            ago_text(now, scan.finished_ms),
            took_text(scan.duration_ms),
            coverage(scan)
        ),
        format!(
            "scan every {} · click a repository to fetch it",
            schedule_text()
        ),
        String::new(),
    ];
    lines.extend(scan.repos.iter().map(Repo::label));
    lines.join("\n")
}

fn menu(scan: &Scan, now: u64) -> Vec<StatusMenuEntry> {
    let mut entries = vec![
        StatusMenuEntry::Header(format!(
            "{} repositories · scanned {}",
            scan.repos.len(),
            ago_text(now, scan.finished_ms)
        )),
        StatusMenuEntry::action("Refresh now", "refresh"),
        StatusMenuEntry::Separator,
    ];
    for repo in scan.repos.iter().take(MENU_LIMIT) {
        entries.push(
            StatusMenuEntry::action(repo.label(), "fetch-one")
                .with_description(repo.root.clone())
                .with_argument(repo.root.clone()),
        );
    }
    entries.push(StatusMenuEntry::Separator);
    entries.push(StatusMenuEntry::action(
        "Fetch all repositories",
        "fetch-all",
    ));
    entries
}

/// Puts the focused repository (or the list summary) in the status bar, with the
/// repository list behind a click. The project tree is left alone: the IDE draws a
/// repository root's branch itself, and every plugin annotation for such a folder
/// either loses to that or has to replace the folder's icon. A single-repository
/// project shows that repository; a workspace shows how many it holds.
fn render(project: &Project, scan: &Scan) -> Result<(), Error> {
    let root = project.root().unwrap_or_default();
    forget_tree_notes(&root);
    if scan.repos.is_empty() {
        let _ = host::remove_window_status_item(ITEM);
        return Ok(());
    }
    let focused = storage::get(&focus_key(&root)).ok().flatten();
    let now = now_ms();
    let text = focused
        .as_deref()
        .and_then(|path| repo_of_path(&scan.repos, path))
        .or_else(|| scan.repos.first().filter(|_| scan.repos.len() == 1))
        .map(Repo::label)
        .unwrap_or_else(|| summary(&scan.repos));
    let item = StatusItem {
        text,
        tooltip: Some(tooltip(scan, now)),
        command: None,
    };
    // A window-level item: a second window showing another project keeps its own.
    host::set_window_status_item_menu(ITEM, &item, &menu(scan, now))
}

/// Removes the tree annotations that versions up to 0.3.7 wrote, so the folder
/// icons and names come back exactly as the IDE draws them.
fn forget_tree_notes(root: &str) {
    let _ = host::clear_file_decorations(&tree_set(root));
    let _ = host::clear_file_decorations(&format!("{}-badge", tree_set(root)));
}

/// The repository rows of the view, one per repository: name, branch and the three
/// counts, as columns so they line up.
fn view_rows(repos: &[Repo]) -> Vec<Vec<String>> {
    repos
        .iter()
        .map(|repo| {
            vec![
                repo.name.clone(),
                repo.branch.clone(),
                count_cell(repo.behind),
                count_cell(repo.ahead),
                count_cell(repo.dirty),
            ]
        })
        .collect()
}

fn count_cell(count: u32) -> String {
    if count == 0 {
        String::new()
    } else {
        count.to_string()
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
    fn cached(&self, project: &Project) -> Option<&Scan> {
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

    /// Whether the rescan floor allows a scan of `key` now.
    fn scans_due(&self, key: &str, now: u64) -> bool {
        let floor_ms = u64::from(u32_setting(
            SETTING_MIN_INTERVAL,
            DEFAULT_MIN_INTERVAL,
            0,
            3_600,
        )) * 1000;
        due(self.scans.get(key), now, floor_ms)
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
        let started = now_ms();
        let task = host::begin_task("Scanning Git repositories", false);
        let project_root = project.root()?;
        let mut roots = project.vcs_roots()?;
        roots.sort();
        roots.dedup();
        let total = roots.len();
        task.report(0, Some(total as u32), None);
        show_scanning(0, total);
        // The git calls dominate the scan and run in batches; the per-repository
        // details come from the host afterwards.
        let states = git_states(project, &roots, |done| {
            task.report(done as u32, Some(total as u32), None);
            show_scanning(done, total);
        });
        let mut repos = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            if task.is_cancelled() {
                return Err(Error::Cancelled);
            }
            task.report(index as u32, Some(total as u32), None);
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
        task.report(total as u32, Some(total as u32), None);
        // Several enclosing roots can resolve to the same repository.
        repos.sort_by(|a, b| a.root.cmp(&b.root));
        repos.dedup_by(|a, b| a.root == b.root);
        repos.sort_by(|a, b| a.name.cmp(&b.name));
        let finished = now_ms();
        let scan = Scan {
            repos,
            finished_ms: finished,
            duration_ms: finished.saturating_sub(started),
            status_ran: states.len(),
            worktrees: total,
        };
        let key = project_key(&project_root);
        self.scans.insert(key.clone(), scan.clone());
        self.pending.remove(&key);
        drop(task);
        render(project, &scan)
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
                let repos = self
                    .cached(&project)
                    .map(|scan| scan.repos.clone())
                    .unwrap_or_default();
                let message = fetch_all(&project, &repos)?;
                self.refresh(&project)?;
                Ok(message)
            }
            "fetch-one" => {
                let root = arg.ok_or("fetch-one needs a repository path")?;
                self.ensure_scanned(&project)?;
                let repos = self
                    .cached(&project)
                    .map(|scan| scan.repos.clone())
                    .unwrap_or_default();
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
        let key = project_key(&root);
        let mut rescan = self.cached(&project).is_none();
        let mut scheduled = false;
        for event in events {
            match event {
                Event::EditorFocused(Some(path)) => {
                    let _ = storage::set(&focus_key(&root), path);
                }
                Event::Scheduled => {
                    rescan = true;
                    scheduled = true;
                }
                Event::VcsChanged(_) => rescan = true,
                _ => {}
            }
        }
        // A busy workspace emits VCS changes far faster than a scan finishes, so
        // a change only scans when the floor allows it; otherwise the request is
        // remembered and the next event or the schedule picks it up. The schedule
        // and the commands always scan.
        if rescan && !scheduled {
            if self.scans_due(&key, now_ms()) {
                self.pending.remove(&key);
            } else {
                self.pending.insert(key.clone());
                rescan = false;
            }
        } else if !rescan && self.pending.contains(&key) && self.scans_due(&key, now_ms()) {
            self.pending.remove(&key);
            rescan = true;
        }
        // A focus change only re-renders this project's last scan; git runs on
        // schedule, on a VCS change, and on the first event after activation.
        let result = if rescan {
            self.refresh(&project)
        } else {
            match self.cached(&project) {
                Some(scan) => render(&project, scan),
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

/// The view declared under `[[contributes.views]]`: the repository list with its
/// counts, as a tool window of its own. The IDE renders it, so the rows line up
/// and the project tree is left untouched.
const VIEW: &str = "submodules";

impl Views for GitSubmodules {
    fn render(
        &mut self,
        view: &str,
        _viewport: Option<Viewport>,
        ctx: &Invocation,
    ) -> Result<View, Error> {
        if view != VIEW {
            return Err(Error::NotFound(view.to_owned()));
        }
        let project = ctx.project().ok_or("no project is open")?;
        self.clear_legacy_item();
        self.ensure_scanned(&project)?;
        let scan = self.cached(&project).cloned().unwrap_or_default();
        let toolbar = vec![
            Button::new("refresh", "Refresh").icon("refresh"),
            Button::new("fetch-all", "Fetch all").icon("run"),
        ];
        if scan.repos.is_empty() {
            let mut view = View::message("This project has no Git repository.");
            view.toolbar = toolbar;
            return Ok(view.status("nothing to show"));
        }
        let table = Table {
            columns: vec![
                "Repository".to_owned(),
                "Branch".to_owned(),
                "Behind".to_owned(),
                "Ahead".to_owned(),
                "Changed".to_owned(),
            ],
            total_rows: scan.repos.len() as u32,
            rows: view_rows(&scan.repos),
            editable: false,
            ..Table::default()
        };
        let mut view = View::new(Body::Table(table));
        view.toolbar = toolbar;
        let now = now_ms();
        Ok(view.status(&format!(
            "{} repositories · scanned {} in {} · {}",
            scan.repos.len(),
            ago_text(now, scan.finished_ms),
            took_text(scan.duration_ms),
            coverage(&scan)
        )))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW {
            return Ok(());
        }
        let project = ctx.project().ok_or("no project is open")?;
        let mut changed = false;
        if let Some(row) = event.table_activate() {
            // Double-click: fetch that one repository, the same action the status
            // bar menu runs for an entry.
            self.ensure_scanned(&project)?;
            let repo = self
                .cached(&project)
                .and_then(|scan| scan.repos.get(row as usize).cloned());
            if let Some(repo) = repo {
                fetch_one(&project, &repo)?;
                self.refresh(&project)?;
                changed = true;
            }
        } else if let ViewEvent::Button(id) = &event {
            match id.as_str() {
                "refresh" => {
                    self.refresh(&project)?;
                    changed = true;
                }
                "fetch-all" => {
                    self.ensure_scanned(&project)?;
                    let repos = self
                        .cached(&project)
                        .map(|scan| scan.repos.clone())
                        .unwrap_or_default();
                    let message = fetch_all(&project, &repos)?;
                    self.refresh(&project)?;
                    changed = true;
                    if let Some(message) = message {
                        host::notify(NotificationLevel::Info, "Git Submodules", &message);
                    }
                }
                _ => {}
            }
        }
        if changed {
            host::refresh_view(VIEW);
        }
        Ok(())
    }
}

register_plugin!(GitSubmodules, views);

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
    fn the_view_lists_every_repository_with_its_counts() {
        let host = MockHost::install();
        host.set_project_root(Some("/workspace"));
        host.set_vcs_repositories(vec![
            repository("/workspace", "", "dev"),
            repository("/workspace/sub", "sub", "dev"),
        ]);

        let mut plugin = GitSubmodules::default();
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        let view = plugin
            .render("submodules", None, &host.invocation())
            .expect("the view renders");

        let Body::Table(table) = view.body else {
            panic!("the view lists the repositories as a table");
        };
        assert_eq!(table.columns[0], "Repository");
        assert_eq!(table.total_rows, 2);
        assert_eq!(table.rows[0][0], "sub");
        assert_eq!(table.rows[0][1], "dev");
        assert_eq!(table.rows[1][0], "workspace");
        assert!(
            view.status
                .expect("a status line")
                .contains("2 repositories"),
            "the status line counts them"
        );
    }

    #[test]
    fn a_project_without_repositories_says_so() {
        let host = MockHost::install();
        host.set_project_root(Some("/empty"));

        let mut plugin = GitSubmodules::default();
        let view = plugin
            .render("submodules", None, &host.invocation())
            .expect("the view renders");

        assert!(matches!(view.body, Body::Message(_)));
    }

    #[test]
    fn ago_text_reads_like_the_ui() {
        let now = 1_000_000_000_000;
        assert_eq!(ago_text(now, now), "just now");
        assert_eq!(ago_text(now, now - 12_000), "12s ago");
        assert_eq!(ago_text(now, now - 180_000), "3m ago");
        assert_eq!(ago_text(now, now - 3_900_000), "1h 5m ago");
    }

    #[test]
    fn took_text_keeps_a_scan_short() {
        assert_eq!(took_text(420), "0.4s");
        assert_eq!(took_text(9_400), "9s");
        assert_eq!(took_text(72_000), "1m 12s");
    }

    #[test]
    fn the_floor_holds_a_rescan_back() {
        let now = 1_000_000_000_000;
        assert!(due(None, now, 60_000));
        let scan = Scan {
            finished_ms: now - 30_000,
            ..Scan::default()
        };
        assert!(!due(Some(&scan), now, 60_000));
        let scan = Scan {
            finished_ms: now - 61_000,
            ..Scan::default()
        };
        assert!(due(Some(&scan), now, 60_000));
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

    /// A workspace emits VCS changes faster than a scan finishes, so a change
    /// within the floor is remembered and the next one runs it — the plugin must
    /// not scan on every change.
    #[test]
    fn a_vcs_change_within_the_floor_waits() {
        let host = MockHost::install();
        host.set_project_root(Some("/workspace"));
        host.set_vcs_repositories(vec![repository("/workspace", "", "dev")]);

        let mut plugin = GitSubmodules::default();
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        let first = plugin.scans["/workspace"].finished_ms;

        plugin.handle_events(
            &[Event::VcsChanged("/workspace".into())],
            &host.invocation(),
        );
        assert!(
            plugin.pending.contains("/workspace"),
            "the change is remembered"
        );
        assert_eq!(
            plugin.scans["/workspace"].finished_ms, first,
            "the floor keeps the second scan from running"
        );

        // The schedule always scans, floor or not.
        plugin.handle_events(&[Event::Scheduled], &host.invocation());
        assert!(plugin.pending.is_empty(), "the scheduled scan clears it");
    }
}
