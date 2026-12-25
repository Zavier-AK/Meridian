//! The delegation tools, exposed to the orchestrator over MCP.
//!
//! This is what makes the head agent a supervisor rather than a chat window: Claude Code
//! natively supports `"type": "http"` MCP servers, so `--mcp-config` pointed at this
//! server turns `delegate(...)` into a first-class tool call. Nothing anywhere parses
//! intent out of prose.
//!
//! The server binds to loopback on an ephemeral port behind a bearer token generated per
//! session. It is a local privilege boundary, not a public API: anything that can reach
//! it can spend the subscription.

use anyhow::{Context, Result};
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{tool, tool_router};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;

use crate::engine::Harness;

/// Prefix Claude Code gives this server's tools once connected.
pub const SERVER_NAME: &str = "harness";

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DelegateParams {
    /// Which role to hand the work to. Call `list_roles` first if unsure.
    pub role: String,
    /// The task, written as a self-contained brief: the worker has its own context
    /// window and cannot see this conversation.
    pub task: String,
    /// Repository-relative paths the worker should read first.
    #[serde(default)]
    pub context_files: Vec<String>,
    /// The project to work in, by name (see list_projects). Leave it out for work in
    /// the home folder, which belongs to no project.
    #[serde(default)]
    pub project: Option<String>,
    /// How hard its change is checked before the person sees it: `quick` for a small,
    /// low-stakes edit (typo, copy, config value), `thorough` where a mistake is
    /// expensive (data, money, security, public APIs). Leave it out for most work; the
    /// change itself decides, and sensitive changes are always thorough.
    #[serde(default)]
    pub rigor: Option<crate::rigor::Rigor>,
    /// For work that changes files: what must be true for it to be finished, as two to
    /// five short points someone could check in the result ("an empty cart shows a
    /// message", "`npm test` passes"), taken from what the person asked for. The worker
    /// is given them, a reviewer answers each one, and the person sees the answers.
    /// Leave it out for reviews, investigations and trivial edits.
    #[serde(default)]
    pub done_when: Vec<String>,
    /// `easy` for a small, fully specified change in one place (runs on a lighter model),
    /// `hard` for work that needs design or real digging (a stronger one). Leave it out
    /// for the rest, or when unsure: Meridian then judges by the wording.
    #[serde(default)]
    pub difficulty: Option<crate::difficulty::Difficulty>,
}

