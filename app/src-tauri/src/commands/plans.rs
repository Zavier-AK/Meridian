//! Plans the head agent proposes, and the person's feedback on them.

use crate::commands::sessions::{harness_for, key_for};
use crate::{AppState, Head};
use serde::Deserialize;
use tauri::State;

#[tauri::command]
pub(crate) async fn list_plans(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<Vec<harness_core::plan::Plan>, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session.harness.plans().await)
}

/// Run a plan, with the person's edits to it.
#[tauri::command]
pub(crate) async fn run_plan(
    state: State<'_, AppState>,
    plan_id: String,
    steps: Vec<harness_core::plan::StepInput>,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .run_plan(&plan_id, Some(steps))
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Run a failed plan step again; the steps it held up follow it.
#[tauri::command]
pub(crate) async fn retry_plan_step(
    state: State<'_, AppState>,
    plan_id: String,
    step_id: String,
    project: Option<String>,
) -> Result<(), String> {
    harness_for(&state, project)
        .await?
        .retry_step(&plan_id, &step_id)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn discard_plan(
    state: State<'_, AppState>,
    plan_id: String,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    session
        .harness
        .discard_plan(&plan_id)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[derive(Deserialize)]
pub(crate) struct StepComment {
    step_id: String,
    text: String,
}

/// Send the person's comments on a plan back to the head agent for a revision. Their
/// edits so far are saved first, so the revision starts from what they changed.
#[tauri::command]
pub(crate) async fn plan_feedback(
    state: State<'_, AppState>,
    plan_id: String,
    steps: Vec<harness_core::plan::StepInput>,
    comments: Vec<StepComment>,
    note: String,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    let mut projects = state.projects.lock().await;
    let session = projects
        .get_mut(&key)
        .ok_or("no session for that project")?;
    let plan = session
        .harness
        .edit_plan(&plan_id, steps)
        .await
        .map_err(|e| format!("{e:#}"))?;

    let mut message = format!("The person reviewed your plan \"{}\".", plan.title);
    if !note.trim().is_empty() {
        message.push_str(&format!(" Overall: {}", note.trim()));
    }
    for comment in comments.iter().filter(|c| !c.text.trim().is_empty()) {
        message.push_str(&format!(
            "\n- On step `{}`: {}",
            comment.step_id,
            comment.text.trim()
        ));
    }
    message.push_str(&format!(
        "\nThe plan as it now stands, with their edits: {}\nRevise it and call `propose_plan` \
         again; that replaces this one.",
        serde_json::to_string(&plan.steps.iter().map(|s| &s.input).collect::<Vec<_>>())
            .unwrap_or_default()
    ));
    match &mut session.head {
        Head::Live(orchestrator) => orchestrator
            .send(&message)
            .await
            .map_err(|e| format!("{e:#}")),
        Head::Suspended => Err("the head agent is not running for this project".into()),
    }
}
