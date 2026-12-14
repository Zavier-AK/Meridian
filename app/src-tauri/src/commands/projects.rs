//! Getting a folder ready to be a project: git, the Home folder, `roles.toml` and the fleet's models.

use crate::commands::sessions::{
    message_head, open_session, project_key, remember_open_projects, HeadMessage, SessionInfo,
};
use crate::settings;
use crate::AppState;
use harness_core::isolation::Workspaces;
use harness_core::roles::RoleRegistry;
use harness_core::{FleetInspection, RoleModelPatch};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

/// The default fleet, baked in so a project without a `roles.toml` can be given one
/// without the user hunting for a template.
const DEFAULT_ROLES: &str = include_str!("../../../../roles.toml");

/// What a directory offers before a session is started, so the UI can explain a problem
/// rather than failing with a raw error once the user has committed to starting.
#[derive(Serialize)]
pub struct ProjectStatus {
    exists: bool,
    is_git_repo: bool,
    /// Workers branch from a commit, so a brand-new repository can't run them yet.
    has_commits: bool,
    has_roles_file: bool,
}

/// Inspect a candidate project directory.
#[tauri::command]
pub(crate) async fn inspect_project(project_root: String) -> ProjectStatus {
    let project = PathBuf::from(&project_root);
    ProjectStatus {
        exists: project.is_dir(),
        // Worktree isolation needs a repository; without one, only `none`-isolation
        // roles could run, which is not worth starting a session over.
        is_git_repo: project.join(".git").exists(),
        has_commits: project.join(".git").exists()
            && harness_core::isolation::has_commits(&project).await,
        has_roles_file: project.join("roles.toml").is_file(),
    }
}

/// What a new project's first commit leaves out, when it has no `.gitignore` of its own.
const DEFAULT_GITIGNORE: &str = "\
node_modules/
.DS_Store
.env
.env.*
target/
dist/
build/
__pycache__/
.venv/
";

async fn run_git(root: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let out = tokio::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .await
        .map_err(|e| format!("running git: {e} — is git installed?"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Make `root` a git repository with a first commit, so workers have something to branch
/// from: `git init` if needed, a `.gitignore` if there isn't one, then everything else
/// committed as "Initial commit". Harness's own `.harness/` folder is kept out. Returns
/// whether a commit was made (false if there already was one).
pub(crate) async fn set_up_git(root: &std::path::Path) -> Result<bool, String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    if !root.join(".git").exists() {
        run_git(root, &["init", "-q"]).await?;
    }
    if harness_core::isolation::has_commits(root).await {
        return Ok(false);
    }
    Workspaces::new(root)
        .ensure_git_exclude()
        .await
        .map_err(|e| format!("{e:#}"))?;
    let ignore = root.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, DEFAULT_GITIGNORE)
            .map_err(|e| format!("writing {}: {e}", ignore.display()))?;
    }
    run_git(root, &["add", "-A"]).await?;
    // A Mac that has never committed has no name or email set; git refuses rather than
    // guess. Sign this one commit as Meridian instead of failing on it.
    let named = run_git(root, &["config", "user.email"]).await.is_ok();
    let mut args = Vec::new();
    if !named {
        args.extend([
            "-c",
            "user.name=Meridian",
            "-c",
            "user.email=harness@localhost",
        ]);
    }
    args.extend(["commit", "-q", "--allow-empty", "-m", "Initial commit"]);
    run_git(root, &args).await?;
    Ok(true)
}

/// The button: make the first commit in a project that has none.
#[tauri::command]
pub(crate) async fn make_first_commit(project_root: String) -> Result<bool, String> {
    set_up_git(&PathBuf::from(project_root)).await
}

/// What the home folder's README says, for anyone who finds it in Finder.
const HOME_README: &str = "# Meridian Home\n\n\
This is the folder Meridian opens when you start it, for chats that aren't about one of \
your projects yet. Anything the agents make from those chats is built here, on its own \
git history, so nothing lands without your say-so.\n\n\
To work on a project, open its folder from Meridian's sidebar.\n";

/// Make sure the home folder is ready to work in: a git repository with a first commit,
/// a fleet, and the marker that tells the head agent where it is.
pub(crate) async fn prepare_home(root: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|e| format!("creating {}: {e}", root.display()))?;
    let readme = root.join("README.md");
    if !readme.exists() {
        std::fs::write(&readme, HOME_README)
            .map_err(|e| format!("writing {}: {e}", readme.display()))?;
    }
    let roles = root.join("roles.toml");
    if !roles.exists() {
        std::fs::write(&roles, DEFAULT_ROLES)
            .map_err(|e| format!("writing {}: {e}", roles.display()))?;
    }
    set_up_git(root).await?;
    let marker = root.join(harness_core::orchestrator::HOME_MARKER);
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if !marker.exists() {
        std::fs::write(&marker, "").map_err(|e| format!("writing {}: {e}", marker.display()))?;
    }
    Ok(())
}