impl DelegateParams {
    /// The worker's brief: the task, with what was agreed "done" means.
    fn brief(&self) -> String {
        let task = crate::difficulty::with_line(&self.task, self.difficulty);
        crate::done::with_points(&task, &self.done_when)
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PlanParams {
    /// A few words: what the plan achieves.
    pub title: String,
    /// Two or three sentences: the approach, and anything the person should weigh.
    #[serde(default)]
    pub summary: String,
    /// The steps, each one worker's job.
    pub steps: Vec<crate::plan::StepInput>,
    /// The project to work in, by name (see list_projects). Leave it out for work in
    /// the home folder, which belongs to no project.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct WorkerIdParams {
    pub worker_id: String,
    /// The project to work in, by name (see list_projects). Leave it out for work in
    /// the home folder, which belongs to no project.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ReviseParams {
    /// The finished worker whose change needs another pass.
    pub worker_id: String,
    /// What to fix, specifically: the failing check and its output, or what the result
    /// is missing. The worker sees this and its own earlier work, not this conversation.
    pub feedback: String,
    /// The project to work in, by name (see list_projects). Leave it out for work in
    /// the home folder, which belongs to no project.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct CheckParams {
    /// Restrict to these workers. Omit for all of them.
    #[serde(default)]
    pub worker_ids: Vec<String>,
    /// The project to work in, by name (see list_projects). Leave it out for work in
    /// the home folder, which belongs to no project.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AddProjectParams {
    /// A folder that already exists, such as "~/code/shop", inside the person's home
    /// folder. Give this or `new_name`.
    #[serde(default)]
    pub path: Option<String>,
    /// The name of a new repository to make, in a few words ("weather app" becomes the
    /// folder `weather-app`). Give this or `path`.
    #[serde(default)]
    pub new_name: Option<String>,
    /// With `new_name`: the folder to make it in, such as "~/code". ~/Projects if left out.
    #[serde(default)]
    pub parent: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ProjectParams {
    /// The project whose fleet to list, by name. Leave it out for the home folder's.
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct RoleSummary {
    pub name: String,
    pub provider: String,
    pub model: Option<String>,
    pub isolation: String,
    pub can_edit_files: bool,
    pub brief: Option<String>,
    /// False when the backend is missing or unreachable. Delegating anyway will fail.
    pub available: bool,
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct WorkerSummary {
    pub worker_id: String,
    pub role: String,
    pub status: String,
    pub summary: String,
    pub is_error: bool,
    pub files_changed: usize,
    /// Set once the worker's changes are on a branch that could be landed.
    pub branch: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Checks on a proposed merge: "verifying", or the risk level and why. A failure here
    /// is worth delegating a fix for before the person reviews it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
}

impl From<crate::engine::WorkerRecord> for WorkerSummary {
    fn from(record: crate::engine::WorkerRecord) -> Self {
        Self {
            worker_id: record.id,
            role: record.role,
            // The wire name (`awaiting_approval`), not the Debug one (`awaitingapproval`).
            status: serde_json::to_value(record.status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
            summary: record.summary,
            is_error: record.is_error,
            files_changed: record.diff.as_ref().map(|d| d.files_changed).unwrap_or(0),
            branch: record.branch,
            input_tokens: record.usage.total_input(),
            output_tokens: record.usage.output_tokens,
            verification: None,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MergeRequestResult {
    pub worker_id: String,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub files: Vec<String>,
    /// Always false: the request is queued for a human, never applied here.
    pub merged: bool,
    pub note: String,
}

/// A delegation that failed before it ran — surfaced as a tool result rather than a
/// protocol error, so the orchestrator can read the reason and pick another role instead
/// of the turn dying.
fn failed_summary(role: String, err: anyhow::Error) -> WorkerSummary {
    WorkerSummary {
        worker_id: String::new(),
        role,
        status: "failed".into(),
        summary: format!("{err:#}"),
        is_error: true,
        files_changed: 0,
        branch: None,
        input_tokens: 0,
        output_tokens: 0,
        verification: None,
    }
}

fn awaiting_approval(worker_id: String, role: String) -> WorkerSummary {
    WorkerSummary {
        worker_id,
        role,
        status: "awaiting_approval".into(),
        summary: "The person approves each delegation in this project. This one starts when \
                  they approve it, and you will be told how it ends. Do not wait or poll for \
                  it; carry on, or end your turn."
            .into(),
        is_error: false,
        files_changed: 0,
        branch: None,
        input_tokens: 0,
        output_tokens: 0,
        verification: None,
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct NotesSearchParams {
    /// What you're about to work on, in a few words: "tauri window dragging".
    pub query: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ScreenshotParams {
    /// A page served on this machine, such as the dev server: "http://localhost:5173/".
    pub url: String,
    /// Viewport width in pixels; 1280 if left out.
    pub width: Option<u32>,
    /// Viewport height in pixels; 800 if left out.
    pub height: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct NotePathParams {
    /// The note's path in the notes folder, as search gave it: "topics/tauri-gotchas.md".
    pub path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct NoteWriteParams {
    /// Under projects/ or topics/, ending in .md.
    pub path: String,
    /// Markdown. With mode "replace" (the default), the whole note: read it first and
    /// keep what still holds. With "append", lines to add at the end.
    pub content: String,
    /// "replace" or "append".
    #[serde(default)]
    pub mode: Option<String>,
}

/// A worker's report as `check_workers` gives it: enough to see how it went.
const STATUS_SUMMARY_CHARS: usize = 400;
/// A worker's report as `delegate` and `collect` give it. A worker can end with pages of
/// output; every character of it would sit in the head agent's context for the rest of
/// the conversation, so past this it is cut, and says so.
const RESULT_CHARS: usize = 8_000;
/// Finished workers `check_workers` lists when asked about none in particular.
const RECENT_FINISHED: usize = 8;

/// `text`, cut to at most `max` characters at a character boundary, marked when cut.
pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!(
        "{cut}… [cut short; {} characters in all]",
        text.chars().count()
    )
}

/// The workers worth listing unasked: every one still going, and the few that finished
/// most recently — not every worker the session has ever had.
fn recent_workers(
    all: Vec<crate::engine::WorkerRecord>,
    numbers: &std::collections::HashMap<String, u32>,
) -> Vec<crate::engine::WorkerRecord> {
    let order = |w: &crate::engine::WorkerRecord| numbers.get(&w.id).copied().unwrap_or(u32::MAX);
    let (live, mut done): (Vec<_>, Vec<_>) = all.into_iter().partition(|w| !w.status.is_terminal());
    done.sort_by_key(|w| std::cmp::Reverse(order(w)));
    done.truncate(RECENT_FINISHED);
    let mut out: Vec<_> = live.into_iter().chain(done).collect();
    out.sort_by_key(order);
    out
}

/// How long the head agent's CLI waits on one of these tools, in milliseconds: three
/// hours. See [`McpServer::claude_mcp_config_with`].
pub const TOOL_TIMEOUT_MS: u64 = 3 * 60 * 60 * 1000;

#[derive(Clone)]
pub struct HarnessTools {
    harness: Arc<Harness>,
}

#[tool_router(server_handler)]
impl HarnessTools {
    pub fn new(harness: Arc<Harness>) -> Self {
        Self { harness }
    }

    /// The engine a call is about: the named project's, or this one's when none is named.
    /// A name that matches no project is an error the head agent can read and correct.
    async fn target(&self, project: Option<&str>) -> Result<Arc<Harness>, String> {
        let Some(wanted) = project.map(str::trim).filter(|p| !p.is_empty()) else {
            return Ok(Arc::clone(&self.harness));
        };
        if wanted.eq_ignore_ascii_case("home") {
            return Ok(Arc::clone(&self.harness));
        }
        let Some(directory) = self.harness.directory().await else {
            return Err(format!(
                "there is no project `{wanted}` here; leave `project` out"
            ));
        };
        match directory.find(wanted).await {
            Some(entry) => Ok(entry.harness),
            None => {
                let names = directory.names().await;
                Err(if names.is_empty() {
                    format!(
                        "no project called `{wanted}`: the person hasn't added any projects \
                         yet. Ask them to add it with the + in the sidebar."
                    )
                } else {
                    format!(
                        "no project called `{wanted}`. The projects are: {}. If it is \
                         another folder, ask the person to add it with the + in the sidebar.",
                        names.join(", ")
                    )
                })
            }
        }
    }

    /// [`Self::target`] for a tool about one worker. With no `project`, a worker id home
    /// doesn't know is looked for in every project: the id names the worker on its own,
    /// and a merge request that failed for leaving the project out helped nobody.
    async fn target_for_worker(
        &self,
        project: Option<&str>,
        worker_id: &str,
    ) -> Result<Arc<Harness>, String> {
        let named = project.map(str::trim).is_some_and(|p| !p.is_empty());
        let home = self.target(project).await?;
        if named || home.worker(worker_id).await.is_some() {
            return Ok(home);
        }
        if let Some(directory) = self.harness.directory().await {
            for entry in directory.entries().await {
                if entry.harness.worker(worker_id).await.is_some() {
                    return Ok(entry.harness);
                }
            }
        }
        Ok(home)
    }

    async fn open_project(
        &self,
        request: crate::directory::OpenRequest,
    ) -> Json<serde_json::Value> {
        let Some(directory) = self.harness.directory().await else {
            return Json(serde_json::json!({
                "error": "projects can only be added from Meridian's home chat"
            }));
        };
        match directory.open(request).await {
            Ok(root) => Json(serde_json::json!({
                "project": crate::directory::project_name(std::path::Path::new(&root)),
                "path": root,
                "note": "Added. Pass this name as `project` to work in it."
            })),
            Err(error) => Json(serde_json::json!({ "error": error })),
        }
    }

    #[tool(
        name = "list_projects",
        description = "List the person's projects: each one's name, folder, how many \
                       workers are running in it and how many changes wait for review. \
                       Pass a project's name as `project` to the delegation tools to work \
                       in it."
    )]
    async fn list_projects(&self) -> Json<serde_json::Value> {
        match self.harness.directory().await {
            Some(directory) => Json(serde_json::json!({ "projects": directory.summaries().await })),
            None => Json(serde_json::json!({ "projects": [] })),
        }
    }

    #[tool(
        name = "add_project",
        description = "Add a project to the person's projects, so you can delegate to it at \
                       once with `project`. Either a folder that exists (`path`: a repository \
                       they cloned, say), set up with whatever it lacks (git, a first commit, \
                       the default fleet), or a brand-new repository (`new_name`, and \
                       optionally `parent`) with git, a first commit and the default fleet. \
                       Make a new one only when the person asks for it. Returns its name and \
                       folder."
    )]
    async fn add_project(
        &self,
        Parameters(params): Parameters<AddProjectParams>,
    ) -> Json<serde_json::Value> {
        use crate::directory::OpenRequest;
        let request = match (params.path, params.new_name) {
            (Some(path), None) => OpenRequest::Existing { path },
            (None, Some(name)) => OpenRequest::New {
                name,
                parent: params.parent,
            },
            _ => {
                return Json(serde_json::json!({
                    "error": "give either `path` (a folder that exists) or `new_name` (a new repository)"
                }))
            }
        };
        self.open_project(request).await
    }

    #[tool(
        name = "list_roles",
        description = "List the worker roles available for delegation, with the model \
                       behind each, whether it can edit files, and what it is for. Roles \
                       marked available=false have a missing or unreachable backend and \
                       will fail if you delegate to them. Call this before delegating if \
                       you are unsure which role fits."
    )]
    async fn list_roles(
        &self,
        Parameters(params): Parameters<ProjectParams>,
    ) -> Json<serde_json::Value> {
        let harness = match self.target(params.project.as_deref()).await {
            Ok(harness) => harness,
            Err(error) => return Json(serde_json::json!({ "error": error })),
        };
        let roles: Vec<RoleSummary> = harness
            .list_roles_probed()
            .await
            .into_iter()
            .map(|r| RoleSummary {
                name: r.name,
                provider: r.provider,
                model: r.model,
                isolation: r.isolation,
                can_edit_files: r.can_edit_files,
                brief: r.brief,
                available: r.available.unwrap_or(true),
                unavailable_reason: r.unavailable_reason,
            })
            .collect();
        Json(serde_json::to_value(roles).unwrap_or_default())
    }

    #[tool(
        name = "delegate",
        description = "Hand a task to a worker and wait for it to finish. The worker runs \
                       in its own context window and returns only its result, so write the \
                       task as a self-contained brief. Prefer this over doing the work \
                       yourself: workers are cheaper and run in isolated workspaces."
    )]
    async fn delegate(
        &self,
        Parameters(params): Parameters<DelegateParams>,
    ) -> Json<WorkerSummary> {
        let brief = params.brief();
        let harness = match self.target(params.project.as_deref()).await {
            Ok(harness) => harness,
            Err(error) => return Json(failed_summary(params.role, anyhow::anyhow!(error))),
        };
        // Under the `Ask` autonomy level the person approves each delegation. Waiting for
        // them inside this call would time out, so it returns at once instead.
        if harness.autonomy().await.delegation_needs_approval() {
            return Json(
                match harness
                    .queue_for_approval_with(
                        &params.role,
                        &brief,
                        params.context_files,
                        params.rigor,
                    )
                    .await
                {
                    Ok(worker_id) => awaiting_approval(worker_id, params.role),
                    Err(err) => failed_summary(params.role, err),
                },
            );
        }
        match harness
            .delegate_with(&params.role, &brief, params.context_files, params.rigor)
            .await
        {
            Ok(record) => {
                harness.propose_finished(&record).await;
                let mut summary = WorkerSummary::from(record);
                summary.summary = clip(&summary.summary, RESULT_CHARS);
                Json(summary)
            }
            Err(err) => Json(failed_summary(params.role, err)),
        }
    }

    #[tool(
        name = "delegate_async",
        description = "Start a worker and return its id immediately, without waiting. Use \
                       this to fan several workers out in parallel. You are sent a message \
                       when each one finishes, so do not poll: end your turn once they are \
                       started, and read a result with collect when its message arrives."
    )]
    async fn delegate_async(
        &self,
        Parameters(params): Parameters<DelegateParams>,
    ) -> Json<serde_json::Value> {
        let brief = params.brief();
        let harness = match self.target(params.project.as_deref()).await {
            Ok(harness) => harness,
            Err(error) => return Json(serde_json::json!({ "error": error })),
        };
        if harness.autonomy().await.delegation_needs_approval() {
            return Json(
                match harness
                    .queue_for_approval_with(
                        &params.role,
                        &brief,
                        params.context_files,
                        params.rigor,
                    )
                    .await
                {
                    Ok(worker_id) => {
                        serde_json::to_value(awaiting_approval(worker_id, params.role))
                            .unwrap_or_default()
                    }
                    Err(err) => serde_json::json!({ "error": format!("{err:#}") }),
                },
            );
        }
        match harness
            .delegate_async_with(&params.role, &brief, params.context_files, params.rigor)
            .await
        {
            Ok(worker_id) => {
                Json(serde_json::json!({ "worker_id": worker_id, "status": "queued" }))
            }
            Err(err) => Json(serde_json::json!({ "error": format!("{err:#}") })),
        }
    }

    #[tool(
        name = "check_workers",
        description = "Report the status of workers, briefly: each summary is cut short, \
                       and collect reads one in full. Pass worker_ids to ask about \
                       particular workers; with none, only those still running or finished \
                       recently are listed. Statuses are queued, blocked, preparing, \
                       running, done, failed, or cancelled."
    )]
    async fn check_workers(
        &self,
        Parameters(params): Parameters<CheckParams>,
    ) -> Json<serde_json::Value> {
        let harness = match self.target(params.project.as_deref()).await {
            Ok(harness) => harness,
            Err(error) => return Json(serde_json::json!({ "error": error })),
        };
        let all = harness.workers().await;
        let filtered = if params.worker_ids.is_empty() {
            recent_workers(all, &harness.worker_numbers().await)
        } else {
            all.into_iter()
                .filter(|w| params.worker_ids.contains(&w.id))
                .collect()
        };
        let mut summaries = Vec::with_capacity(filtered.len());
        for record in filtered {
            let mut summary = WorkerSummary::from(record);
            summary.summary = clip(&summary.summary, STATUS_SUMMARY_CHARS);
            summary.verification = harness.verification_line(&summary.worker_id).await;
            summaries.push(summary);
        }
        Json(serde_json::to_value(summaries).unwrap_or_default())
    }

    #[tool(
        name = "collect",
        description = "Read a finished worker's result, including what it changed. Returns \
                       the worker's current state if it is still running."
    )]
    async fn collect(
        &self,
        Parameters(params): Parameters<WorkerIdParams>,
    ) -> Json<serde_json::Value> {
        let harness = match self
            .target_for_worker(params.project.as_deref(), &params.worker_id)
            .await
        {
            Ok(harness) => harness,
            Err(error) => return Json(serde_json::json!({ "error": error })),
        };
        match harness.worker(&params.worker_id).await {
            Some(record) => {
                let mut summary = WorkerSummary::from(record);
                summary.summary = clip(&summary.summary, RESULT_CHARS);
                summary.verification = harness.verification_line(&summary.worker_id).await;
                Json(serde_json::to_value(summary).unwrap_or_default())
            }
            None => Json(serde_json::json!({
                "error": format!("no worker `{}`", params.worker_id)
            })),
        }
    }

    #[tool(
        name = "propose_plan",
        description = "Run work with more than one step as a plan, instead of delegating the \
                       steps yourself. Each step is one worker's job: an id, a short title, a \
                       role, a self-contained task, and the ids of steps that must land before \
                       it (depends_on). Set depends_on whenever a step needs another's \
                       changes: steps without it run at the same time, each on its own copy \
                       of the code. Returns at once. The harness starts the steps itself, \
                       shows them on a board, and tells you how the plan ends; only when the \
                       person has set the dial to Ask does it wait for them to run it first. \
                       Proposing again replaces a plan still waiting."
    )]
    async fn propose_plan(
        &self,
        Parameters(params): Parameters<PlanParams>,
    ) -> Json<serde_json::Value> {
        let harness = match self.target(params.project.as_deref()).await {
            Ok(harness) => harness,
            Err(error) => return Json(serde_json::json!({ "error": error })),
        };
        match harness
            .propose_or_run_plan(&params.title, &params.summary, params.steps)
            .await
        {
            Ok(plan) if plan.status == crate::plan::PlanStatus::Running => {
                Json(serde_json::json!({
                    "plan_id": plan.id,
                    "status": "running",
                    "note": "The harness is running its steps; the person can follow or stop \
                             it on the board. Do not delegate its steps yourself. End your \
                             turn; you will be told how it ends."
                }))
            }
            Ok(plan) => Json(serde_json::json!({
                "plan_id": plan.id,
                "status": "waiting for the person",
                "note": "They have the dial on Ask, so it runs only when they choose to run \
                         it, possibly after editing it. Do not delegate its steps yourself. \
                         End your turn; you will be told if they comment, and how it ends if \
                         they run it."
            })),
            Err(err) => Json(serde_json::json!({ "error": format!("{err:#}") })),
        }
    }

    #[tool(
        name = "notes_search",
        description = "Search the notes from earlier work, in this project and others: \
                       decisions, conventions, gotchas. Returns the best few as snippets. \
                       Read one in full with notes_read only when its snippet is relevant."
    )]
    async fn notes_search(
        &self,
        Parameters(params): Parameters<NotesSearchParams>,
    ) -> Json<serde_json::Value> {
        match self.harness.notes().await {
            Some(notes) => Json(serde_json::json!({ "results": notes.search(&params.query, 6) })),
            None => Json(serde_json::json!({ "error": "notes are turned off in Settings" })),
        }
    }

    #[tool(
        name = "screenshot",
        description = "Take a screenshot of a page served on this machine (the dev server, a \
                       preview: http://localhost:PORT/...) and see it. Use it to check what \
                       a change looks like before telling the person it's done. The person \
                       sees every screenshot in the chat too. Only localhost pages; it uses \
                       the Chrome installed on this Mac."
    )]
    async fn screenshot(
        &self,
        Parameters(params): Parameters<ScreenshotParams>,
    ) -> rmcp::model::CallToolResult {
        use base64::Engine as _;
        use rmcp::model::{CallToolResult, ContentBlock};
        let (width, height) = (params.width.unwrap_or(1280), params.height.unwrap_or(800));
        match crate::screenshot::capture(&params.url, width, height).await {
            Ok(png) => CallToolResult::success(vec![
                ContentBlock::image(
                    base64::engine::general_purpose::STANDARD.encode(png),
                    "image/png",
                ),
                ContentBlock::text(format!("{} at {width}×{height}", params.url)),
            ]),
            Err(err) => CallToolResult::error(vec![ContentBlock::text(format!("{err:#}"))]),
        }
    }

    #[tool(
        name = "notes_read",
        description = "Read one note in full, by the path search gave."
    )]
    async fn notes_read(
        &self,
        Parameters(params): Parameters<NotePathParams>,
    ) -> Json<serde_json::Value> {
        let Some(notes) = self.harness.notes().await else {
            return Json(serde_json::json!({ "error": "notes are turned off in Settings" }));
        };
        match notes.read(&params.path) {
            Ok(text) => Json(serde_json::json!({ "path": params.path, "text": text })),
            Err(err) => Json(serde_json::json!({ "error": format!("{err:#}") })),
        }
    }

    #[tool(
        name = "notes_write",
        description = "Record something a later session will need: a decision and why, a \
                       convention, a gotcha. projects/<name>.md for this project, \
                       topics/<topic>.md for know-how that applies elsewhere. A few lines, \
                       not a transcript; replace a note with an edited version rather than \
                       appending duplicates. The person sees every write."
    )]
    async fn notes_write(
        &self,
        Parameters(params): Parameters<NoteWriteParams>,
    ) -> Json<serde_json::Value> {
        let mode = match params.mode.as_deref() {
            None | Some("replace") => crate::notes::WriteMode::Replace,
            Some("append") => crate::notes::WriteMode::Append,
            Some(other) => {
                return Json(
                    serde_json::json!({ "error": format!("mode `{other}`: use replace or append") }),
                )
            }
        };
        match self
            .harness
            .write_note(&params.path, &params.content, mode)
            .await
        {
            Ok(written) => Json(serde_json::to_value(written).unwrap_or_default()),
            Err(err) => Json(serde_json::json!({ "error": format!("{err:#}") })),
        }
    }

    #[tool(
        name = "revise",
        description = "Send a finished worker's change back to the same worker for another \
                       pass on its own branch, with what to fix. Use it when its checks \
                       failed or its result misses something, rather than delegating a fresh \
                       worker that would start without the change. Its proposed merge is \
                       withdrawn while it works and proposed (and checked) again after. You \
                       are sent a notice when it finishes. At most twice per change."
    )]
    async fn revise(
        &self,
        Parameters(params): Parameters<ReviseParams>,
    ) -> Json<serde_json::Value> {
        let harness = match self
            .target_for_worker(params.project.as_deref(), &params.worker_id)
            .await
        {
            Ok(harness) => harness,
            Err(error) => return Json(serde_json::json!({ "error": error })),
        };
        if harness.autonomy().await.delegation_needs_approval() {
            return Json(serde_json::json!({
                "error": "the person has the dial on Ask, so changes go back only from them: \
                          tell them what should change, and they can send it back from its review"
            }));
        }
        match harness
            .revise_from_head(&params.worker_id, &params.feedback)
            .await
        {
            Ok(revision) => Json(serde_json::json!({
                "worker_id": params.worker_id,
                "status": "revising",
                "revision": revision,
                "note": "Working on it on the same branch. You will be sent a notice when it \
                         finishes; end your turn rather than waiting."
            })),
            Err(err) => Json(serde_json::json!({ "error": format!("{err:#}") })),
        }
    }

    #[tool(
        name = "request_merge",
        description = "Propose landing a worker's changes. This does NOT merge: it queues \
                       the diff for the human to review and approve in the app. A worker \
                       that finishes with changes is proposed by itself, so this is for a \
                       failed or stopped worker's partial change. The work is not landed \
                       until the human approves it."
    )]
    async fn request_merge(
        &self,
        Parameters(params): Parameters<WorkerIdParams>,
    ) -> Json<serde_json::Value> {
        let harness = match self
            .target_for_worker(params.project.as_deref(), &params.worker_id)
            .await
        {
            Ok(harness) => harness,
            Err(error) => return Json(serde_json::json!({ "error": error })),
        };
        match harness.request_merge(&params.worker_id).await {
            Ok(diff) => Json(
                serde_json::to_value(MergeRequestResult {
                    worker_id: params.worker_id,
                    files_changed: diff.files_changed,
                    insertions: diff.insertions,
                    deletions: diff.deletions,
                    files: diff.files,
                    merged: false,
                    note: "Queued for human review. Nothing is landed until it is approved \
                           in the app. It is being checked (tests, an independent review) in the \
                           meantime; `check_workers` shows the result, and a failure is worth \
                           delegating a fix for."
                        .into(),
                })
                .unwrap_or_default(),
            ),
            Err(err) => Json(serde_json::json!({ "error": format!("{err:#}") })),
        }
    }
}

