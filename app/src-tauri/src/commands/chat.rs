//! Talking to the head agent: turns, images, permission answers and the chat's history.

use crate::commands::sessions::{head_key, key_for, relaunch_head};
use crate::{AppState, Head};
use harness_core::agents::claude::PermissionDecision;
use harness_core::event::HarnessEvent;
use tauri::{AppHandle, Manager, State};

#[tauri::command]
pub(crate) async fn send_turn(
    app: AppHandle,
    state: State<'_, AppState>,
    text: String,
    images: Option<Vec<harness_core::attachments::ImageInput>>,
    project: Option<String>,
    route: Option<harness_core::router::Route>,
) -> Result<(), String> {
    // One head agent, in home, whichever project is in front.
    let _ = project;
    let key = head_key(&state).await?;
    let mut projects = state.projects.lock().await;
    let session = projects
        .get_mut(&key)
        .ok_or("no session for that project")?;

    // A conversation grown too large to carry cheaply is set aside between turns, and the
    // head agent starts afresh with a recap, before this message reaches it. Every request
    // re-reads the whole conversation, so this is what keeps a short question cheap.
    if session.is_live()
        && session.harness.head_needs_fresh_start().await
        && no_permission_waiting(&session.head)
    {
        if let Err(error) = session.harness.set_head_conversation_aside().await {
            tracing::warn!("could not set the head agent's conversation aside: {error:#}");
        } else if let Err(error) = relaunch_head(&app, &key, session).await {
            tracing::warn!("could not start the head agent afresh: {error}");
        }
    }

    let Head::Live(orchestrator) = &mut session.head else {
        return Err(
            "the head agent is not running; use Reconnect in Settings › Claude sign-in".into(),
        );
    };
    orchestrator
        .send_routed(&text, images.as_deref().unwrap_or_default(), route.as_ref())
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Nothing from the head agent is waiting on the person.
fn no_permission_waiting(head: &Head) -> bool {
    match head {
        Head::Live(orchestrator) => orchestrator.pending_permissions().is_empty(),
        Head::Suspended => true,
    }
}

/// An image an agent took, or one the person attached, as a `data:` URL for the chat.
/// Only from that project's `.harness/screenshots/` or `.harness/attachments/`.
#[tauri::command]
pub(crate) async fn read_image(
    state: State<'_, AppState>,
    path: String,
    project: Option<String>,
) -> Result<String, String> {
    let key = key_for(&state, project).await?;
    let root = {
        let projects = state.projects.lock().await;
        let session = projects.get(&key).ok_or("no session for that project")?;
        session.harness.workspaces().project_root().to_path_buf()
    };
    tauri::async_runtime::spawn_blocking(move || {
        harness_core::attachments::read_saved(&root, std::path::Path::new(&path))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))
}

/// Open a pull request's page.
#[tauri::command]
pub(crate) async fn open_link(url: String) -> Result<(), String> {
    if !url.starts_with("https://github.com/") {
        return Err("only GitHub links open from here".into());
    }
    harness_core::voice::computer::open(&harness_core::voice::computer::Opening::Url(url))
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Stop the head agent's current turn. Its conversation survives: the next message
/// carries on from the point it was stopped.
#[tauri::command]
pub(crate) async fn stop_turn(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<(), String> {
    // One head agent, in home, whichever project is in front.
    let _ = project;
    let key = head_key(&state).await?;
    let mut projects = state.projects.lock().await;
    let session = projects
        .get_mut(&key)
        .ok_or("no session for that project")?;
    let Head::Live(orchestrator) = &mut session.head else {
        return Ok(()); // Suspended: nothing is running to stop.
    };
    orchestrator.interrupt().await.map_err(|e| format!("{e:#}"))
}

/// The person's answer to something the head agent asked to do: `allow` once, `always`
/// (remembered for the project), or `deny`.
#[tauri::command]
pub(crate) async fn answer_permission(
    state: State<'_, AppState>,
    project: Option<String>,
    request_id: String,
    decision: PermissionDecision,
) -> Result<(), String> {
    // One head agent, in home, whichever project is in front.
    let _ = project;
    let key = head_key(&state).await?;
    let mut projects = state.projects.lock().await;
    let session = projects
        .get_mut(&key)
        .ok_or("no session for that project")?;
    let Head::Live(orchestrator) = &mut session.head else {
        return Err("the head agent has stopped, so that request has lapsed".into());
    };
    orchestrator
        .answer_permission(&request_id, decision)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Whether the head agent may run commands and edit files in the project without asking.
#[tauri::command]
pub(crate) async fn head_trust(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<bool, String> {
    // One head agent, in home, whichever project is in front.
    let _ = project;
    let key = head_key(&state).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(harness_core::permissions::trusted(&session.project_root))
}

/// Let the head agent run commands and edit files in the project without asking, or make
/// it ask again. Turned on, whatever it is waiting on now is allowed; a head agent that
/// starts later has the tools approved from the outset.
#[tauri::command]
pub(crate) async fn set_head_trust(
    state: State<'_, AppState>,
    project: Option<String>,
    on: bool,
) -> Result<(), String> {
    // One head agent, in home, whichever project is in front.
    let _ = project;
    let key = head_key(&state).await?;
    let mut projects = state.projects.lock().await;
    let session = projects
        .get_mut(&key)
        .ok_or("no session for that project")?;
    harness_core::permissions::set_trusted(&session.project_root, on).map_err(|e| e.to_string())?;
    if on {
        if let Head::Live(orchestrator) = &mut session.head {
            for request_id in orchestrator.pending_permissions() {
                if let Err(error) = orchestrator
                    .answer_permission(&request_id, PermissionDecision::Allow)
                    .await
                {
                    tracing::warn!("could not allow {request_id}: {error:#}");
                }
            }
        }
    }
    Ok(())
}

/// In a trusted project, allow what a running head agent asks for as soon as it asks.
/// (One started after the project was trusted doesn't ask: its tools are approved.)
pub(crate) async fn allow_if_trusted(app: &AppHandle, project: &str, request_id: &str) {
    let state = app.state::<AppState>();
    let mut projects = state.projects.lock().await;
    let Some(session) = projects.get_mut(project) else {
        return;
    };
    if !harness_core::permissions::trusted(&session.project_root) {
        return;
    }
    if let Head::Live(orchestrator) = &mut session.head {
        if let Err(error) = orchestrator
            .answer_permission(request_id, PermissionDecision::Allow)
            .await
        {
            tracing::warn!("could not allow {request_id}: {error:#}");
        }
    }
}

/// The head agent's conversation for a project, so it survives restarts and switching.
#[tauri::command]
pub(crate) async fn chat_history(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<Vec<HarnessEvent>, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .project_history(400)
        .await
        .map_err(|e| format!("{e:#}"))
}
