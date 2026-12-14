//! Workers and their changes: merges, checks, revisions, pull requests and delegation approvals.

use crate::commands::sessions::{harness_for, key_for, message_head, HeadMessage};
use crate::AppState;
use harness_core::engine::WorkerRecord;
use harness_core::event::HarnessEvent;
use serde::Serialize;
use tauri::State;

/// The project's workers as events, for a window that opens or returns to it to replay:
/// the rail, the merges waiting and their checks.
#[tauri::command]
pub(crate) async fn worker_snapshot(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<Vec<HarnessEvent>, String> {
    Ok(harness_for(&state, project).await?.snapshot_events().await)
}

#[tauri::command]
pub(crate) async fn list_workers(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<Vec<WorkerRecord>, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.workers().await)
}

#[tauri::command]
pub(crate) async fn pending_merges(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<Vec<(String, String)>, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.pending_merges().await)
}

#[tauri::command]
pub(crate) async fn get_autonomy(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<harness_core::autonomy::Autonomy, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.autonomy().await)
}

/// Move the slider: saved with the project, live at once, and the head agent told —
/// its brief cannot change, but one line keeps it from planning around the old level.
#[tauri::command]
pub(crate) async fn set_autonomy(
    state: State<'_, AppState>,
    level: harness_core::autonomy::Autonomy,
    project: Option<String>,
) -> Result<harness_core::autonomy::Autonomy, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    if session.harness.autonomy().await == level {
        return Ok(level);
    }
    harness_core::autonomy::save(&session.project_root, level).map_err(|e| e.to_string())?;
    session.harness.set_autonomy(level).await;
    drop(projects);
    // The one head agent lives in home and works every project, so it is told whichever
    // project changed (it used to be told only of home's own slider), as Meridian's
    // notice rather than as words the person typed.
    let notice = format!(
        "The person changed how much runs without them: {}.",
        level.summary()
    );
    if let Err(error) = message_head(&state, &key, &notice, HeadMessage::Notify).await {
        tracing::warn!("could not tell the head agent about the autonomy change: {error}");
    }
    Ok(level)
}

#[tauri::command]
pub(crate) async fn approve_delegation(
    state: State<'_, AppState>,
    worker_id: String,
    task: Option<String>,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .approve_delegation(&worker_id, task)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn decline_delegation(
    state: State<'_, AppState>,
    worker_id: String,
    reason: Option<String>,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .decline_delegation(&worker_id, reason.as_deref().unwrap_or_default())
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn undo_merge(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .undo_merge(&worker_id)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Where a proposed merge's checks stand — for a drawer opened after the events passed.
#[tauri::command]
pub(crate) async fn worker_verification(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<Option<harness_core::engine::VerificationState>, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.verification(&worker_id).await)
}

/// The diff a worker left behind, so it can be read before it is landed.
///
/// Capped: a worker that regenerated a lockfile should not be able to wedge the drawer.
#[tauri::command]
pub(crate) async fn worker_patch(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<harness_core::isolation::Patch, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .worker_patch(&worker_id, 2_000)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Send a finished worker's change back with the person's review: it makes another pass on
/// its own branch, and its merge is proposed (and checked) again when it's done.
#[tauri::command]
pub(crate) async fn revise_worker(
    state: State<'_, AppState>,
    worker_id: String,
    note: String,
    comments: Vec<harness_core::revise::ReviewComment>,
    project: Option<String>,
) -> Result<u32, String> {
    harness_for(&state, project)
        .await?
        .revise(&worker_id, &note, &comments)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// What a pull request for a worker's change would say, and whether GitHub is reachable.
#[tauri::command]
pub(crate) async fn pull_request_plan(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<harness_core::publish::PrPlan, String> {
    harness_for(&state, project)
        .await?
        .pull_request_plan(&worker_id)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Push a worker's branch and open its pull request — directly with `gh`, or by opening
/// GitHub's filled-in page in the browser.
#[tauri::command]
pub(crate) async fn open_pull_request(
    state: State<'_, AppState>,
    worker_id: String,
    draft: harness_core::publish::PrDraft,
    project: Option<String>,
) -> Result<harness_core::publish::PullRequest, String> {
    let pr = harness_for(&state, project)
        .await?
        .open_pull_request(&worker_id, &draft)
        .await
        .map_err(|e| format!("{e:#}"))?;
    if pr.via == harness_core::publish::OpenedVia::Browser {
        harness_core::voice::computer::open(&harness_core::voice::computer::Opening::Url(
            pr.url.clone(),
        ))
        .await
        .map_err(|e| format!("pushed, but the browser didn't open: {e:#}"))?;
    }
    Ok(pr)
}

/// The pull request opened from a worker, if any, and its checks when `gh` can read them.
#[tauri::command]
pub(crate) async fn pull_request_status(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<Option<PullRequestView>, String> {
    let harness = harness_for(&state, project).await?;
    let Some(pr) = harness.pull_request(&worker_id).await else {
        return Ok(None);
    };
    let status = if pr.via == harness_core::publish::OpenedVia::Gh {
        harness_core::publish::status(harness.workspaces().project_root(), &pr.url)
            .await
            .ok()
    } else {
        None
    };
    Ok(Some(PullRequestView { pr, status }))
}

#[derive(Serialize)]
pub(crate) struct PullRequestView {
    #[serde(flatten)]
    pr: harness_core::publish::PullRequest,
    status: Option<harness_core::publish::PrStatus>,
}

/// Every change to the code this session knows of, file by file, for the changes sidebar.
#[tauri::command]
pub(crate) async fn changes_overview(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<Vec<harness_core::engine::ChangeGroup>, String> {
    Ok(harness_for(&state, project).await?.changes_overview().await)
}

/// Put a finished worker's change in front of the person for review, from its card.
/// Work that finished cleanly is proposed by itself; this is for the rest (a stopped or
/// failed worker's partial change, or one from before Meridian proposed on its own).
/// Proposing lands nothing.
#[tauri::command]
pub(crate) async fn propose_merge(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<(), String> {
    let harness = harness_for(&state, project).await?;
    harness
        .request_merge(&worker_id)
        .await
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

/// Land a worker's branch. This is the only path that merges, and it exists only here —
/// the model cannot reach it, by design.
#[tauri::command]
pub(crate) async fn approve_merge(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<String, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .approve_merge(&worker_id)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn reject_merge(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .reject_merge(&worker_id)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Stop one worker. Its process is killed and anything it wrote is kept on its branch.
#[tauri::command]
pub(crate) async fn stop_worker(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<bool, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.cancel_worker(&worker_id).await)
}

/// Start a worker held for the usage window now, instead of when the window resets.
#[tauri::command]
pub(crate) async fn start_held_worker(
    state: State<'_, AppState>,
    worker_id: String,
    project: Option<String>,
) -> Result<bool, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.release_hold(&worker_id).await)
}
