//! The night shift.

use crate::commands::sessions::key_for;
use crate::AppState;
use tauri::State;

#[tauri::command]
pub(crate) async fn night_status(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<Option<harness_core::night::NightReport>, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.night_report().await)
}

#[tauri::command]
pub(crate) async fn start_night(
    state: State<'_, AppState>,
    config: harness_core::night::NightConfig,
    project: Option<String>,
) -> Result<harness_core::night::NightReport, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .start_night(config)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn stop_night(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<bool, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.stop_night().await)
}

/// Put the night's kept work up for review, as an ordinary merge proposal.
#[tauri::command]
pub(crate) async fn propose_night(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<String, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .propose_night()
        .await
        .map_err(|e| format!("{e:#}"))
}
