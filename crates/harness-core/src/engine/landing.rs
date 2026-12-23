//! Landing changes: approving, undoing and rejecting merges, the changes overview, and pull requests.

use super::*;

impl Harness {
    pub async fn pending_merges(&self) -> Vec<(String, String)> {
        self.pending_merges
            .read()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Land a proposed merge. Host-side only — deliberately not exposed as an MCP tool,
    /// so no amount of model output can land code on its own.
    pub async fn approve_merge(&self, worker_id: &str) -> Result<String> {
        self.land(worker_id, false).await
    }

    /// Land a proposed merge and say so. It stays proposed if the merge fails — a
    /// conflict must leave it reviewable, not silently drop it.
    pub(super) async fn land(&self, worker_id: &str, automatic: bool) -> Result<String> {
        // Claimed before merging, under the same lock a rejection takes: a click and an
        // automatic landing racing each other must not both merge, nor a discard pull the
        // branch out from under a merge. It stays proposed meanwhile, and if the merge fails.
        let branch = {
            let mut landing = self.landing.lock().await;
            let branch = self
                .pending_merges
                .read()
                .await
                .get(worker_id)
                .cloned()
                .with_context(|| format!("no merge pending for `{worker_id}`"))?;
            if !landing.insert(worker_id.to_string()) {
                bail!("`{worker_id}` is already being landed");
            }
            branch
        };
        let merged = self.workspaces.merge(&branch).await;
        if merged.is_ok() {
            self.pending_merges.write().await.remove(worker_id);
        }
        self.landing.lock().await.remove(worker_id);
        let commit = merged?;
        let risk = match self.verification(worker_id).await {
            Some(VerificationState::Done { report }) => Some(report.risk),
            _ => None,
        };
        self.landed.write().await.insert(
            worker_id.to_string(),
            Landed {
                commit: commit.clone(),
                automatic,
                risk,
                at: std::time::Instant::now(),
            },
        );
        self.record(HarnessEvent::MergeLanded {
            worker_id: worker_id.to_string(),
            branch,
            commit: commit.clone(),
            automatic,
            risk,
        })
        .await;
        Ok(commit)
    }

    /// Undo a landed merge with a reverting commit. Once only.
    pub async fn undo_merge(&self, worker_id: &str) -> Result<()> {
        let landed = self
            .landed
            .read()
            .await
            .get(worker_id)
            .cloned()
            .with_context(|| format!("nothing landed for `{worker_id}` to undo"))?;
        self.workspaces.revert_merge(&landed.commit).await?;
        self.landed.write().await.remove(worker_id);
        self.record(HarnessEvent::MergeReverted {
            worker_id: worker_id.to_string(),
            commit: landed.commit,
        })
        .await;
        Ok(())
    }

    /// Reject a proposed merge and drop its branch.
    pub async fn reject_merge(&self, worker_id: &str) -> Result<()> {
        let branch = {
            let landing = self.landing.lock().await;
            if landing.contains(worker_id) {
                bail!("it is being landed right now");
            }
            self.pending_merges
                .write()
                .await
                .remove(worker_id)
                .with_context(|| format!("no merge pending for `{worker_id}`"))?
        };

        self.discarded.write().await.insert(worker_id.to_string());
        self.workspaces.discard(&branch).await
    }

    /// Every change to the code this session knows of, file by file: what each worker has
    /// on its branch (or is writing right now), what landed, and what's uncommitted in the
    /// checkout. Discarded work isn't listed.
    pub async fn changes_overview(&self) -> Vec<ChangeGroup> {
        let workers = self.workers().await;
        let landed = self.landed.read().await.clone();
        let pending = self.pending_merges.read().await.clone();
        let discarded = self.discarded.read().await.clone();
        let mut groups = Vec::new();
        for worker in workers {
            if discarded.contains(&worker.id) {
                continue;
            }
            let (state, files) = if let Some(landed) = landed.get(&worker.id) {
                (
                    "landed",
                    self.workspaces
                        .merge_files(&landed.commit)
                        .await
                        .unwrap_or_default(),
                )
            } else if !worker.status.is_terminal() {
                (
                    "working",
                    self.workspaces
                        .worktree_files(&worker.id)
                        .await
                        .unwrap_or_default(),
                )
            } else if let Some(branch) = &worker.branch {
                (
                    if pending.contains_key(&worker.id) {
                        "review"
                    } else {
                        "kept"
                    },
                    self.workspaces
                        .branch_files(branch)
                        .await
                        .unwrap_or_default(),
                )
            } else {
                continue;
            };
            if files.is_empty() {
                continue;
            }
            groups.push(ChangeGroup {
                worker_id: Some(worker.id.clone()),
                role: Some(worker.role.clone()),
                state,
                files,
            });
        }
        let uncommitted = self.workspaces.checkout_files().await.unwrap_or_default();
        if !uncommitted.is_empty() {
            groups.push(ChangeGroup {
                worker_id: None,
                role: None,
                state: "uncommitted",
                files: uncommitted,
            });
        }
        groups
    }

    /// What a pull request for this worker's change would say, for the person to edit.
    pub async fn pull_request_plan(&self, worker_id: &str) -> Result<crate::publish::PrPlan> {
        use crate::publish;
        let record = self
            .worker(worker_id)
            .await
            .with_context(|| format!("no worker `{worker_id}`"))?;
        let branch = record
            .branch
            .clone()
            .with_context(|| format!("worker `{worker_id}` left nothing on a branch"))?;
        let project = self.workspaces.project_root();
        let files = self
            .workspaces
            .branch_diffstat(&branch)
            .await
            .map(|d| d.files)
            .unwrap_or_default();
        let report = match self.verification(worker_id).await {
            Some(VerificationState::Done { report }) => Some(report),
            _ => None,
        };
        let base = publish::current_branch(project)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "main".into());
        Ok(publish::PrPlan {
            suggested: publish::PrDraft {
                title: publish::suggest_title(&record.task),
                body: publish::suggest_body(&record.task, &record.summary, &files, report.as_ref()),
                remote_branch: publish::suggest_branch(&record.role, &record.task),
                base,
                draft: false,
            },
            remote: publish::remote(project).await.ok().flatten(),
            gh: publish::gh_state(project).await,
        })
    }

