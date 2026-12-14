//! Where a worker is allowed to work.
//!
//! Each role declares an [`Isolation`] mode and this module makes it true on disk:
//!
//! * `Worktree` — its own git worktree on its own branch. Parallel builders cannot
//!   collide, and the diff is reviewable before anything lands.
//! * `Readonly` — *also* a throwaway worktree, on top of the tool denial in the role
//!   layer. The denial states intent; the worktree means a model that writes anyway
//!   touches nothing real.
//! * `Shared` — the project root itself, serialized by an advisory lock. Without the lock
//!   two shared workers editing the same file silently destroy each other's work, so the
//!   lock is the feature, not an optimization.
//! * `None` — no workspace at all.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::event::DiffStat;
use crate::roles::{Isolation, WorktreeSetup};

/// Directory under the project root holding worker worktrees.
pub const WORKTREE_DIR: &str = ".harness/worktrees";

/// Directory under the project root holding checkouts made to verify a branch.
pub const VERIFY_DIR: &str = ".harness/verify";

/// Prefix for branches the harness creates.
pub const BRANCH_PREFIX: &str = "harness";

/// The line written into `.git/info/exclude`.
const HARNESS_EXCLUDE: &str = ".harness/";

fn harness_branch(branch: &str) -> Result<()> {
    if !branch.starts_with(&format!("{BRANCH_PREFIX}/")) || branch.contains("..") {
        bail!("refusing to touch `{branch}`: not a harness branch");
    }
    Ok(())
}

async fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .with_context(|| format!("running `git {}`", args.join(" ")))?;

    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether the repository at `root` has at least one commit.
pub async fn has_commits(root: &Path) -> bool {
    git(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .await
        .is_ok()
}

/// Serialize git's worktree bookkeeping across *processes*, not just tasks.
///
/// The in-process mutex covers workers this engine starts. Native subagents are different:
/// Claude Code creates their worktrees by running our `WorktreeCreate` hook as a separate
/// process per subagent, and two subagents started together run two hooks at once. Two
/// concurrent `git worktree add`s from separate processes corrupt `.git/worktrees/` exactly
/// as two tasks would, so the guard has to be something every process can see: an OS file
/// lock in the repository's common git directory, released when the file is dropped.
async fn lock_worktree_admin(repo: &Path) -> Result<std::fs::File> {
    let common = git(repo, &["rev-parse", "--git-common-dir"]).await?;
    let common = {
        let path = PathBuf::from(&common);
        if path.is_absolute() {
            path
        } else {
            repo.join(path)
        }
    };
    let path = common.join("harness-worktree.lock");
    tokio::task::spawn_blocking(move || -> Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.lock().context("waiting for the worktree lock")?;
        Ok(file)
    })
    .await
    .context("worktree lock task")?
}

/// A branch's changes, ready to render.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Patch {
    pub text: String,
    /// True when `text` holds only the first `max_lines` of a larger diff.
    pub truncated: bool,
    pub total_lines: usize,
}

/// One file's share of a change.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FileChange {
    pub path: String,
    pub insertions: usize,
    pub deletions: usize,
    /// Binary files have no line counts.
    pub binary: bool,
    /// Not in the repository before this change.
    pub added: bool,
}

/// `git diff --numstat` output, file by file.
fn parse_numstat(numstat: &str) -> Vec<FileChange> {
    numstat
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let added = fields.next()?;
            let removed = fields.next()?;
            let path = fields.next()?.to_string();
            Some(FileChange {
                binary: added == "-",
                insertions: added.parse().unwrap_or(0),
                deletions: removed.parse().unwrap_or(0),
                path,
                added: false,
            })
        })
        .collect()
}

/// Mark the files a diff adds, from `--name-status` output.
fn mark_added(changes: &mut [FileChange], name_status: &str) {
    for line in name_status.lines() {
        if let Some(path) = line.strip_prefix("A\t") {
            if let Some(change) = changes.iter_mut().find(|c| c.path == path) {
                change.added = true;
            }
        }
    }
}

/// A prepared workspace, held for as long as the worker runs.
///
/// Dropping the handle does not clean up — teardown is explicit via [`Workspace::release`]
/// so a finished worker's diff survives long enough to be reviewed.
pub struct Workspace {
    pub cwd: PathBuf,
    pub isolation: Isolation,
    /// Present for worktree-backed modes.
    pub branch: Option<String>,
    project_root: PathBuf,
    /// Held for the lifetime of a `Shared` worker; this is what serializes them.
    _shared_guard: Option<OwnedMutexGuard<()>>,
    /// Guards git's worktree bookkeeping during teardown. See [`Workspaces::git_lock`].
    git_lock: Arc<Mutex<()>>,
}

impl Workspace {
    /// The branch this workspace's changes could be merged from, if any.
    pub fn mergeable_branch(&self) -> Option<&str> {
        if self.isolation.is_mergeable() {
            self.branch.as_deref()
        } else {
            None
        }
    }

    /// What the worker changed, relative to the branch point.
    pub async fn diff(&self) -> Result<DiffStat> {
        if self.branch.is_none() {
            return Ok(DiffStat::default());
        }

        // Stage everything first so new files show up in the diff too.
        git(&self.cwd, &["add", "-A"]).await?;
        let numstat = git(&self.cwd, &["diff", "--cached", "--numstat"]).await?;

        let mut stat = DiffStat::default();
        for line in numstat.lines().filter(|l| !l.trim().is_empty()) {
            let mut fields = line.split('\t');
            let added = fields.next().unwrap_or("0");
            let removed = fields.next().unwrap_or("0");
            let path = fields.next().unwrap_or_default();

            // Binary files report `-`; count the file, not the lines.
            stat.insertions += added.parse::<usize>().unwrap_or(0);
            stat.deletions += removed.parse::<usize>().unwrap_or(0);
            if !path.is_empty() {
                stat.files.push(path.to_string());
            }
        }
        stat.files_changed = stat.files.len();

        Ok(stat)
    }

