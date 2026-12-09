//! Watchers: the window's timer drives a pass per open project; findings are started or
//! dismissed from the inbox, and configured in Settings › Watchers.

use crate::commands::sessions::{harness_for, key_for};
use crate::{AppState, Head};
use harness_core::engine::{HeadDelivery, WatchStatus};
use harness_core::watch::WatchConfig;
use tauri::State;

#[tauri::command]
pub(crate) async fn watch_status(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<WatchStatus, String> {
    let harness = harness_for(&state, project).await?;
    harness.watch_status().await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn watch_save(
    state: State<'_, AppState>,
    config: WatchConfig,
    project: Option<String>,
) -> Result<(), String> {
    let harness = harness_for(&state, project).await?;
    harness
        .save_watch_config(&config)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// One pass for one project. Returns how many things it started.
///
/// The project lock is not held while it looks at GitHub, which takes seconds; only to
/// hand the head agent its messages afterwards.
#[tauri::command]
pub(crate) async fn watch_tick(
    state: State<'_, AppState>,
    utc_offset_mins: i32,
    force: Option<bool>,
    project: Option<String>,
) -> Result<usize, String> {
    let key = key_for(&state, project.clone()).await?;
    let harness = harness_for(&state, Some(key.clone())).await?;
    let deliveries = harness
        .watch_tick(utc_offset_mins, force.unwrap_or(false))
        .await
        .map_err(|e| format!("{e:#}"))?;
    let count = deliveries.len();
    for delivery in deliveries {
        deliver(&state, &key, delivery).await;
    }
    Ok(count)
}

#[tauri::command]
pub(crate) async fn watch_start(
    state: State<'_, AppState>,
    id: String,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    let harness = harness_for(&state, Some(key.clone())).await?;
    if let Some(delivery) = harness
        .start_finding(&id)
        .await
        .map_err(|e| format!("{e:#}"))?
    {
        deliver(&state, &key, delivery).await;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn watch_dismiss(
    state: State<'_, AppState>,
    id: String,
    project: Option<String>,
) -> Result<(), String> {
    let harness = harness_for(&state, project).await?;
    harness
        .dismiss_finding(&id)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Send a finding's message to the project's head agent. One that can't arrive (the
/// head agent is suspended) goes back to waiting, rather than looking done.
async fn deliver(state: &AppState, key: &str, delivery: HeadDelivery) {
    let failed = {
        let mut projects = state.projects.lock().await;
        match projects.get_mut(key) {
            Some(session) => match &mut session.head {
                Head::Live(orchestrator) => orchestrator
                    .send_routed(&delivery.text, &[], None)
                    .await
                    .err()
                    .map(|e| format!("{e:#}")),
                _ => Some("the head agent is suspended; open the project to send it".into()),
            },
            None => Some("the project closed".into()),
        }
    };
    if let Some(why) = failed {
        if let Ok(harness) = harness_for(state, Some(key.to_string())).await {
            let _ = harness.reopen_finding(&delivery.finding_id, &why).await;
        }
    }
}