/// A running MCP server: the address and token the orchestrator needs to reach it.
pub struct McpServer {
    pub addr: SocketAddr,
    pub token: String,
    /// The name its tools appear under: `mcp__<name>__<tool>`.
    pub name: &'static str,
    shutdown: tokio::sync::oneshot::Sender<()>,
    handle: tokio::task::JoinHandle<()>,
}

impl McpServer {
    pub fn url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }

    /// The `--mcp-config` JSON that points the Claude CLI at this server.
    pub fn claude_mcp_config(&self) -> String {
        self.claude_mcp_config_with(&Default::default())
    }

    /// Ours plus the user's servers, in one config. Ours is written last so a user entry
    /// can never replace the delegation server (the name is also refused on the way in).
    pub fn claude_mcp_config_with(
        &self,
        others: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> String {
        let mut servers: serde_json::Map<String, serde_json::Value> = others
            .iter()
            .map(|(name, config)| (name.clone(), config.clone()))
            .collect();
        servers.insert(
            self.name.to_string(),
            serde_json::json!({
                "type": "http",
                "url": self.url(),
                "headers": { "Authorization": format!("Bearer {}", self.token) },
                // A synchronous `delegate` is silent until its worker finishes. Claude
                // Code abandons an HTTP tool call after five quiet minutes unless the
                // server sets its own timeout, which also becomes the floor for that
                // idle check. Long enough for any real worker, short of forever.
                "timeout": TOOL_TIMEOUT_MS,
            }),
        );
        serde_json::json!({ "mcpServers": servers }).to_string()
    }

    /// Tool names to pass to `--allowedTools` so delegation needs no approval prompt.
    pub fn allowed_tool_names() -> Vec<String> {
        [
            "list_projects",
            "add_project",
            "list_roles",
            "delegate",
            "delegate_async",
            "check_workers",
            "collect",
            "request_merge",
            "revise",
            "propose_plan",
            "notes_search",
            "notes_read",
            "notes_write",
            "screenshot",
        ]
        .iter()
        .map(|t| format!("mcp__{SERVER_NAME}__{t}"))
        .collect()
    }

    pub async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let _ = self.handle.await;
    }
}