    /// Commit the worker's changes onto its branch so they survive teardown.
    pub async fn commit(&self, message: &str) -> Result<bool> {
        if self.branch.is_none() {
            return Ok(false);
        }

        git(&self.cwd, &["add", "-A"]).await?;
        // A merge in progress is committed even when the result matches this branch: the
        // commit is what records that the checkout's changes were taken in.
        let merging = git(&self.cwd, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .await
            .is_ok();
        if !merging
            && git(&self.cwd, &["diff", "--cached", "--name-only"])
                .await?
                .is_empty()
        {
            return Ok(false);
        }

        git(&self.cwd, &["commit", "--no-verify", "-m", message]).await?;
        Ok(true)
    }

    /// Merge `rev` (the person's checkout, usually) into this worktree's branch, so the
    /// worker builds on what has landed since it started. Returns the files left in
    /// conflict; with none the merge is already committed, and with some it is left in
    /// progress for the worker to resolve, then [`Workspace::commit`] completes it.
    pub async fn merge_in(&self, rev: &str) -> Result<Vec<String>> {
        let merged = git(
            &self.cwd,
            &[
                "-c",
                "user.name=Meridian",
                "-c",
                "user.email=harness@localhost",
                "merge",
                "--no-ff",
                "--no-edit",
                "--quiet",
                rev,
            ],
        )
        .await;
        if merged.is_ok() {
            return Ok(Vec::new());
        }
        let files: Vec<String> = git(&self.cwd, &["diff", "--name-only", "--diff-filter=U"])
            .await?
            .lines()
            .map(str::to_string)
            .collect();
        if files.is_empty() {
            // Failed for another reason than a conflict: leave the branch as it was.
            let _ = git(&self.cwd, &["merge", "--abort"]).await;
            merged?;
        }
        Ok(files)
    }

    /// Whether any of `files` still holds a conflict marker.
    pub fn conflicts_remain(&self, files: &[String]) -> bool {
        files.iter().any(|file| {
            std::fs::read_to_string(self.cwd.join(file)).is_ok_and(|text| {
                text.lines()
                    .any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "))
            })
        })
    }

    /// Back out a merge in progress, leaving the branch as it was before it.
    pub async fn abort_merge(&self) -> Result<()> {
        git(&self.cwd, &["merge", "--abort"]).await.map(|_| ())
    }

    /// Remove the worktree. The branch is left behind so a reviewed diff can still be
    /// merged after the worker is gone.
    pub async fn release(self) -> Result<()> {
        if self.isolation == Isolation::Shared || self.branch.is_none() {
            return Ok(());
        }

        // Teardown mutates the same bookkeeping that creation does.
        let _guard = self.git_lock.lock().await;
        let _file_lock = lock_worktree_admin(&self.project_root).await?;
        git(
            &self.project_root,
            &["worktree", "remove", "--force", &self.cwd.to_string_lossy()],
        )
        .await
        .with_context(|| format!("removing worktree {}", self.cwd.display()))?;

        Ok(())
    }
}

/// A checkout of a branch merged with the person's current checkout. See
/// [`Workspaces::checkout_merged`].
pub enum MergedCheckout {
    /// Merged cleanly; `base` is the checkout's commit it was merged with.
    Clean { workspace: Workspace, base: String },
    /// Would not merge: these files conflict with what is on the checkout now.
    Conflict { base: String, files: Vec<String> },
}

/// Prepares workspaces and owns the advisory lock that serializes shared-mode workers.
#[derive(Clone)]
pub struct Workspaces {
    project_root: PathBuf,
    /// Bootstrap applied to each new worktree. Empty by default.
    setup: WorktreeSetup,
    shared_lock: Arc<Mutex<()>>,
    /// Serializes git's worktree bookkeeping.
    ///
    /// `git worktree add` and `git worktree remove` both mutate `.git/worktrees/`, and
    /// concurrent invocations against one repository corrupt each other's administrative
    /// files — surfacing as `failed to read .git/worktrees/<id>/commondir`. Fanning
    /// several builders out at once is the normal case here, so this is a real failure
    /// mode rather than a theoretical one.
    ///
    /// Held only across the metadata operation, which takes milliseconds. Workers
    /// themselves still run fully in parallel.
    git_lock: Arc<Mutex<()>>,
    /// Serializes what writes to the person's checkout itself: landing a merge and
    /// undoing one. Two `git merge`s at once in one checkout fight over its index, and
    /// the loser's clean-up can leave the winner's merge half-applied.
    checkout_lock: Arc<Mutex<()>>,
    /// How `worktree.clone` entries are cloned: the program and its flags, before the
    /// source and destination. Fixed per platform; replaceable in tests, where the disk
    /// may not support clones at all.
    clone_command: Vec<String>,
}

/// A copy-on-write copy that fails, rather than falling back to copying every byte,
/// where the disk can't clone: a plain copy of `node_modules` or `target` can take
/// longer than reinstalling, and disk the person didn't agree to spend.
fn platform_clone_command() -> Vec<String> {
    if cfg!(target_os = "macos") {
        // `-c` clones with clonefile(2) on APFS.
        vec!["cp".into(), "-c".into(), "-R".into()]
    } else {
        vec!["cp".into(), "-R".into(), "--reflink=always".into()]
    }
}

impl Workspaces {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            setup: WorktreeSetup::default(),
            shared_lock: Arc::new(Mutex::new(())),
            git_lock: Arc::new(Mutex::new(())),
            checkout_lock: Arc::new(Mutex::new(())),
            clone_command: platform_clone_command(),
        }
    }

    /// Same, with the project's worktree bootstrap attached.
    pub fn with_setup(project_root: impl Into<PathBuf>, setup: WorktreeSetup) -> Self {
        Self {
            setup,
            ..Self::new(project_root)
        }
    }

    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    #[cfg(test)]
    fn with_clone_command(mut self, command: &[&str]) -> Self {
        self.clone_command = command.iter().map(|s| s.to_string()).collect();
        self
    }

    /// A worktree this engine did not create — a native subagent's, made by our
    /// `WorktreeCreate` hook in another process — as a workspace it can diff, commit and
    /// release like any other.
    ///
    /// Found by name, because the hook puts every worktree at the same place ours go, on a
    /// branch named the same way. `None` if there is no such worktree.
    pub fn adopt(&self, worker_id: &str, isolation: Isolation) -> Option<Workspace> {
        // One folder inside the worktree directory, never a path out of it.
        if worker_id.is_empty()
            || worker_id == "."
            || worker_id.contains(['/', '\\'])
            || worker_id.contains("..")
        {
            return None;
        }
        let path = self.project_root.join(WORKTREE_DIR).join(worker_id);
        path.is_dir().then(|| Workspace {
            cwd: path,
            isolation,
            branch: Some(format!("{BRANCH_PREFIX}/{worker_id}")),
            project_root: self.project_root.clone(),
            _shared_guard: None,
            git_lock: Arc::clone(&self.git_lock),
        })
    }

    /// Keep worker worktrees out of the project's `git status`.
    ///
    /// Worktrees are created under `<project>/.harness/`, which is inside the repository.
    /// Unless the project happens to ignore that path, every worker's checkout shows up as
    /// untracked files in the parent repo — and a `shared`-isolation worker running
    /// `git add -A` would commit another worker's entire tree.
    ///
    /// Written to `.git/info/exclude` rather than `.gitignore`: the exclusion is this
    /// machine's business, not a change to the user's tracked files.
    pub async fn ensure_git_exclude(&self) -> Result<()> {
        let git_dir = git(&self.project_root, &["rev-parse", "--git-common-dir"]).await?;
        let git_dir = {
            let path = PathBuf::from(&git_dir);
            if path.is_absolute() {
                path
            } else {
                self.project_root.join(path)
            }
        };

        let exclude = git_dir.join("info").join("exclude");
        if let Some(parent) = exclude.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let current = tokio::fs::read_to_string(&exclude)
            .await
            .unwrap_or_default();
        if current.lines().any(|line| line.trim() == HARNESS_EXCLUDE) {
            return Ok(());
        }

        let mut updated = current;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&format!("# added by local-harness\n{HARNESS_EXCLUDE}\n"));
        tokio::fs::write(&exclude, updated)
            .await
            .with_context(|| format!("writing {}", exclude.display()))?;
        Ok(())
    }

    /// Clone declared folders in, where the disk allows it. Never fatal: a clone is a
    /// head start, and `setup` still runs after it.
    async fn clone_in(&self, cwd: &Path) {
        for entry in &self.setup.clone {
            let from = self.project_root.join(entry);
            let to = cwd.join(entry);
            if !from.exists() || to.exists() {
                continue;
            }
            // Only what git ignores: anything else would show up as the worker's change.
            if git(&self.project_root, &["check-ignore", "-q", "--", entry])
                .await
                .is_err()
            {
                tracing::warn!(
                    "worktree.clone `{entry}` isn't ignored by git, so it wasn't cloned"
                );
                continue;
            }
            if let Some(parent) = to.parent() {
                if tokio::fs::create_dir_all(parent).await.is_err() {
                    continue;
                }
            }
            let (program, flags) = self
                .clone_command
                .split_first()
                .expect("a clone command has a program");
            let cloned = Command::new(program)
                .args(flags)
                .arg(&from)
                .arg(&to)
                .output()
                .await;
            match cloned {
                Ok(output) if output.status.success() => {}
                other => {
                    let reason = match other {
                        Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_string(),
                        Err(error) => error.to_string(),
                    };
                    tracing::info!(
                        "worktree.clone `{entry}` skipped — this disk can't clone: {reason}"
                    );
                    // A clone that failed part-way leaves a partial tree; setup is better
                    // off starting from nothing.
                    let _ = tokio::fs::remove_dir_all(&to).await;
                    let _ = tokio::fs::remove_file(&to).await;
                }
            }
        }
    }

    /// Clone and copy declared files in, then run the project's setup commands.
    ///
    /// Failure here is fatal to the worker on purpose: a builder that starts in a tree
    /// with no dependencies fails later anyway, with a far more confusing message.
    async fn bootstrap(&self, cwd: &Path) -> Result<()> {
        self.clone_in(cwd).await;

        for entry in &self.setup.copy {
            let from = self.project_root.join(entry);
            if !from.exists() {
                continue;
            }
            let to = cwd.join(entry);
            if let Some(parent) = to.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::copy(&from, &to)
                .await
                .with_context(|| format!("copying {entry} into the worktree"))?;
        }

        for command in &self.setup.setup {
            let run = Command::new("sh")
                .arg("-c")
                .arg(command)
                .current_dir(cwd)
                .output();

            let output =
                tokio::time::timeout(std::time::Duration::from_secs(self.setup.timeout_secs), run)
                    .await
                    .with_context(|| {
                        format!(
                            "worktree setup `{command}` exceeded {}s",
                            self.setup.timeout_secs
                        )
                    })?
                    .with_context(|| format!("running worktree setup `{command}`"))?;

            if !output.status.success() {
                bail!(
                    "worktree setup `{command}` failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }

        Ok(())
    }

    /// Prepare a workspace for one worker.
    ///
    /// For `Shared`, this waits until any other shared worker has finished — the caller
    /// should report [`WorkerStatus::Blocked`](crate::event::WorkerStatus::Blocked) while
    /// it waits.
    pub async fn prepare(&self, worker_id: &str, isolation: Isolation) -> Result<Workspace> {
        self.prepare_from(worker_id, isolation, "HEAD").await
    }

    /// [`Workspaces::prepare`], with the worktree branched from `base` rather than the
    /// current checkout — so a worker can build on a line of work that has not landed,
    /// such as a night shift's best result so far.
    pub async fn prepare_from(
        &self,
        worker_id: &str,
        isolation: Isolation,
        base: &str,
    ) -> Result<Workspace> {
        if base != "HEAD" && !base.starts_with(&format!("{BRANCH_PREFIX}/")) {
            bail!("refusing to branch from `{base}`: not HEAD or a harness branch");
        }
        match isolation {
            Isolation::None => Ok(Workspace {
                cwd: self.project_root.clone(),
                isolation,
                branch: None,
                project_root: self.project_root.clone(),
                _shared_guard: None,
                git_lock: Arc::clone(&self.git_lock),
            }),

            Isolation::Shared => {
                let guard = self.shared_lock.clone().lock_owned().await;
                Ok(Workspace {
                    cwd: self.project_root.clone(),
                    isolation,
                    branch: None,
                    project_root: self.project_root.clone(),
                    _shared_guard: Some(guard),
                    git_lock: Arc::clone(&self.git_lock),
                })
            }

            Isolation::Worktree | Isolation::Readonly => {
                // A worktree branches from a commit; a brand-new repository has none, and
                // git's own error ("invalid reference: HEAD") says nothing useful.
                if base == "HEAD" && !has_commits(&self.project_root).await {
                    bail!(
                        "this repository has no commits yet, so a worker has nothing to \
                         branch from. Make the first commit (Meridian offers a button for \
                         it), then try again"
                    );
                }
                let branch = format!("{BRANCH_PREFIX}/{worker_id}");
                let path = self.project_root.join(WORKTREE_DIR).join(worker_id);

                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }

                {
                    // Serialized: two concurrent `worktree add` calls leave git's
                    // administrative directory inconsistent.
                    let _guard = self.git_lock.lock().await;
                    let _file_lock = lock_worktree_admin(&self.project_root).await?;
                    git(
                        &self.project_root,
                        &[
                            "worktree",
                            "add",
                            "-b",
                            &branch,
                            &path.to_string_lossy(),
                            base,
                        ],
                    )
                    .await
                    .context("creating the worker's worktree")?;
                }

                // A half-built worktree is worse than none: tear it down rather than
                // handing a worker a tree that is missing its dependencies.
                if let Err(error) = self.bootstrap(&path).await {
                    let _guard = self.git_lock.lock().await;
                    let _file_lock = lock_worktree_admin(&self.project_root).await;
                    let _ = git(
                        &self.project_root,
                        &["worktree", "remove", "--force", &path.to_string_lossy()],
                    )
                    .await;
                    // Its branch too: nothing was written on it, and left behind it would
                    // only clutter the branch list until a sweep.
                    let _ = git(&self.project_root, &["branch", "-D", &branch]).await;
                    return Err(error);
                }

                Ok(Workspace {
                    cwd: path,
                    isolation,
                    branch: Some(branch),
                    project_root: self.project_root.clone(),
                    _shared_guard: None,
                    git_lock: Arc::clone(&self.git_lock),
                })
            }
        }
    }

    /// A detached checkout of a worker's branch, bootstrapped like any worktree, for
    /// running checks against exactly what would be merged.
    ///
    /// Detached rather than on the branch: nothing is ever committed here, and a branch
    /// cannot be checked out twice. Released like a readonly worktree — removed, with the
    /// branch untouched.
    pub async fn checkout_branch(&self, id: &str, branch: &str) -> Result<Workspace> {
        if !branch.starts_with(&format!("{BRANCH_PREFIX}/")) {
            bail!("refusing to check out `{branch}`: not a harness branch");
        }
        let path = self.project_root.join(VERIFY_DIR).join(id);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        {
            let _guard = self.git_lock.lock().await;
            let _file_lock = lock_worktree_admin(&self.project_root).await?;
            // A checkout left behind by a crash would make `worktree add` refuse.
            if path.exists() {
                let _ = git(
                    &self.project_root,
                    &["worktree", "remove", "--force", &path.to_string_lossy()],
                )
                .await;
                let _ = tokio::fs::remove_dir_all(&path).await;
                let _ = git(&self.project_root, &["worktree", "prune"]).await;
            }
            git(
                &self.project_root,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    &path.to_string_lossy(),
                    branch,
                ],
            )
            .await
            .with_context(|| format!("checking out {branch} to verify it"))?;
        }

        if let Err(error) = self.bootstrap(&path).await {
            let _guard = self.git_lock.lock().await;
            let _file_lock = lock_worktree_admin(&self.project_root).await;
            let _ = git(
                &self.project_root,
                &["worktree", "remove", "--force", &path.to_string_lossy()],
            )
            .await;
            return Err(error);
        }

        Ok(Workspace {
            cwd: path,
            // Not mergeable, never committed from: only `release` is meant to be used.
            isolation: Isolation::Readonly,
            branch: Some(branch.to_string()),
            project_root: self.project_root.clone(),
            _shared_guard: None,
            git_lock: Arc::clone(&self.git_lock),
        })
    }

    /// Whether `branch` would merge into the checkout without a conflict, worked out
    /// without touching any files (`git merge-tree`). Where git can't tell, assume yes.
    pub async fn merges_cleanly(&self, branch: &str) -> bool {
        if harness_branch(branch).is_err() {
            return true;
        }
        let out = Command::new("git")
            .args(["merge-tree", "--write-tree", "HEAD", branch])
            .current_dir(&self.project_root)
            .output()
            .await;
        !matches!(out, Ok(o) if o.status.code() == Some(1))
    }

    /// The commit the person's checkout is on.
    pub async fn head(&self) -> Result<String> {
        git(&self.project_root, &["rev-parse", "HEAD"]).await
    }

    /// [`Workspaces::checkout_branch`], with the person's current checkout merged in on
    /// top (not committed), so checks run against exactly what landing would produce,
    /// not the branch as it stood when its worker started. Two changes that each pass
    /// alone can break together; this is where that shows.
    ///
    /// A branch that no longer merges cleanly comes back as [`MergedCheckout::Conflict`],
    /// with the files in conflict and nothing left behind.
    pub async fn checkout_merged(&self, id: &str, branch: &str) -> Result<MergedCheckout> {
        let base = self.head().await?;
        let workspace = self.checkout_branch(id, branch).await?;
        // Already built on top of the checkout: the branch is the merge result.
        let up_to_date = git(
            &workspace.cwd,
            &["merge-base", "--is-ancestor", &base, "HEAD"],
        )
        .await
        .is_ok();
        if up_to_date {
            return Ok(MergedCheckout::Clean { workspace, base });
        }
        let merged = git(
            &workspace.cwd,
            &[
                // Never committed, but git still wants a name for a merge.
                "-c",
                "user.name=Meridian",
                "-c",
                "user.email=harness@localhost",
                "merge",
                "--no-commit",
                "--no-ff",
                "--quiet",
                &base,
            ],
        )
        .await;
        match merged {
            Ok(_) => Ok(MergedCheckout::Clean { workspace, base }),
            Err(_) => {
                let files = git(&workspace.cwd, &["diff", "--name-only", "--diff-filter=U"])
                    .await
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_string)
                    .collect();
                let _ = git(&workspace.cwd, &["merge", "--abort"]).await;
                workspace.release().await.ok();
                Ok(MergedCheckout::Conflict { base, files })
            }
        }
    }

    /// A worktree back on a finished worker's own branch, at the path it first had, so the
    /// worker can make another pass: its commits land on the same branch, and a Claude
    /// worker can resume its conversation (which is keyed by that path).
    pub async fn reopen(&self, worker_id: &str, branch: &str) -> Result<Workspace> {
        harness_branch(branch)?;
        if worker_id.contains('/') || worker_id.contains("..") || worker_id.is_empty() {
            bail!("refusing to reopen `{worker_id}`: not a worker id");
        }
        let path = self.project_root.join(WORKTREE_DIR).join(worker_id);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        {
            let _guard = self.git_lock.lock().await;
            let _file_lock = lock_worktree_admin(&self.project_root).await?;
            if path.exists() {
                let _ = git(
                    &self.project_root,
                    &["worktree", "remove", "--force", &path.to_string_lossy()],
                )
                .await;
                let _ = tokio::fs::remove_dir_all(&path).await;
            }
            let _ = git(&self.project_root, &["worktree", "prune"]).await;
            git(
                &self.project_root,
                &["worktree", "add", &path.to_string_lossy(), branch],
            )
            .await
            .with_context(|| format!("checking out {branch} for another pass"))?;
        }

        if let Err(error) = self.bootstrap(&path).await {
            let _guard = self.git_lock.lock().await;
            let _file_lock = lock_worktree_admin(&self.project_root).await;
            let _ = git(
                &self.project_root,
                &["worktree", "remove", "--force", &path.to_string_lossy()],
            )
            .await;
            return Err(error);
        }

        Ok(Workspace {
            cwd: path,
            isolation: Isolation::Worktree,
            branch: Some(branch.to_string()),
            project_root: self.project_root.clone(),
            _shared_guard: None,
            git_lock: Arc::clone(&self.git_lock),
        })
    }

    /// The unified diff a branch carries, for review before it is landed.
    ///
    /// Computed from the branch rather than the worktree, because the worktree is torn
    /// down as soon as the worker finishes while the branch is kept precisely so its work
    /// stays reviewable. The three-dot form diffs against the merge base, so a `HEAD`
    /// that moved on after the worker started does not pollute the patch.
    ///
    /// Truncated at `max_lines`: a worker that rewrote a lockfile should not be able to
    /// wedge the reviewer's UI.
    pub async fn patch(&self, branch: &str, max_lines: usize) -> Result<Patch> {
        if !branch.starts_with(&format!("{BRANCH_PREFIX}/")) {
            bail!("refusing to read `{branch}`: not a harness branch");
        }

        let text = git(
            &self.project_root,
            &["diff", "--no-color", &format!("HEAD...{branch}")],
        )
        .await?;

        let total = text.lines().count();
        if total > max_lines {
            let head: Vec<&str> = text.lines().take(max_lines).collect();
            return Ok(Patch {
                text: head.join("\n"),
                truncated: true,
                total_lines: total,
            });
        }

        Ok(Patch {
            text,
            truncated: false,
            total_lines: total,
        })
    }

    /// The unified diff of what `branch` adds on top of `base` (both harness branches):
    /// one task's change on a night branch, without the tasks before it.
    pub async fn patch_between(&self, base: &str, branch: &str, max_lines: usize) -> Result<Patch> {
        harness_branch(base)?;
        harness_branch(branch)?;
        let text = git(
            &self.project_root,
            &["diff", "--no-color", &format!("{base}...{branch}")],
        )
        .await?;
        let total = text.lines().count();
        let truncated = total > max_lines;
        let text = if truncated {
            text.lines().take(max_lines).collect::<Vec<_>>().join("\n")
        } else {
            text
        };
        Ok(Patch {
            text,
            truncated,
            total_lines: total,
        })
    }

    /// Land a reviewed branch on the current checkout.
    ///
    /// Only ever called behind an explicit human approval: the orchestrator can propose a
    /// merge, never perform one.
    pub async fn merge(&self, branch: &str) -> Result<String> {
        if !branch.starts_with(&format!("{BRANCH_PREFIX}/")) {
            bail!("refusing to merge `{branch}`: not a harness branch");
        }
        let _checkout = self.checkout_lock.lock().await;
        // Already in: git would say "already up to date" and succeed, and the commit
        // reported (HEAD) would be whatever is on top, not this branch's merge. Undoing
        // that would revert someone else's work.
        if self.is_merged(branch).await? {
            bail!("{branch} has already landed");
        }

        if let Err(err) = git(
            &self.project_root,
            &[
                "merge",
                "--no-ff",
                "-m",
                &format!("harness: merge {branch}"),
                branch,
            ],
        )
        .await
        {
            // A conflicted merge must not leave the person's checkout half-merged, full of
            // conflict markers. Back out; the branch is still there to resolve by hand.
            let _ = git(&self.project_root, &["merge", "--abort"]).await;
            return Err(err.context(format!("{branch} does not merge cleanly")));
        }
        // The merge commit, so a landing can be undone precisely.
        git(&self.project_root, &["rev-parse", "HEAD"]).await
    }

    /// Undo a landed merge with a new commit that reverses it — history is kept, nothing
    /// is rewritten. Refused for a commit that is not in the current checkout's history.
    pub async fn revert_merge(&self, commit: &str) -> Result<()> {
        if !commit.chars().all(|c| c.is_ascii_hexdigit()) || commit.len() < 7 {
            bail!("refusing to revert `{commit}`: not a commit id");
        }
        let _checkout = self.checkout_lock.lock().await;
        git(
            &self.project_root,
            &["merge-base", "--is-ancestor", commit, "HEAD"],
        )
        .await
        .with_context(|| format!("{commit} is not in the current branch's history"))?;
        if let Err(err) = git(
            &self.project_root,
            &["revert", "-m", "1", "--no-edit", commit],
        )
        .await
        {
            // A revert that conflicts (the files changed since) would otherwise leave the
            // person's checkout mid-revert, full of conflict markers. Back out.
            let _ = git(&self.project_root, &["revert", "--abort"]).await;
            return Err(err.context("reverting the merge (backed out: your checkout is as it was)"));
        }
        Ok(())
    }

    /// Every branch Meridian made in this repository, by name (`harness/w-…`).
    pub async fn harness_branches(&self) -> Result<Vec<String>> {
        let listed = git(
            &self.project_root,
            &[
                "for-each-ref",
                "--format=%(refname:short)",
                &format!("refs/heads/{BRANCH_PREFIX}/"),
            ],
        )
        .await?;
        Ok(listed
            .lines()
            .map(str::trim)
            .filter(|b| harness_branch(b).is_ok())
            .map(str::to_string)
            .collect())
    }

    /// Tidy up after earlier runs: delete harness branches whose every commit is already
    /// in the checkout (they landed, or never changed anything), skipping `keep`, and
    /// remove verification checkouts left behind for more than a day. Worker worktrees are
    /// never touched: one left by a crash may hold work nobody has committed.
    ///
    /// `git branch -d` refuses a branch that isn't merged or that a worktree has checked
    /// out, so nothing unmerged or in use can go. Returns how many branches and checkouts
    /// were removed.
    pub async fn sweep(&self, keep: &std::collections::HashSet<String>) -> Result<(usize, usize)> {
        let mut branches = 0;
        for branch in self.harness_branches().await? {
            if keep.contains(&branch) || !self.is_merged(&branch).await.unwrap_or(false) {
                continue;
            }
            let _guard = self.git_lock.lock().await;
            if git(&self.project_root, &["branch", "-d", &branch])
                .await
                .is_ok()
            {
                branches += 1;
            }
        }

        let mut checkouts = 0;
        let verify = self.project_root.join(VERIFY_DIR);
        if let Ok(entries) = std::fs::read_dir(&verify) {
            let day = std::time::Duration::from_secs(24 * 60 * 60);
            for entry in entries.flatten() {
                let path = entry.path();
                let stale = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > day);
                if !path.is_dir() || !stale {
                    continue;
                }
                let _guard = self.git_lock.lock().await;
                let _file_lock = lock_worktree_admin(&self.project_root).await?;
                let _ = git(
                    &self.project_root,
                    &["worktree", "remove", "--force", &path.to_string_lossy()],
                )
                .await;
                if !path.exists() || std::fs::remove_dir_all(&path).is_ok() {
                    checkouts += 1;
                }
            }
        }
        // Bookkeeping for worktrees whose folders are already gone.
        let _ = git(&self.project_root, &["worktree", "prune"]).await;
        Ok((branches, checkouts))
    }

    /// Whether everything on `branch` is already in the current checkout: it landed, or
    /// it never changed anything.
    pub async fn is_merged(&self, branch: &str) -> Result<bool> {
        harness_branch(branch)?;
        Ok(git(
            &self.project_root,
            &["merge-base", "--is-ancestor", branch, "HEAD"],
        )
        .await
        .is_ok())
    }

    /// Create a harness branch at the current checkout's tip.
    pub async fn create_branch(&self, branch: &str) -> Result<()> {
        harness_branch(branch)?;
        git(&self.project_root, &["branch", branch, "HEAD"]).await?;
        Ok(())
    }

    /// Move a harness branch to another harness branch's tip — only forward, so kept work
    /// is never lost.
    pub async fn advance_branch(&self, branch: &str, to: &str) -> Result<()> {
        harness_branch(branch)?;
        harness_branch(to)?;
        git(
            &self.project_root,
            &["merge-base", "--is-ancestor", branch, to],
        )
        .await
        .with_context(|| format!("{to} does not build on {branch}"))?;
        git(&self.project_root, &["branch", "-f", branch, to]).await?;
        Ok(())
    }

    /// The commit a branch points at.
    pub async fn branch_tip(&self, branch: &str) -> Result<String> {
        harness_branch(branch)?;
        git(&self.project_root, &["rev-parse", branch]).await
    }

    /// What a branch changes relative to where it left the current checkout.
    pub async fn branch_diffstat(&self, branch: &str) -> Result<DiffStat> {
        harness_branch(branch)?;
        let numstat = git(
            &self.project_root,
            &["diff", "--numstat", &format!("HEAD...{branch}")],
        )
        .await?;
        let mut stat = DiffStat::default();
        for line in numstat.lines().filter(|l| !l.trim().is_empty()) {
            let mut fields = line.split('\t');
            stat.insertions += fields.next().unwrap_or("0").parse::<usize>().unwrap_or(0);
            stat.deletions += fields.next().unwrap_or("0").parse::<usize>().unwrap_or(0);
            if let Some(path) = fields.next() {
                stat.files.push(path.to_string());
            }
        }
        stat.files_changed = stat.files.len();
        Ok(stat)
    }

    /// File by file, what a branch changes relative to where it left the checkout.
    pub async fn branch_files(&self, branch: &str) -> Result<Vec<FileChange>> {
        harness_branch(branch)?;
        let range = format!("HEAD...{branch}");
        let mut files =
            parse_numstat(&git(&self.project_root, &["diff", "--numstat", &range]).await?);
        mark_added(
            &mut files,
            &git(&self.project_root, &["diff", "--name-status", &range]).await?,
        );
        Ok(files)
    }

    /// File by file, what a landed merge brought in.
    pub async fn merge_files(&self, commit: &str) -> Result<Vec<FileChange>> {
        if !commit.chars().all(|c| c.is_ascii_hexdigit()) || commit.len() < 7 {
            bail!("`{commit}` is not a commit id");
        }
        let parent = format!("{commit}^1");
        let mut files =
            parse_numstat(&git(&self.project_root, &["diff", "--numstat", &parent, commit]).await?);
        mark_added(
            &mut files,
            &git(
                &self.project_root,
                &["diff", "--name-status", &parent, commit],
            )
            .await?,
        );
        Ok(files)
    }

    /// What a running worker has changed so far, read without touching its index: tracked
    /// files only, since a file it just created isn't known to git until it's committed.
    pub async fn worktree_files(&self, worker_id: &str) -> Result<Vec<FileChange>> {
        if worker_id.contains('/') || worker_id.contains("..") {
            bail!("`{worker_id}` is not a worker id");
        }
        let path = self.project_root.join(WORKTREE_DIR).join(worker_id);
        if !path.is_dir() {
            return Ok(Vec::new());
        }
        Ok(parse_numstat(
            &git(&path, &["diff", "--numstat", "HEAD"]).await?,
        ))
    }

    /// Uncommitted changes in the checkout itself — the head agent's own edits, or the
    /// person's. New files are counted by their lines.
    pub async fn checkout_files(&self) -> Result<Vec<FileChange>> {
        let mut files =
            parse_numstat(&git(&self.project_root, &["diff", "--numstat", "HEAD"]).await?);
        let untracked = git(
            &self.project_root,
            &["ls-files", "--others", "--exclude-standard"],
        )
        .await?;
        for path in untracked.lines().filter(|p| !p.trim().is_empty()).take(500) {
            let full = self.project_root.join(path);
            let (lines, binary) = match tokio::fs::metadata(&full).await {
                Ok(meta) if meta.len() <= 1_000_000 => match tokio::fs::read(&full).await {
                    Ok(bytes) if bytes.contains(&0) => (0, true),
                    Ok(bytes) => (bytes.iter().filter(|b| **b == b'\n').count(), false),
                    Err(_) => (0, false),
                },
                _ => (0, true),
            };
            files.push(FileChange {
                path: path.to_string(),
                insertions: lines,
                deletions: 0,
                binary,
                added: true,
            });
        }
        Ok(files)
    }

    /// Drop a branch whose work was rejected.
    pub async fn discard(&self, branch: &str) -> Result<()> {
        if !branch.starts_with(&format!("{BRANCH_PREFIX}/")) {
            bail!("refusing to delete `{branch}`: not a harness branch");
        }
        git(&self.project_root, &["branch", "-D", branch]).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn scratch_repo() -> (tempfile::TempDir, Workspaces) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();

        git(&root, &["init", "-q", "-b", "main"]).await.unwrap();
        git(&root, &["config", "user.email", "harness@test"])
            .await
            .unwrap();
        git(&root, &["config", "user.name", "Harness Test"])
            .await
            .unwrap();
        tokio::fs::write(root.join("README.md"), "base\n")
            .await
            .unwrap();
        git(&root, &["add", "-A"]).await.unwrap();
        git(&root, &["commit", "-q", "-m", "init"]).await.unwrap();

        let workspaces = Workspaces::new(root);
        (dir, workspaces)
    }

    /// Same scratch repo, but with a bootstrap attached.
    async fn scratch_repo_with(setup: WorktreeSetup) -> (tempfile::TempDir, Workspaces) {
        let (dir, workspaces) = scratch_repo().await;
        let workspaces = Workspaces::with_setup(workspaces.project_root().to_path_buf(), setup);
        (dir, workspaces)
    }

    #[tokio::test]
    async fn a_finished_branch_can_be_reopened_for_another_pass() {
        let (dir, workspaces) = scratch_repo().await;
        let first = workspaces
            .prepare("w-again", Isolation::Worktree)
            .await
            .unwrap();
        tokio::fs::write(first.cwd.join("a.txt"), "one\n")
            .await
            .unwrap();
        first.commit("first pass").await.unwrap();
        let path = first.cwd.clone();
        first.release().await.unwrap();
        assert!(!path.exists());

        let again = workspaces
            .reopen("w-again", "harness/w-again")
            .await
            .unwrap();
        assert_eq!(
            again.cwd, path,
            "same path, so a session keyed by it resumes"
        );
        assert_eq!(
            tokio::fs::read_to_string(again.cwd.join("a.txt"))
                .await
                .unwrap(),
            "one\n"
        );
        tokio::fs::write(again.cwd.join("b.txt"), "two\n")
            .await
            .unwrap();
        // Only the new pass counts as this workspace's diff.
        assert_eq!(again.diff().await.unwrap().files, vec!["b.txt".to_string()]);
        again.commit("second pass").await.unwrap();
        again.release().await.unwrap();

        // Both passes are on the branch; the checkout is untouched.
        let all = workspaces.branch_diffstat("harness/w-again").await.unwrap();
        assert_eq!(all.files, vec!["a.txt".to_string(), "b.txt".to_string()]);
        assert!(!dir.path().join("a.txt").exists());

        assert!(workspaces.reopen("../x", "harness/w-again").await.is_err());
        assert!(workspaces.reopen("w-x", "main").await.is_err());
    }

    #[tokio::test]
    async fn changes_are_counted_file_by_file() {
        let (dir, workspaces) = scratch_repo().await;
        let worker = workspaces
            .prepare("w-count", Isolation::Worktree)
            .await
            .unwrap();
        tokio::fs::write(worker.cwd.join("README.md"), "base\nmore\nand more\n")
            .await
            .unwrap();
        // Running: only the tracked file is visible so far.
        let live = workspaces.worktree_files("w-count").await.unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!((live[0].insertions, live[0].deletions), (2, 0));

        tokio::fs::write(worker.cwd.join("new.txt"), "a\nb\nc\n")
            .await
            .unwrap();
        worker.commit("work").await.unwrap();
        worker.release().await.unwrap();
        let files = workspaces.branch_files("harness/w-count").await.unwrap();
        let new = files.iter().find(|f| f.path == "new.txt").unwrap();
        assert_eq!((new.insertions, new.added), (3, true));
        assert!(!files.iter().find(|f| f.path == "README.md").unwrap().added);

        let commit = workspaces.merge("harness/w-count").await.unwrap();
        let landed = workspaces.merge_files(&commit).await.unwrap();
        assert_eq!(landed.len(), 2);
        assert!(workspaces.merge_files("HEAD; rm").await.is_err());

        // Uncommitted edits in the checkout, new files included.
        tokio::fs::write(dir.path().join("README.md"), "changed\n")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("draft.md"), "one\ntwo\n")
            .await
            .unwrap();
        let mut here = workspaces.checkout_files().await.unwrap();
        here.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(here.len(), 2);
        assert_eq!(here[0].path, "README.md");
        assert_eq!(
            (here[1].path.as_str(), here[1].insertions, here[1].added),
            ("draft.md", 2, true)
        );
    }

    #[tokio::test]
    async fn a_repo_with_no_commits_says_so() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]).await.unwrap();
        assert!(!has_commits(dir.path()).await);
        let workspaces = Workspaces::new(dir.path());
        let error = match workspaces.prepare("w-empty", Isolation::Worktree).await {
            Ok(_) => panic!("an empty repository has nothing to branch from"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("no commits yet"), "{error}");

        let (_dir, workspaces) = scratch_repo().await;
        assert!(has_commits(workspaces.project_root()).await);
    }

    #[tokio::test]
    async fn bootstrap_copies_untracked_files_and_runs_setup_commands() {
        let setup = WorktreeSetup {
            copy: vec![".env".into(), "missing.txt".into()],
            setup: vec!["echo installed > deps.txt".into()],
            timeout_secs: 60,
            ..Default::default()
        };
        let (dir, workspaces) = scratch_repo_with(setup).await;

        // Gitignored, so `git worktree add` will not carry it across on its own.
        tokio::fs::write(dir.path().join(".env"), "SECRET=1\n")
            .await
            .unwrap();

        let workspace = workspaces
            .prepare("w-boot", Isolation::Worktree)
            .await
            .unwrap();

        let env = tokio::fs::read_to_string(workspace.cwd.join(".env"))
            .await
            .unwrap();
        assert_eq!(
            env, "SECRET=1\n",
            "declared file should be copied into the worktree"
        );
        assert!(
            workspace.cwd.join("deps.txt").exists(),
            "setup commands should run inside the worktree"
        );
        // A missing entry is skipped, not fatal.
        assert!(!workspace.cwd.join("missing.txt").exists());

        // Copied, not symlinked: editing it in the worktree must not touch the original.
        tokio::fs::write(workspace.cwd.join(".env"), "SECRET=2\n")
            .await
            .unwrap();
        let original = tokio::fs::read_to_string(dir.path().join(".env"))
            .await
            .unwrap();
        assert_eq!(
            original, "SECRET=1\n",
            "the project's own .env must be untouched"
        );
    }

    /// A project with an ignored `node_modules` and a tracked `vendor`, set up to clone
    /// both with `command`.
    async fn cloning_repo(command: &[&str]) -> (tempfile::TempDir, Workspaces) {
        let setup = WorktreeSetup {
            clone: vec![
                "node_modules".into(),
                "vendor".into(),
                "scratch".into(),
                "missing".into(),
            ],
            setup: vec![
                "test -f node_modules/dep/index.js && echo yes > node_modules/.seen || true".into(),
            ],
            ..Default::default()
        };
        let (dir, workspaces) = scratch_repo_with(setup).await;
        let root = dir.path();
        tokio::fs::write(root.join(".gitignore"), "node_modules/\n")
            .await
            .unwrap();
        tokio::fs::create_dir_all(root.join("vendor"))
            .await
            .unwrap();
        tokio::fs::write(root.join("vendor/lib.js"), "tracked\n")
            .await
            .unwrap();
        git(root, &["add", "-A"]).await.unwrap();
        git(root, &["commit", "-q", "-m", "deps"]).await.unwrap();
        // Untracked but not ignored: cloning it would make it the worker's change.
        tokio::fs::create_dir_all(root.join("scratch"))
            .await
            .unwrap();
        tokio::fs::write(root.join("scratch/notes.txt"), "mine\n")
            .await
            .unwrap();
        tokio::fs::create_dir_all(root.join("node_modules/dep"))
            .await
            .unwrap();
        tokio::fs::write(
            root.join("node_modules/dep/index.js"),
            "module.exports = 1;\n",
        )
        .await
        .unwrap();
        (dir, workspaces.with_clone_command(command))
    }

    #[tokio::test]
    async fn ignored_folders_are_cloned_in_before_setup_and_stay_separate() {
        // A plain recursive copy stands in for a clone: this test's disk may not do them.
        let (dir, workspaces) = cloning_repo(&["cp", "-R"]).await;
        let workspace = workspaces
            .prepare("w-clone", Isolation::Worktree)
            .await
            .unwrap();

        let cloned = workspace.cwd.join("node_modules/dep/index.js");
        assert!(cloned.exists(), "node_modules should be cloned in");
        assert!(
            workspace.cwd.join("node_modules/.seen").exists(),
            "setup runs after the clone, and sees it"
        );
        // A copy, not a link: the worker can't change the project's own.
        tokio::fs::write(&cloned, "changed\n").await.unwrap();
        let original = tokio::fs::read_to_string(dir.path().join("node_modules/dep/index.js"))
            .await
            .unwrap();
        assert_eq!(original, "module.exports = 1;\n");
        assert!(
            !workspace.cwd.join("scratch").exists(),
            "only ignored folders are cloned"
        );
        assert_eq!(
            tokio::fs::read_to_string(workspace.cwd.join("vendor/lib.js"))
                .await
                .unwrap(),
            "tracked\n",
            "a tracked folder is the checkout's, not overwritten"
        );
        // Nothing cloned counts as the worker's change.
        assert_eq!(workspace.diff().await.unwrap().files_changed, 0);
    }

    #[tokio::test]
    async fn a_disk_that_cannot_clone_skips_it_and_setup_still_runs() {
        let (_dir, workspaces) = cloning_repo(&["false"]).await;
        let workspace = workspaces
            .prepare("w-noclone", Isolation::Worktree)
            .await
            .unwrap();
        assert!(
            !workspace.cwd.join("node_modules").exists(),
            "nothing half-made is left"
        );
        assert!(workspace.cwd.join("README.md").exists());

        // And the platform's own command on whatever disk this runs on: cloned or
        // skipped, never an error.
        let (_dir, workspaces) = cloning_repo(
            &platform_clone_command()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )
        .await;
        workspaces
            .prepare("w-platform", Isolation::Worktree)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn failed_setup_removes_the_half_built_worktree() {
        let setup = WorktreeSetup {
            setup: vec!["exit 3".into()],
            timeout_secs: 60,
            ..Default::default()
        };
        let (dir, workspaces) = scratch_repo_with(setup).await;

        let error = match workspaces.prepare("w-fail", Isolation::Worktree).await {
            Err(error) => error,
            Ok(_) => panic!("a failing setup command must fail the workspace"),
        };
        assert!(error.to_string().contains("exit 3"), "got: {error}");

        // Handing a worker a tree with no dependencies is worse than handing it nothing.
        assert!(
            !dir.path().join(WORKTREE_DIR).join("w-fail").exists(),
            "the worktree should have been torn down"
        );
        let listed = git(dir.path(), &["worktree", "list"]).await.unwrap();
        assert!(
            !listed.contains("w-fail"),
            "git should not still track it: {listed}"
        );
        // Nor its branch: nothing was ever written on it.
        assert!(
            workspaces.harness_branches().await.unwrap().is_empty(),
            "the empty branch should have gone with it"
        );
    }

    #[tokio::test]
    async fn bootstrap_is_skipped_when_nothing_is_declared() {
        let (_dir, workspaces) = scratch_repo().await;
        assert!(WorktreeSetup::default().is_empty());

        // The default path must stay exactly as it was before bootstrapping existed.
        let workspace = workspaces
            .prepare("w-plain", Isolation::Worktree)
            .await
            .unwrap();
        assert!(workspace.cwd.join("README.md").exists());
    }

    #[tokio::test]
    async fn git_exclude_hides_worker_worktrees_and_is_idempotent() {
        let (dir, workspaces) = scratch_repo().await;

        workspaces.ensure_git_exclude().await.unwrap();
        workspaces.ensure_git_exclude().await.unwrap();

        let exclude = tokio::fs::read_to_string(dir.path().join(".git/info/exclude"))
            .await
            .unwrap();
        assert_eq!(
            exclude.lines().filter(|l| l.trim() == ".harness/").count(),
            1,
            "the rule should be written once, not appended on every session: {exclude}"
        );

        // The point of the rule: a worker's worktree must not show up as untracked.
        workspaces
            .prepare("w-hidden", Isolation::Worktree)
            .await
            .unwrap();
        let status = git(dir.path(), &["status", "--porcelain"]).await.unwrap();
        assert!(
            status.is_empty(),
            "project should still look clean, got: {status}"
        );
    }

    #[tokio::test]
    async fn nothing_but_the_workers_own_changes_reaches_its_branch() {
        let (_dir, workspaces) = scratch_repo().await;
        let workspace = workspaces
            .prepare("w-clean", Isolation::Worktree)
            .await
            .unwrap();

        // Skills reach workers as a plugin now, so a fresh worktree is exactly the
        // checkout and the diff is exactly the work.
        assert!(!workspace.cwd.join(".claude").exists());
        tokio::fs::write(workspace.cwd.join("feature.txt"), "real work\n")
            .await
            .unwrap();
        let stat = workspace.diff().await.unwrap();
        assert_eq!(stat.files, ["feature.txt"]);
    }

    #[tokio::test]
    async fn a_branch_can_be_checked_out_to_verify_and_left_as_it_was() {
        let (dir, workspaces) = scratch_repo().await;
        let worker = workspaces
            .prepare("w-v", Isolation::Worktree)
            .await
            .unwrap();
        tokio::fs::write(worker.cwd.join("feature.txt"), "work\n")
            .await
            .unwrap();
        worker.commit("work").await.unwrap();
        let branch = worker.branch.clone().unwrap();
        worker.release().await.unwrap();

        // Twice: a second verification of the same worker must not trip over the first.
        for _ in 0..2 {
            let checkout = workspaces.checkout_branch("w-v", &branch).await.unwrap();
            assert!(checkout.cwd.starts_with(dir.path().join(VERIFY_DIR)));
            assert_eq!(
                tokio::fs::read_to_string(checkout.cwd.join("feature.txt"))
                    .await
                    .unwrap(),
                "work\n",
                "the checkout must hold exactly what would be merged"
            );
            assert!(checkout.mergeable_branch().is_none());
            let path = checkout.cwd.clone();
            checkout.release().await.unwrap();
            assert!(!path.exists());
        }

        // The branch is untouched, and still mergeable.
        let log = git(dir.path(), &["log", "--oneline", &branch])
            .await
            .unwrap();
        assert!(log.contains("work"));
        assert!(
            workspaces.checkout_branch("w-x", "main").await.is_err(),
            "harness branches only"
        );
    }

    #[tokio::test]
    async fn a_branch_that_conflicts_can_take_in_the_checkout_and_be_resolved() {
        let (dir, workspaces) = scratch_repo().await;
        tokio::fs::write(dir.path().join("shared.txt"), "base\n")
            .await
            .unwrap();
        git(dir.path(), &["add", "-A"]).await.unwrap();
        git(dir.path(), &["commit", "-q", "-m", "shared"])
            .await
            .unwrap();

        let worker = workspaces
            .prepare("w-r", Isolation::Worktree)
            .await
            .unwrap();
        tokio::fs::write(worker.cwd.join("shared.txt"), "worker\n")
            .await
            .unwrap();
        worker.commit("worker").await.unwrap();
        let branch = worker.branch.clone().unwrap();
        worker.release().await.unwrap();
        assert!(workspaces.merges_cleanly(&branch).await);

        tokio::fs::write(dir.path().join("shared.txt"), "person\n")
            .await
            .unwrap();
        git(dir.path(), &["commit", "-q", "-am", "person"])
            .await
            .unwrap();
        assert!(!workspaces.merges_cleanly(&branch).await);

        // Unresolved: backed out, the branch as it was.
        let again = workspaces.reopen("w-r", &branch).await.unwrap();
        let head = workspaces.head().await.unwrap();
        let conflicts = again.merge_in(&head).await.unwrap();
        assert_eq!(conflicts, ["shared.txt"]);
        assert!(again.conflicts_remain(&conflicts));
        again.abort_merge().await.unwrap();
        again.release().await.unwrap();
        assert!(!workspaces.merges_cleanly(&branch).await);

        // Resolved: the branch now merges cleanly.
        let again = workspaces.reopen("w-r", &branch).await.unwrap();
        let conflicts = again.merge_in(&head).await.unwrap();
        tokio::fs::write(again.cwd.join("shared.txt"), "person and worker\n")
            .await
            .unwrap();
        assert!(!again.conflicts_remain(&conflicts));
        assert!(again.commit("resolved").await.unwrap());
        again.release().await.unwrap();
        assert!(workspaces.merges_cleanly(&branch).await);
        workspaces.merge(&branch).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("shared.txt")).unwrap(),
            "person and worker\n"
        );
    }

    #[tokio::test]
    async fn sweeping_drops_only_branches_already_in_the_checkout() {
        let (dir, workspaces) = scratch_repo().await;
        // One that changed nothing, one that landed, one waiting, one to keep.
        let mut made = Vec::new();
        for (id, write) in [("w-empty", false), ("w-landed", true), ("w-waiting", true)] {
            let worker = workspaces.prepare(id, Isolation::Worktree).await.unwrap();
            if write {
                tokio::fs::write(worker.cwd.join(format!("{id}.txt")), "x\n")
                    .await
                    .unwrap();
                worker.commit(id).await.unwrap();
            }
            made.push(worker.branch.clone().unwrap());
            worker.release().await.unwrap();
        }
        workspaces.merge(&made[1]).await.unwrap();
        let empty_kept = workspaces
            .prepare("w-kept", Isolation::Worktree)
            .await
            .unwrap();
        let kept = empty_kept.branch.clone().unwrap();
        empty_kept.release().await.unwrap();

        let keep = std::collections::HashSet::from([kept.clone()]);
        let (branches, _) = workspaces.sweep(&keep).await.unwrap();
        assert_eq!(branches, 2);
        let left = workspaces.harness_branches().await.unwrap();
        assert!(left.contains(&made[2]), "unmerged work stays");
        assert!(left.contains(&kept), "a branch in use stays");
        assert!(!left.contains(&made[0]) && !left.contains(&made[1]));
        // The landed work is still in the checkout, of course.
        assert!(dir.path().join("w-landed.txt").exists());
    }

    #[tokio::test]
    async fn checks_see_the_branch_merged_with_what_has_landed_since() {
        let (dir, workspaces) = scratch_repo().await;
        let worker = workspaces
            .prepare("w-m", Isolation::Worktree)
            .await
            .unwrap();
        tokio::fs::write(worker.cwd.join("feature.txt"), "work\n")
            .await
            .unwrap();
        worker.commit("work").await.unwrap();
        let branch = worker.branch.clone().unwrap();
        worker.release().await.unwrap();

        // Something else lands on the checkout after the worker branched.
        tokio::fs::write(dir.path().join("landed.txt"), "other\n")
            .await
            .unwrap();
        git(dir.path(), &["add", "-A"]).await.unwrap();
        git(dir.path(), &["commit", "-q", "-m", "other"])
            .await
            .unwrap();
        let head = workspaces.head().await.unwrap();

        match workspaces.checkout_merged("w-m", &branch).await.unwrap() {
            MergedCheckout::Clean { workspace, base } => {
                assert_eq!(base, head);
                assert!(workspace.cwd.join("feature.txt").exists());
                assert!(
                    workspace.cwd.join("landed.txt").exists(),
                    "what landed since is part of what gets checked"
                );
                workspace.release().await.unwrap();
            }
            MergedCheckout::Conflict { files, .. } => panic!("conflict in {files:?}"),
        }
        // Checking merged nothing for real.
        let log = git(dir.path(), &["log", "--oneline", &branch])
            .await
            .unwrap();
        assert!(!log.contains("other"));

        // The same file changed both ways: a conflict, said plainly, nothing left over.
        let clash = workspaces
            .prepare("w-c", Isolation::Worktree)
            .await
            .unwrap();
        tokio::fs::write(clash.cwd.join("landed.txt"), "mine\n")
            .await
            .unwrap();
        clash.commit("clash").await.unwrap();
        let clash_branch = clash.branch.clone().unwrap();
        clash.release().await.unwrap();
        tokio::fs::write(dir.path().join("landed.txt"), "theirs\n")
            .await
            .unwrap();
        git(dir.path(), &["commit", "-q", "-am", "theirs"])
            .await
            .unwrap();
        match workspaces
            .checkout_merged("w-c", &clash_branch)
            .await
            .unwrap()
        {
            MergedCheckout::Conflict { files, .. } => assert_eq!(files, ["landed.txt"]),
            MergedCheckout::Clean { .. } => panic!("expected a conflict"),
        }
        assert!(!dir.path().join(VERIFY_DIR).join("w-c").exists());
    }

    /// Two engines — or an engine and a hook process — share nothing in memory, so only
    /// the file lock stands between their worktree bookkeeping. Two independent instances
    /// have independent in-process locks, which is exactly that situation.
    ///
    /// Creation racing *teardown* is what corrupts: reproduced with plain git as
    /// `failed to read .git/worktrees/<id>/commondir` when adds, removes and lists run in
    /// separate processes. So one instance creates while the other tears down.
    ///
    /// Honest limit: this test did not fail without the lock in 10 runs — the race is
    /// timing-dependent and plain git hit it in roughly one round in four under heavier
    /// load. It guards that concurrent create and remove across instances stays correct;
    /// it is not proof the lock is needed. The plain-git reproduction is that proof.
    #[tokio::test]
    async fn separate_instances_can_create_and_remove_worktrees_at_the_same_time() {
        let (dir, first) = scratch_repo().await;
        let second = Workspaces::new(dir.path().to_path_buf());

        let mut old = Vec::new();
        for i in 0..12 {
            old.push(
                second
                    .prepare(&format!("w-old{i}"), Isolation::Worktree)
                    .await
                    .unwrap(),
            );
        }

        let mut tasks = Vec::new();
        for (i, workspace) in old.into_iter().enumerate() {
            let first = first.clone();
            tasks.push(tokio::spawn(async move {
                first
                    .prepare(&format!("w-new{i}"), Isolation::Worktree)
                    .await
                    .map(|_| ())
            }));
            tasks.push(tokio::spawn(async move { workspace.release().await }));
        }
        for task in tasks {
            task.await
                .unwrap()
                .expect("no worktree operation should corrupt another");
        }

        let listed = git(dir.path(), &["worktree", "list"]).await.unwrap();
        assert_eq!(
            listed.lines().count(),
            13,
            "12 new worktrees plus the main checkout"
        );
    }

    #[tokio::test]
    async fn a_worktree_made_elsewhere_can_be_adopted_and_committed() {
        let (dir, workspaces) = scratch_repo().await;
        // As the hook would: same place, same branch naming.
        git(
            dir.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "harness/agent-x1",
                ".harness/worktrees/agent-x1",
                "HEAD",
            ],
        )
        .await
        .unwrap();
        tokio::fs::write(
            dir.path().join(".harness/worktrees/agent-x1/made.txt"),
            "native\n",
        )
        .await
        .unwrap();

        let adopted = workspaces
            .adopt("agent-x1", Isolation::Worktree)
            .expect("the hook's worktree should be found by name");
        assert_eq!(adopted.mergeable_branch(), Some("harness/agent-x1"));
        assert_eq!(adopted.diff().await.unwrap().files, ["made.txt"]);
        assert!(adopted.commit("native work").await.unwrap());
        adopted.release().await.unwrap();

        // Worktree gone, branch and its commit kept for review.
        assert!(!dir.path().join(".harness/worktrees/agent-x1").exists());
        let shown = git(dir.path(), &["show", "harness/agent-x1:made.txt"])
            .await
            .unwrap();
        assert_eq!(shown, "native");

        assert!(workspaces
            .adopt("agent-missing", Isolation::Worktree)
            .is_none());
    }

    /// A native subagent's id comes from the CLI's stream. One that walks out of the
    /// worktree folder must not make some other directory a workspace to commit in and
    /// tear down.
    #[tokio::test]
    async fn adopting_refuses_a_name_that_leaves_the_worktree_folder() {
        let (dir, workspaces) = scratch_repo().await;
        std::fs::create_dir_all(dir.path().join(".harness/worktrees")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        for name in ["../../src", "..", "a/../../..", "", "."] {
            assert!(
                workspaces.adopt(name, Isolation::Worktree).is_none(),
                "{name:?} should not be adopted"
            );
        }
    }

    #[tokio::test]
    async fn worktree_mode_isolates_writes_from_the_project_root() {
        let (dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();

        assert_ne!(workspace.cwd, *ws.project_root());
        assert_eq!(workspace.branch.as_deref(), Some("harness/w1"));

        tokio::fs::write(workspace.cwd.join("new.txt"), "from worker")
            .await
            .unwrap();

        // The project root is untouched while the worker runs.
        assert!(!dir.path().join("new.txt").exists());

        let diff = workspace.diff().await.unwrap();
        assert_eq!(diff.files_changed, 1);
        assert_eq!(diff.files, vec!["new.txt"]);
        assert_eq!(diff.insertions, 1);
    }

    #[tokio::test]
    async fn parallel_worktree_workers_do_not_collide() {
        let (_dir, ws) = scratch_repo().await;

        let a = ws.prepare("wa", Isolation::Worktree).await.unwrap();
        let b = ws.prepare("wb", Isolation::Worktree).await.unwrap();

        // Both write the same path; in shared mode this is the corruption case.
        tokio::fs::write(a.cwd.join("same.txt"), "from a")
            .await
            .unwrap();
        tokio::fs::write(b.cwd.join("same.txt"), "from b")
            .await
            .unwrap();

        assert_eq!(
            tokio::fs::read_to_string(a.cwd.join("same.txt"))
                .await
                .unwrap(),
            "from a"
        );
        assert_eq!(
            tokio::fs::read_to_string(b.cwd.join("same.txt"))
                .await
                .unwrap(),
            "from b"
        );
        assert_ne!(a.branch, b.branch);
    }

    #[tokio::test]
    async fn many_worktrees_can_be_prepared_concurrently() {
        // Fanning builders out is the normal case for `delegate_async`, and concurrent
        // `git worktree add` against one repository used to corrupt git's bookkeeping:
        // `fatal: failed to read .git/worktrees/<id>/commondir`. Creation is serialized
        // now; this is the regression guard.
        let (_dir, ws) = scratch_repo().await;

        let mut handles = Vec::new();
        for n in 0..8 {
            let ws = ws.clone();
            handles.push(tokio::spawn(async move {
                let workspace = ws.prepare(&format!("w{n}"), Isolation::Worktree).await?;
                tokio::fs::write(workspace.cwd.join("f.txt"), format!("{n}")).await?;
                workspace.commit(&format!("worker {n}")).await?;
                let branch = workspace.branch.clone().unwrap();
                workspace.release().await?;
                anyhow::Ok(branch)
            }));
        }

        let mut branches = Vec::new();
        for handle in handles {
            branches.push(
                handle
                    .await
                    .unwrap()
                    .expect("worktree lifecycle must not race"),
            );
        }

        branches.sort();
        branches.dedup();
        assert_eq!(branches.len(), 8, "every worker should get its own branch");
    }

    #[tokio::test]
    async fn shared_mode_serializes_workers() {
        let (_dir, ws) = scratch_repo().await;

        let first = ws.prepare("s1", Isolation::Shared).await.unwrap();
        assert_eq!(first.cwd, *ws.project_root());

        // A second shared worker must wait for the first to finish.
        let ws2 = ws.clone();
        let pending = tokio::spawn(async move { ws2.prepare("s2", Isolation::Shared).await });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !pending.is_finished(),
            "second shared worker should be blocked"
        );

        first.release().await.unwrap(); // drops the guard
        let second = tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .expect("second worker should unblock once the first releases")
            .unwrap()
            .unwrap();
        assert_eq!(second.cwd, *ws.project_root());
    }

    #[tokio::test]
    async fn worktree_workers_run_concurrently_with_a_shared_worker() {
        let (_dir, ws) = scratch_repo().await;
        let _shared = ws.prepare("s1", Isolation::Shared).await.unwrap();

        // The lock is only for shared mode; worktree workers are unaffected.
        let worktree = tokio::time::timeout(
            Duration::from_secs(5),
            ws.prepare("w1", Isolation::Worktree),
        )
        .await
        .expect("worktree prepare must not block on the shared lock")
        .unwrap();

        assert_ne!(worktree.cwd, *ws.project_root());
    }

    #[tokio::test]
    async fn readonly_mode_still_gets_a_throwaway_worktree() {
        let (dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("r1", Isolation::Readonly).await.unwrap();

        // A model that writes despite the tool denial hits the sandbox, not the repo.
        tokio::fs::write(workspace.cwd.join("sneaky.txt"), "x")
            .await
            .unwrap();
        assert!(!dir.path().join("sneaky.txt").exists());

        // ...and its branch is never offered for merge.
        assert_eq!(workspace.mergeable_branch(), None);
    }

    #[tokio::test]
    async fn only_worktree_work_is_offered_for_merge() {
        let (_dir, ws) = scratch_repo().await;

        let worktree = ws.prepare("w1", Isolation::Worktree).await.unwrap();
        assert_eq!(worktree.mergeable_branch(), Some("harness/w1"));

        let shared = ws.prepare("s1", Isolation::Shared).await.unwrap();
        assert_eq!(shared.mergeable_branch(), None);
    }

    #[tokio::test]
    async fn committed_work_survives_worktree_teardown_and_merges() {
        let (dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();

        tokio::fs::write(workspace.cwd.join("feature.txt"), "shipped\n")
            .await
            .unwrap();
        assert!(workspace.commit("harness: worker w1").await.unwrap());

        let branch = workspace.mergeable_branch().unwrap().to_string();
        workspace.release().await.unwrap();

        // Worktree gone, branch retained.
        assert!(!dir.path().join(WORKTREE_DIR).join("w1").exists());

        ws.merge(&branch).await.unwrap();
        assert_eq!(
            tokio::fs::read_to_string(dir.path().join("feature.txt"))
                .await
                .unwrap(),
            "shipped\n"
        );
    }

    /// Two landings of one branch (a click racing an automatic land) must not record
    /// a merge commit that isn't this branch's: undo would revert someone else's work.
    #[tokio::test]
    async fn a_branch_already_in_the_checkout_is_not_merged_again() {
        let (dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();
        tokio::fs::write(workspace.cwd.join("a.txt"), "a\n")
            .await
            .unwrap();
        workspace.commit("w1").await.unwrap();
        let branch = workspace.mergeable_branch().unwrap().to_string();
        workspace.release().await.unwrap();

        let first = ws.merge(&branch).await.unwrap();
        // The person commits something of their own on top.
        tokio::fs::write(dir.path().join("mine.txt"), "mine\n")
            .await
            .unwrap();
        git(dir.path(), &["add", "-A"]).await.unwrap();
        git(dir.path(), &["commit", "-q", "-m", "mine"])
            .await
            .unwrap();

        let again = ws.merge(&branch).await;
        assert!(again.is_err(), "already landed as {first}: {again:?}");
        assert!(dir.path().join("mine.txt").exists());
    }

    /// Undoing a landing whose files changed since conflicts. The checkout must come
    /// back as it was, not stuck mid-revert with conflict markers in the person's files.
    #[tokio::test]
    async fn an_undo_that_conflicts_leaves_the_checkout_as_it_was() {
        let (dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();
        tokio::fs::write(workspace.cwd.join("README.md"), "worker\n")
            .await
            .unwrap();
        workspace.commit("w1").await.unwrap();
        let branch = workspace.mergeable_branch().unwrap().to_string();
        workspace.release().await.unwrap();
        let commit = ws.merge(&branch).await.unwrap();

        tokio::fs::write(dir.path().join("README.md"), "person\n")
            .await
            .unwrap();
        git(dir.path(), &["commit", "-q", "-am", "person"])
            .await
            .unwrap();

        assert!(ws.revert_merge(&commit).await.is_err());
        assert_eq!(
            tokio::fs::read_to_string(dir.path().join("README.md"))
                .await
                .unwrap(),
            "person\n"
        );
        let status = git(dir.path(), &["status", "--porcelain"]).await.unwrap();
        assert!(status.is_empty(), "left mid-revert: {status}");
        assert!(
            git(dir.path(), &["rev-parse", "-q", "--verify", "REVERT_HEAD"])
                .await
                .is_err(),
            "no revert left in progress"
        );
    }

    #[tokio::test]
    async fn committing_nothing_reports_nothing() {
        let (_dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();
        assert!(!workspace.commit("empty").await.unwrap());
    }

    #[tokio::test]
    async fn refuses_to_touch_branches_it_did_not_create() {
        let (_dir, ws) = scratch_repo().await;

        let err = ws.merge("main").await.unwrap_err();
        assert!(err.to_string().contains("not a harness branch"), "{err}");

        let err = ws.discard("main").await.unwrap_err();
        assert!(err.to_string().contains("not a harness branch"), "{err}");
    }

    #[tokio::test]
    async fn discard_drops_a_rejected_branch() {
        let (_dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();
        tokio::fs::write(workspace.cwd.join("bad.txt"), "no")
            .await
            .unwrap();
        workspace.commit("harness: worker w1").await.unwrap();

        let branch = workspace.branch.clone().unwrap();
        workspace.release().await.unwrap();
        ws.discard(&branch).await.unwrap();

        let branches = git(ws.project_root(), &["branch", "--list"]).await.unwrap();
        assert!(!branches.contains("harness/w1"));
    }

    #[tokio::test]
    async fn patch_shows_what_a_branch_changed() {
        let (_dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();

        tokio::fs::write(workspace.cwd.join("feature.txt"), "line one\nline two\n")
            .await
            .unwrap();
        workspace.commit("harness: worker w1").await.unwrap();
        let branch = workspace.branch.clone().unwrap();
        workspace.release().await.unwrap();

        // Readable after teardown: the worktree is gone, the branch is the record.
        let patch = ws.patch(&branch, 500).await.unwrap();
        assert!(patch.text.contains("+++ b/feature.txt"), "{}", patch.text);
        assert!(patch.text.contains("+line one"));
        assert!(patch.text.contains("+line two"));
        assert!(!patch.truncated);
    }

    #[tokio::test]
    async fn patch_ignores_commits_made_after_the_worker_started() {
        let (dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();
        tokio::fs::write(workspace.cwd.join("worker.txt"), "from worker\n")
            .await
            .unwrap();
        workspace.commit("harness: worker w1").await.unwrap();
        let branch = workspace.branch.clone().unwrap();
        workspace.release().await.unwrap();

        // Meanwhile the user commits something unrelated on their own branch.
        tokio::fs::write(dir.path().join("unrelated.txt"), "from user\n")
            .await
            .unwrap();
        git(ws.project_root(), &["add", "-A"]).await.unwrap();
        git(ws.project_root(), &["commit", "-q", "-m", "user work"])
            .await
            .unwrap();

        // The review must show only the worker's change, not the user's.
        let patch = ws.patch(&branch, 500).await.unwrap();
        assert!(patch.text.contains("worker.txt"), "{}", patch.text);
        assert!(!patch.text.contains("unrelated.txt"), "{}", patch.text);
    }

    #[tokio::test]
    async fn oversized_patches_are_truncated_not_dumped() {
        let (_dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("w1", Isolation::Worktree).await.unwrap();

        let big: String = (0..500).map(|n| format!("line {n}\n")).collect();
        tokio::fs::write(workspace.cwd.join("big.txt"), big)
            .await
            .unwrap();
        workspace.commit("harness: worker w1").await.unwrap();
        let branch = workspace.branch.clone().unwrap();
        workspace.release().await.unwrap();

        let patch = ws.patch(&branch, 20).await.unwrap();
        assert!(patch.truncated);
        assert_eq!(patch.text.lines().count(), 20);
        // The full size is still reported, so the reviewer knows what they are not seeing.
        assert!(patch.total_lines > 400, "{}", patch.total_lines);
    }

    #[tokio::test]
    async fn patch_refuses_branches_it_did_not_create() {
        let (_dir, ws) = scratch_repo().await;
        let err = ws.patch("main", 100).await.unwrap_err();
        assert!(err.to_string().contains("not a harness branch"), "{err}");
    }

    #[tokio::test]
    async fn none_mode_allocates_no_branch() {
        let (_dir, ws) = scratch_repo().await;
        let workspace = ws.prepare("n1", Isolation::None).await.unwrap();
        assert!(workspace.branch.is_none());
        assert_eq!(workspace.diff().await.unwrap(), DiffStat::default());
    }
}