    /// Push a worker's branch and open a pull request for it. Host-side only, behind the
    /// person's click — like merging, never an MCP tool.
    pub async fn open_pull_request(
        &self,
        worker_id: &str,
        draft: &crate::publish::PrDraft,
    ) -> Result<crate::publish::PullRequest> {
        let record = self
            .worker(worker_id)
            .await
            .with_context(|| format!("no worker `{worker_id}`"))?;
        let branch = record
            .branch
            .with_context(|| format!("worker `{worker_id}` left nothing on a branch"))?;
        if self.discarded.read().await.contains(worker_id) {
            bail!("this change was discarded");
        }
        if self.cancels.read().await.contains_key(worker_id) {
            bail!("it is still working — open the pull request once it has finished");
        }
        let pr = crate::publish::open(self.workspaces.project_root(), &branch, draft).await?;
        self.pull_requests
            .write()
            .await
            .insert(worker_id.to_string(), pr.clone());
        self.record(HarnessEvent::PullRequestOpened {
            worker_id: worker_id.to_string(),
            url: pr.url.clone(),
            number: pr.number,
            remote_branch: pr.remote_branch.clone(),
        })
        .await;
        Ok(pr)
    }

    pub async fn pull_request(&self, worker_id: &str) -> Option<crate::publish::PullRequest> {
        self.pull_requests.read().await.get(worker_id).cloned()
    }

    /// Every pull request opened from this session, by worker.
    pub async fn pull_requests(&self) -> Vec<(String, crate::publish::PullRequest)> {
        self.pull_requests
            .read()
            .await
            .iter()
            .map(|(id, pr)| (id.clone(), pr.clone()))
            .collect()
    }

    /// The diff a worker left on its branch, for review before it is landed.
    pub async fn worker_patch(
        &self,
        worker_id: &str,
        max_lines: usize,
    ) -> Result<crate::isolation::Patch> {
        let record = self
            .worker(worker_id)
            .await
            .with_context(|| format!("no worker `{worker_id}`"))?;

        let branch = record
            .branch
            .with_context(|| format!("worker `{worker_id}` left nothing on a branch"))?;

        self.workspaces.patch(&branch, max_lines).await
    }
}
