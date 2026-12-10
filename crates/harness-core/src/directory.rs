//! The projects one head agent works across.
//!
//! Meridian runs a single head agent, in the home folder. Each project the person has
//! added keeps its own engine (fleet, worktrees, history, checks), but none has a head
//! agent of its own: the one head reaches them through this directory, by naming the
//! project in its tool calls. The app fills it as projects are added and removed.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::engine::Harness;

/// One project the head agent can hand work to.
#[derive(Clone)]
pub struct ProjectEntry {
    /// What the head agent and the person call it: the folder's name.
    pub name: String,
    pub root: PathBuf,
    pub harness: Arc<Harness>,
}

/// What the head agent is told about a project.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct ProjectSummary {
    pub name: String,
    pub path: String,
    /// Workers still going in it.
    pub running_workers: usize,
    /// Changes waiting for the person to review.
    pub to_review: usize,
}

/// What the head agent asks the app to open as a project.
#[derive(Debug, Clone)]
pub enum OpenRequest {
    /// A folder that is already there: it gets git and a fleet if it lacks them.
    Existing { path: String },
    /// A new folder, with a fresh git repository and the default fleet: `name` under
    /// `parent`, or under ~/Projects.
    New {
        name: String,
        parent: Option<String>,
    },
}

/// How the app opens a project for the head agent. Opening one starts an engine, which
/// only the app can do, so the directory carries the app's way of doing it. Answers the
/// project's folder.
pub type Opener = Arc<
    dyn Fn(OpenRequest) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

/// The projects open in the app, shared between the app and the head agent's tools.
#[derive(Clone, Default)]
pub struct Directory {
    entries: Arc<RwLock<Vec<ProjectEntry>>>,
    opener: Arc<RwLock<Option<Opener>>>,
}

/// A project's name: its folder's name.
pub fn project_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| root.display().to_string())
}

impl Directory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Let the head agent open and create projects, through the app.
    pub async fn set_opener(&self, opener: Opener) {
        *self.opener.write().await = Some(opener);
    }

    /// Open a project for the head agent. Answers its folder.
    pub async fn open(&self, request: OpenRequest) -> Result<String, String> {
        let opener = self
            .opener
            .read()
            .await
            .clone()
            .ok_or("projects can't be opened from here")?;
        opener(request).await
    }

    /// Add a project, or replace the one at the same folder.
    pub async fn insert(&self, root: PathBuf, harness: Arc<Harness>) {
        let mut entries = self.entries.write().await;
        entries.retain(|entry| entry.root != root);
        entries.push(ProjectEntry {
            name: project_name(&root),
            root,
            harness,
        });
        entries.sort_by_key(|entry| entry.name.to_lowercase());
    }

    pub async fn remove(&self, root: &Path) {
        self.entries
            .write()
            .await
            .retain(|entry| entry.root != root);
    }

    pub async fn entries(&self) -> Vec<ProjectEntry> {
        self.entries.read().await.clone()
    }

    /// The project `wanted` names: its folder name (any case), or its full path.
    pub async fn find(&self, wanted: &str) -> Option<ProjectEntry> {
        let wanted = wanted.trim().trim_end_matches('/');
        let entries = self.entries.read().await;
        entries
            .iter()
            .find(|entry| entry.root.as_os_str() == wanted)
            .or_else(|| {
                entries
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case(wanted))
            })
            .cloned()
    }

    /// Every project with what is going on in it, for the head agent.
    pub async fn summaries(&self) -> Vec<ProjectSummary> {
        let mut out = Vec::new();
        for entry in self.entries().await {
            let workers = entry.harness.workers().await;
            out.push(ProjectSummary {
                name: entry.name.clone(),
                path: entry.root.display().to_string(),
                running_workers: workers.iter().filter(|w| !w.status.is_terminal()).count(),
                to_review: entry.harness.pending_merges().await.len(),
            });
        }
        out
    }

    /// The names, for the head agent's brief and its error messages.
    pub async fn names(&self) -> Vec<String> {
        self.entries
            .read()
            .await
            .iter()
            .map(|entry| entry.name.clone())
            .collect()
    }
}

/// What the one head agent is told about working across projects.
pub fn head_brief(projects: &[String]) -> String {
    let list = if projects.is_empty() {
        "No projects are open yet. Projects the person had open reopen in the background \
         just after you start, and a line with a later message lists them once they are \
         back; if the person asks before then, call list_projects rather than saying they have none. They add a project \
         with the + in the sidebar."
            .to_string()
    } else {
        format!("Their projects right now: {}.", projects.join(", "))
    };
    format!(
        "\n\nWhere you are: Meridian's home folder. You are the person's one head agent, \
         for everything: general work (questions, drafts, research) and every software \
         project they have added. There is no separate head agent per project. {list} \
         To work in a project, pass its name as `project` to delegate, delegate_async, \
         propose_plan, list_roles, check_workers, collect, revise and request_merge; each \
         project has its own fleet, branches and checks. Leave `project` out for work that \
         belongs to no project: it is done here, in the home folder. When the person names \
         a project, or the work plainly belongs to one, use it; when it could be several, \
         ask. The list may have grown since this was written: call list_projects when the \
         person names a project not listed here, or to see what is running in each. \
         Notices about a project's workers start with its name in brackets. Work that \
         spans repositories (an API and the app that calls it, say) is one delegation per \
         project, each with its own `project`; started with delegate_async they run at \
         the same time. When the person asks for a new repository or project, make it with \
         add_project and `new_name`; when they point at a folder that isn't a project yet, \
         add it with add_project and `path`. Either is ready for delegation straight away."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brief_names_the_projects_or_says_there_are_none() {
        assert!(head_brief(&[]).contains("list_projects rather than"));
        let brief = head_brief(&["shop".into(), "site".into()]);
        assert!(brief.contains("shop, site"));
        assert!(brief.contains("`project`"));
    }

    #[test]
    fn a_project_is_named_after_its_folder() {
        assert_eq!(project_name(Path::new("/Users/z/code/shop")), "shop");
    }
}