/// Open the home folder, creating it the first time, so there is a chat to type into the
/// moment the app opens.
///
/// Home opens before the projects from last time come back, so it must not save the
/// list of open projects: at that moment Home is the only one open, and saving would
/// forget every project before `reopen_projects` could read them. Home is never in that
/// list anyway.
#[tauri::command]
pub(crate) async fn open_home(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SessionInfo, String> {
    let root = settings::load()
        .home_folder()
        .ok_or("could not work out where the home folder goes: HOME is not set")?;
    prepare_home(&root).await?;
    let_head_open_projects(&app, &state).await;
    open_session(&app, &state, root.display().to_string(), None, None, true).await
}

/// Add a folder as a project, in one step: whatever it lacks (git, a first commit, a
/// `roles.toml`) is set up on the way, and it comes to the front. Replaces the old start
/// screen, where each of those was a button. The head agent finds it with `list_projects`;
/// telling it outright would cost a turn for nothing.
#[tauri::command]
pub(crate) async fn add_project(
    app: AppHandle,
    state: State<'_, AppState>,
    project_root: String,
) -> Result<SessionInfo, String> {
    let info = add_project_at(&app, &state, PathBuf::from(project_root.trim())).await?;
    *state.active.lock().await = Some(info.project_root.clone());
    remember_open_projects(&state).await;
    Ok(info)
}

/// Open `root` as a project, setting up what it lacks. Leaves the window where it is.
pub(crate) async fn add_project_at(
    app: &AppHandle,
    state: &AppState,
    root: PathBuf,
) -> Result<SessionInfo, String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    if harness_core::orchestrator::is_home(&root) {
        return Err("that is Meridian's home folder, which is always there".into());
    }
    if !root.join("roles.toml").is_file() {
        std::fs::write(root.join("roles.toml"), DEFAULT_ROLES)
            .map_err(|e| format!("writing roles.toml in {}: {e}", root.display()))?;
    }
    set_up_git(&root).await?;
    let key = project_key(&root.display().to_string());
    open_session(app, state, key, None, None, false).await
}

/// Let the head agent add and create projects from the chat. A project it adds joins the
/// sidebar; the window stays where the person left it.
async fn let_head_open_projects(app: &AppHandle, state: &AppState) {
    let app = app.clone();
    let opener: harness_core::directory::Opener = std::sync::Arc::new(move |request| {
        let app = app.clone();
        Box::pin(async move {
            let root = match request {
                harness_core::directory::OpenRequest::Existing { path } => {
                    crate::voice::control::prepare_project(&path).await?
                }
                harness_core::directory::OpenRequest::New { name, parent } => {
                    crate::voice::control::new_project(&name, parent.as_deref()).await?
                }
            };
            let state = app.state::<AppState>();
            let info = add_project_at(&app, &state, PathBuf::from(&root)).await?;
            remember_open_projects(&state).await;
            let _ = app.emit("harness://changed", "projects");
            Ok(info.project_root)
        })
    });
    state.directory.set_opener(opener).await;
}

/// Write the default fleet into a project that has none.
#[tauri::command]
pub(crate) async fn write_default_roles(project_root: String) -> Result<String, String> {
    let target = PathBuf::from(&project_root).join("roles.toml");
    if target.exists() {
        return Err(format!("{} already exists", target.display()));
    }

    std::fs::write(&target, DEFAULT_ROLES).map_err(|e| format!("{e}"))?;
    Ok(target.display().to_string())
}

pub(crate) fn roles_file(project_root: &str, roles_path: Option<String>) -> PathBuf {
    roles_path
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(project_root).join("roles.toml"))
}

/// Discover installed CLIs and local servers independently from the endpoints currently
/// named in roles.toml, then build compatible assignment choices for every role.
#[tauri::command]
pub(crate) async fn inspect_fleet(
    project_root: String,
    roles_path: Option<String>,
) -> Result<FleetInspection, String> {
    let roles_file = roles_file(&project_root, roles_path);
    let registry = RoleRegistry::load(&roles_file).map_err(|e| format!("{e:#}"))?;
    Ok(harness_core::detection::inspect_fleet(&registry).await)
}

