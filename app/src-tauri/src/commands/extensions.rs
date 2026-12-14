//! Tools and skills: skills, MCP servers, each role's tools, and checks before merge.

use crate::commands::projects::roles_file;
use crate::commands::sessions::project_key;
use crate::plugins;
use crate::{AppState, Head};
use harness_core::engine::Harness;
use harness_core::extensions::{Extensions, ImportReport, SkillInfo, WorkerExtras};
use harness_core::roles::RoleRegistry;
use serde::Serialize;
use std::path::PathBuf;
use tauri::State;

pub(crate) fn extensions() -> Result<Extensions, String> {
    harness_core::extensions::default_dir()
        .map(Extensions::new)
        .ok_or_else(|| "no home directory to keep skills in".to_string())
}

/// The current skills and servers, with what the project's enabled plugins add. A broken
/// library costs the skills, not the session.
pub(crate) fn current_extras(project_root: Option<&std::path::Path>) -> WorkerExtras {
    let enabled = project_root.map(plugins::enabled).unwrap_or_default();
    let built = extensions().and_then(|ext| {
        ext.worker_extras_with(&enabled)
            .map_err(|e| format!("{e:#}"))
    });
    match built {
        Ok(extras) => extras,
        Err(error) => {
            tracing::warn!("skills and MCP servers not loaded: {error}");
            WorkerExtras::default()
        }
    }
}

/// Give a project's harness its current extras.
pub(crate) async fn load_extras(harness: &Harness) {
    let extras = current_extras(Some(harness.workspaces().project_root()));
    harness.set_extras(extras).await;
}

/// Hand the changed set to every open project, so its next worker gets it. Head agents
/// pick it up when they next start: a running process cannot load a plugin.
async fn apply_extras(state: &AppState) {
    for session in state.projects.lock().await.values() {
        load_extras(&session.harness).await;
    }
}

fn describe_error(error: anyhow::Error) -> String {
    format!("{error:#}")
}

#[tauri::command]
pub(crate) fn list_skills() -> Result<Vec<SkillInfo>, String> {
    extensions()?.skills().map_err(describe_error)
}

#[tauri::command]
pub(crate) async fn set_skill_enabled(
    state: State<'_, AppState>,
    name: String,
    enabled: bool,
) -> Result<Vec<SkillInfo>, String> {
    let ext = extensions()?;
    ext.set_skill_enabled(&name, enabled)
        .map_err(describe_error)?;
    apply_extras(&state).await;
    ext.skills().map_err(describe_error)
}

#[tauri::command]
pub(crate) async fn create_skill(
    state: State<'_, AppState>,
    name: String,
    description: String,
) -> Result<String, String> {
    let path = extensions()?
        .create_skill(&name, &description)
        .map_err(describe_error)?;
    apply_extras(&state).await;
    Ok(path.join("SKILL.md").display().to_string())
}

#[tauri::command]
pub(crate) async fn import_skills_folder(
    state: State<'_, AppState>,
    path: String,
) -> Result<ImportReport, String> {
    let report = extensions()?
        .import_skills(std::path::Path::new(&path), Some(&path))
        .map_err(describe_error)?;
    apply_extras(&state).await;
    Ok(report)
}

#[tauri::command]
pub(crate) async fn import_skills_git(
    state: State<'_, AppState>,
    url: String,
) -> Result<ImportReport, String> {
    let report = extensions()?
        .import_skills_from_git(&url)
        .await
        .map_err(describe_error)?;
    apply_extras(&state).await;
    Ok(report)
}

#[tauri::command]
pub(crate) async fn remove_skill(
    state: State<'_, AppState>,
    name: String,
) -> Result<Vec<SkillInfo>, String> {
    let ext = extensions()?;
    ext.remove_skill(&name).map_err(describe_error)?;
    apply_extras(&state).await;
    ext.skills().map_err(describe_error)
}

#[tauri::command]
pub(crate) fn list_mcp_servers(
) -> Result<std::collections::BTreeMap<String, serde_json::Value>, String> {
    extensions()?.mcp_servers().map_err(describe_error)
}

#[tauri::command]
pub(crate) async fn set_mcp_server(
    state: State<'_, AppState>,
    name: String,
    config: serde_json::Value,
) -> Result<std::collections::BTreeMap<String, serde_json::Value>, String> {
    let ext = extensions()?;
    ext.set_mcp_server(&name, config).map_err(describe_error)?;
    apply_extras(&state).await;
    ext.mcp_servers().map_err(describe_error)
}

#[tauri::command]
pub(crate) async fn remove_mcp_server(
    state: State<'_, AppState>,
    name: String,
) -> Result<std::collections::BTreeMap<String, serde_json::Value>, String> {
    let ext = extensions()?;
    ext.remove_mcp_server(&name).map_err(describe_error)?;
    apply_extras(&state).await;
    ext.mcp_servers().map_err(describe_error)
}