fn random_token() -> String {
    use rand::Rng;
    let bytes: [u8; 24] = rand::rng().random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Compare two secrets without returning early at the first differing byte, so the time
/// a refusal takes says nothing about how much of the token was right. The length is not
/// hidden; the expected token's length is fixed and public anyway.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// Start the MCP server on an ephemeral loopback port.
pub async fn serve(harness: Arc<Harness>) -> Result<McpServer> {
    serve_on(harness, "127.0.0.1:0".parse().unwrap()).await
}

pub async fn serve_on(harness: Arc<Harness>, bind: SocketAddr) -> Result<McpServer> {
    serve_tools(
        SERVER_NAME,
        move || HarnessTools::new(Arc::clone(&harness)),
        bind,
    )
    .await
}

/// Serve any tool set the same way: loopback, a fresh bearer token, JSON responses.
pub async fn serve_tools<S, F>(name: &'static str, make: F, bind: SocketAddr) -> Result<McpServer>
where
    S: rmcp::ServerHandler + Send + 'static,
    F: Fn() -> S + Send + Sync + 'static,
{
    let token = random_token();

    let service = StreamableHttpService::new(
        move || Ok(make()),
        Arc::new(LocalSessionManager::default()),
        {
            // Request/response tools; no long-lived SSE stream needed.
            let mut config = StreamableHttpServerConfig::default();
            config.json_response = true;
            config
        },
    );

    let expected = format!("Bearer {token}");
    let app = axum::Router::new()
        .route_service("/mcp", service)
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let expected = expected.clone();
                async move {
                    let presented = req
                        .headers()
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default();

                    // Anything that reaches this port can spend the subscription, so an
                    // unauthenticated request is refused rather than merely logged.
                    if !constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
                        return axum::http::Response::builder()
                            .status(axum::http::StatusCode::UNAUTHORIZED)
                            .body(axum::body::Body::from("unauthorized"))
                            .unwrap();
                    }
                    next.run(req).await
                }
            },
        ));

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding the MCP server to {bind}"))?;
    let addr = listener.local_addr()?;

    let (shutdown, rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async {
            let _ = rx.await;
        });
        if let Err(err) = server.await {
            tracing::error!("MCP server stopped: {err}");
        }
    });

    tracing::info!("MCP server `{name}` listening on http://{addr}/mcp");
    Ok(McpServer {
        addr,
        token,
        name,
        shutdown,
        handle,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::WorkerRecord;
    use crate::event::{Usage, WorkerStatus};

    #[test]
    fn tokens_compare_equal_only_when_identical() {
        assert!(constant_time_eq(b"Bearer abc", b"Bearer abc"));
        assert!(!constant_time_eq(b"Bearer abd", b"Bearer abc"));
        assert!(!constant_time_eq(b"Bearer ab", b"Bearer abc"));
        assert!(!constant_time_eq(b"", b"Bearer abc"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn long_reports_are_cut_at_a_character_and_say_so() {
        assert_eq!(clip("short", 10), "short");
        let cut = clip("ééééé", 3);
        assert!(cut.starts_with("ééé… [cut short; 5 characters"), "{cut}");
    }

    fn worker(id: &str, status: WorkerStatus) -> WorkerRecord {
        WorkerRecord {
            id: id.into(),
            role: "builder".into(),
            status,
            task: String::new(),
            summary: String::new(),
            usage: Usage::default(),
            diff: None,
            branch: None,
            is_error: false,
        }
    }

    #[test]
    fn unasked_status_lists_live_workers_and_only_the_latest_finished() {
        let mut all = vec![worker("live", WorkerStatus::Running)];
        let mut numbers = std::collections::HashMap::from([("live".to_string(), 1)]);
        for n in 0..20u32 {
            let id = format!("done-{n}");
            numbers.insert(id.clone(), n + 2);
            all.push(worker(&id, WorkerStatus::Done));
        }
        let listed: Vec<String> = recent_workers(all, &numbers)
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(listed.len(), 1 + RECENT_FINISHED);
        assert_eq!(listed[0], "live");
        assert_eq!(
            listed.last().unwrap(),
            "done-19",
            "in the order they started"
        );
        assert!(!listed.contains(&"done-0".to_string()));
    }
}