/// Persist role assignments chosen from discovery, and apply them to a running session.
///
/// The core validates that the assignment is something this machine can actually run,
/// then edits only the fields it must, preserving the project's comments and role policy.
/// When a session is live the new fleet takes effect immediately: workers are spawned per
/// delegation, so nothing has to be restarted.
#[tauri::command]
pub(crate) async fn save_role_assignments(
    state: State<'_, AppState>,
    project_root: String,
    roles_path: Option<String>,
    patches: Vec<RoleModelPatch>,
) -> Result<FleetInspection, String> {
    let roles_file = roles_file(&project_root, roles_path);
    let registry = RoleRegistry::load(&roles_file).map_err(|e| format!("{e:#}"))?;
    let inspection = harness_core::detection::inspect_fleet(&registry).await;
    harness_core::detection::validate_patches(&registry, &inspection, &patches)
        .map_err(|e| format!("{e:#}"))?;
    harness_core::roles_patch::apply_role_patches_file(&roles_file, &patches)
        .map_err(|e| format!("{e:#}"))?;

    let updated = RoleRegistry::load(&roles_file).map_err(|e| format!("{e:#}"))?;

    // Push the new fleet into that project's live session, if it has one.
    let key = project_key(&project_root);
    let harness = {
        let projects = state.projects.lock().await;
        projects
            .get(&key)
            .map(|session| Arc::clone(&session.harness))
    };
    if let Some(harness) = harness {
        harness.swap_registry(updated.clone()).await;

        // The head agent's brief is baked into its process argv and cannot be rewritten,
        // so it still describes the old fleet. Tell it what moved; its `list_roles` tool
        // reads live state, so one sentence is enough to keep it from planning around a
        // backend that is no longer there.
        let changed = patches
            .iter()
            .map(|patch| {
                let provider = patch
                    .provider
                    .clone()
                    .or_else(|| {
                        updated
                            .roles
                            .get(&patch.role_name)
                            .map(|role| role.provider.as_str().to_string())
                    })
                    .unwrap_or_default();
                format!("`{}` now runs {provider}/{}", patch.role_name, patch.model)
            })
            .collect::<Vec<_>>()
            .join("; ");

        // A native role's subagent definition was fixed when the head agent's process
        // started, so the Agent tool would keep running the old one. `delegate` always
        // reads the live fleet, so route a changed native role through it until the
        // project is reopened.
        let fixed: Vec<String> = patches
            .iter()
            .filter(|patch| {
                harness_core::native::native_roles(&registry).contains_key(&patch.role_name)
            })
            .map(|patch| format!("`{}`", patch.role_name))
            .collect();
        let fixed_note = if fixed.is_empty() {
            String::new()
        } else {
            format!(
                " Your Agent-tool definition for {} is fixed for this session, so until the \
                 project is reopened delegate to it with the `delegate` tool instead.",
                fixed.join(", ")
            )
        };

        // The one head agent lives in home and works every project: it is told of any
        // project's fleet change (it used to hear only of home's), as Meridian's notice
        // rather than as words the person typed.
        if !changed.is_empty() {
            let notice = format!(
                "The fleet changed: {changed}. Call `list_roles` before your next \
                 delegation so you are planning against the current fleet.{fixed_note}"
            );
            if let Err(error) = message_head(&state, &key, &notice, HeadMessage::Notify).await {
                tracing::warn!("could not notify the head agent of the fleet change: {error}");
            }
        }
    }

    Ok(harness_core::detection::inspect_fleet(&updated).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_new_folder_gets_git_and_a_first_commit_without_harness_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("notes.md"), "hi\n").unwrap();
        std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        std::fs::create_dir_all(root.join(".harness")).unwrap();
        std::fs::write(root.join(".harness/autonomy.json"), "{}").unwrap();

        assert!(set_up_git(root).await.unwrap());
        assert!(harness_core::isolation::has_commits(root).await);
        let tracked = run_git(root, &["ls-files"]).await.unwrap();
        let tracked: Vec<&str> = tracked.lines().collect();
        assert_eq!(tracked, vec![".gitignore", "notes.md"]);

        // Already has one: nothing more to do.
        assert!(!set_up_git(root).await.unwrap());
        let status = inspect_project(root.display().to_string()).await;
        assert!(status.is_git_repo && status.has_commits);
    }

    #[tokio::test]
    async fn the_home_folder_is_made_ready_to_chat_in_and_left_alone_after() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Meridian Home");

        prepare_home(&root).await.unwrap();
        assert!(harness_core::orchestrator::is_home(&root));
        assert!(RoleRegistry::load(root.join("roles.toml")).is_ok());
        let tracked = run_git(&root, &["ls-files"]).await.unwrap();
        let tracked: Vec<&str> = tracked.lines().collect();
        assert_eq!(tracked, vec![".gitignore", "README.md", "roles.toml"]);

        // A second launch keeps whatever the person changed.
        std::fs::write(root.join("README.md"), "mine\n").unwrap();
        prepare_home(&root).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("README.md")).unwrap(),
            "mine\n"
        );
        // A plain project is never mistaken for home.
        assert!(!harness_core::orchestrator::is_home(dir.path()));
    }
}