#[derive(Serialize)]
pub(crate) struct RoleTools {
    name: String,
    provider: String,
    isolation: String,
    tools: Vec<String>,
    /// Run by the head agent's own `Agent` tool rather than `delegate`.
    native: bool,
}

/// The fleet file for a project: the open session's, or `roles.toml` beside it.
async fn roles_file_for(state: &AppState, project_root: &str) -> PathBuf {
    let projects = state.projects.lock().await;
    projects
        .get(&project_key(project_root))
        .map(|session| session.roles_file.clone())
        .unwrap_or_else(|| roles_file(project_root, None))
}

fn describe_role_tools(registry: &RoleRegistry) -> Vec<RoleTools> {
    let native = harness_core::native::native_roles(registry);
    registry
        .roles
        .iter()
        .map(|(name, role)| RoleTools {
            name: name.clone(),
            provider: role.provider.as_str().to_string(),
            isolation: role.isolation.as_str().to_string(),
            tools: role.tools.clone(),
            native: native.contains_key(name),
        })
        .collect()
}

#[tauri::command]
pub(crate) async fn role_tools(
    state: State<'_, AppState>,
    project_root: String,
) -> Result<Vec<RoleTools>, String> {
    let file = roles_file_for(&state, &project_root).await;
    let registry = RoleRegistry::load(&file).map_err(describe_error)?;
    Ok(describe_role_tools(&registry))
}

/// The project's checks and limits, for the panel, with the roles a reviewer can be.
#[derive(Serialize)]
pub(crate) struct ChecksView {
    checks: harness_core::roles_patch::ChecksPatch,
    roles: Vec<String>,
}

#[tauri::command]
pub(crate) async fn checks_settings(
    state: State<'_, AppState>,
    project_root: String,
) -> Result<ChecksView, String> {
    let file = roles_file_for(&state, &project_root).await;
    let registry = RoleRegistry::load(&file).map_err(describe_error)?;
    Ok(ChecksView {
        checks: harness_core::roles_patch::ChecksPatch::from_registry(&registry),
        roles: registry.roles.keys().cloned().collect(),
    })
}

/// Write `[verify]` and `[limits]` into `roles.toml`, and apply them to the open session
/// (the parallel limit takes effect when the project is next opened).
#[tauri::command]
pub(crate) async fn save_checks_settings(
    state: State<'_, AppState>,
    project_root: String,
    checks: harness_core::roles_patch::ChecksPatch,
) -> Result<ChecksView, String> {
    let file = roles_file_for(&state, &project_root).await;
    harness_core::roles_patch::apply_checks_patch_file(&file, &checks).map_err(describe_error)?;
    let updated = RoleRegistry::load(&file).map_err(describe_error)?;
    if let Some(session) = state
        .projects
        .lock()
        .await
        .get_mut(&project_key(&project_root))
    {
        session.harness.swap_registry(updated.clone()).await;
    }
    Ok(ChecksView {
        checks: harness_core::roles_patch::ChecksPatch::from_registry(&updated),
        roles: updated.roles.keys().cloned().collect(),
    })
}

/// Rewrite one role's allow-list in `roles.toml`, and apply it to the open session.
#[tauri::command]
pub(crate) async fn save_role_tools(
    state: State<'_, AppState>,
    project_root: String,
    role: String,
    tools: Vec<String>,
) -> Result<Vec<RoleTools>, String> {
    let file = roles_file_for(&state, &project_root).await;
    let before = RoleRegistry::load(&file).map_err(describe_error)?;
    harness_core::roles_patch::apply_tools_patch_file(&file, &role, &tools)
        .map_err(describe_error)?;
    let updated = RoleRegistry::load(&file).map_err(describe_error)?;

    let open = state
        .projects
        .lock()
        .await
        .get(&project_key(&project_root))
        .map(|session| session.head_handle());
    if let Some(session) = open {
        session.harness.swap_registry(updated.clone()).await;
        // Delegated workers read the live fleet. A native role's definition was fixed
        // when the head agent started, so route it through `delegate` until then.
        if harness_core::native::native_roles(&before).contains_key(&role) {
            let mut slot = session.cell.slot.lock().await;
            if let Head::Live(orchestrator) = &mut slot.head {
                let notice = format!(
                    "The tools for `{role}` changed. Your Agent-tool definition for it is fixed \
                     for this session, so until the project is reopened delegate to `{role}` \
                     with the `delegate` tool instead."
                );
                if let Err(error) = orchestrator.send(&notice).await {
                    tracing::warn!(
                        "could not notify the head agent of the tools change: {error:#}"
                    );
                }
            }
        }
    }
    Ok(describe_role_tools(&updated))
}
