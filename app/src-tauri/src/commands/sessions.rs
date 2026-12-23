//! Opening, reopening, focusing and closing projects, and restarting the head agent.
//!
//! There is one head agent, in the home folder. Every other project opens with its own
//! engine (fleet, worktrees, history, checks) but no head agent of its own: the home head
//! reaches it through the shared [`harness_core::directory::Directory`]. Focusing a
//! project only changes which one the window shows; nothing starts or stops.

use crate::commands::extensions::load_extras;
use crate::commands::projects::roles_file;
use crate::events::forward_events;
use crate::{hook_command, AppState, Head, HeadCell, HeadHandle, HeadSlot, Session};
use crate::{open_projects, settings};
use harness_core::engine::Harness;
use harness_core::isolation::Workspaces;
use harness_core::orchestrator::Orchestrator;
use harness_core::roles::RoleRegistry;
use harness_core::store::Store;
use harness_core::DetectedBackend;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Serialize)]
pub struct SessionInfo {
    session_id: String,
    pub(crate) project_root: String,
    mcp_url: String,
    roles: Vec<RoleView>,
    backends: Vec<DetectedBackend>,
    resumed_head_session: bool,
    /// The home folder Meridian opens at launch, rather than one of the person's projects.
    home: bool,
}

/// One open project, as the switcher sees it.
#[derive(Serialize)]
pub struct ProjectView {
    project_root: String,
    name: String,
    active: bool,
    /// Whether its head agent is up. A suspended project costs nothing until reopened.
    live: bool,
    running_workers: usize,
    pending_merges: usize,
    home: bool,
}

#[derive(Serialize)]
pub struct RoleView {
    pub(crate) name: String,
    pub(crate) provider: String,
    pub(crate) model: Option<String>,
    isolation: String,
    pub(crate) can_edit_files: bool,
    brief: Option<String>,
    pub(crate) available: bool,
    unavailable_reason: Option<String>,
}

#[tauri::command]
pub(crate) async fn start_session(
    app: AppHandle,
    state: State<'_, AppState>,
    project_root: String,
    roles_path: Option<String>,
    model: Option<String>,
) -> Result<SessionInfo, String> {
    let info = open_session(&app, &state, project_root, roles_path, model, true).await?;
    remember_open_projects(&state).await;
    Ok(info)
}

/// Open a project: its engine, workers and history. Only home starts a head agent (when
/// `live`); any other project is entered in the directory for that head agent to work
/// in. `live` also brings it into view.
pub(crate) async fn open_session(
    app: &AppHandle,
    state: &AppState,
    project_root: String,
    roles_path: Option<String>,
    model: Option<String>,
    live: bool,
) -> Result<SessionInfo, String> {
    let key = project_key(&project_root);
    let home = harness_core::orchestrator::is_home(&PathBuf::from(&key));
    let gate = Arc::clone(state.opening.lock().await.entry(key.clone()).or_default());
    let _opening = gate.lock().await;

    // Already open: bring it to the front (home's head agent back up, if it was down).
    let open = state
        .projects
        .lock()
        .await
        .get(&key)
        .map(Session::head_handle);
    if let Some(head) = open {
        if !live {
            return Ok(describe(&key, &head).await);
        }
        if home {
            bring_head_up(app, &key, &head).await?;
        }
        let info = describe(&key, &head).await;
        *state.active.lock().await = Some(key);
        return Ok(info);
    }

    let project = PathBuf::from(&project_root);
    let roles_file = roles_file(&project_root, roles_path);
    let model = model.or_else(|| settings::load().default_model);

    if !roles_file.is_file() {
        return Err(format!("no roles.toml in {}", project.display()));
    }
    let registry = RoleRegistry::load(&roles_file).map_err(|e| format!("{e:#}"))?;

    // The session database lives beside the project, so history survives app restarts.
    let db_path = project.join(".harness").join("sessions.db");
    std::fs::create_dir_all(db_path.parent().unwrap()).map_err(|e| e.to_string())?;
    let store = Store::open(&db_path).map_err(|e| format!("{e:#}"))?;
    let resume_session_id = store
        .latest_orchestrator_backend_session(&key)
        .map_err(|e| format!("{e:#}"))?;

    let session_id = format!(
        "s-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    store
        .create_session(&session_id, None, &key)
        .map_err(|e| format!("{e:#}"))?;

    let (tx, worker_events) = tokio::sync::mpsc::unbounded_channel();
    let workspaces = Workspaces::with_setup(project.clone(), registry.worktree.clone());
    // Worker worktrees live under the project; keep them out of its `git status`.
    if let Err(error) = workspaces.ensure_git_exclude().await {
        tracing::warn!("could not update .git/info/exclude: {error:#}");
    }
    let harness = Arc::new(Harness::new(
        registry,
        workspaces,
        store,
        session_id.clone(),
        tx,
    ));
    load_extras(&harness).await;
    // Before restoring: queued work that comes back may start at once, and should start
    // with the notes it would have had.
    harness.set_notes(settings::load().notes.notes()).await;
    // Work an earlier run left on its branches comes back to the rail and the reviews,
    // queued and held work is queued again, and a plan that was running comes back paused.
    match harness.restore().await {
        Ok(0) => {}
        Ok(n) => tracing::info!("restored {n} worker(s) from earlier sessions"),
        Err(error) => tracing::warn!("could not restore earlier workers: {error:#}"),
    }
    // Then tidy what earlier runs left: branches already in the checkout, old checkouts.
    match harness.sweep().await {
        Ok((0, 0)) => {}
        Ok((branches, checkouts)) => {
            tracing::info!("tidied {branches} merged branch(es) and {checkouts} old checkout(s)")
        }
        Err(error) => tracing::warn!("could not tidy old branches: {error:#}"),
    }
    harness
        .set_autonomy(harness_core::autonomy::load(&project))
        .await;

    // Worker and orchestrator streams are separate; the UI keys them apart by run id, and
    // by project now that several can be open at once.
    forward_events(
        app.clone(),
        Arc::clone(&harness),
        key.clone(),
        worker_events,
    );
    if home {
        harness.set_directory(state.directory.clone()).await;
    } else {
        state
            .directory
            .insert(PathBuf::from(&key), Arc::clone(&harness))
            .await;
    }
    // Only home has a head agent; a project is worked through it.
    let (head, mcp_url, resumed_head_session) = if live && home {
        let (orchestrator, orchestrator_events) = Orchestrator::start(
            Arc::clone(&harness),
            &project,
            model.clone(),
            Some(settings::load().max_turns),
            resume_session_id,
            hook_command(),
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        let resumed = orchestrator.resumed_backend_session();
        let url = orchestrator.mcp_url();
        forward_events(
            app.clone(),
            Arc::clone(&harness),
            key.clone(),
            orchestrator_events,
        );
        (Head::Live(Box::new(orchestrator)), url, resumed)
    } else {
        // Focusing it later resumes the same conversation (`relaunch_head`).
        (Head::Suspended, String::new(), false)
    };

    let info = SessionInfo {
        session_id,
        project_root: key.clone(),
        mcp_url,
        backends: harness_core::detection::detect_backends().await,
        resumed_head_session,
        home: harness_core::orchestrator::is_home(&project),
        roles: harness
            .list_roles_probed()
            .await
            .into_iter()
            .map(|r| RoleView {
                name: r.name,
                provider: r.provider,
                model: r.model,
                isolation: r.isolation,
                can_edit_files: r.can_edit_files,
                brief: r.brief,
                available: r.available.unwrap_or(true),
                unavailable_reason: r.unavailable_reason,
            })
            .collect(),
    };

    state.projects.lock().await.insert(
        key.clone(),
        Session {
            harness,
            head: HeadCell::new(head),
            project_root: project,
            roles_file,
            model: model.clone(),
        },
    );
    if live {
        *state.active.lock().await = Some(key);
    }
    Ok(info)
}

/// Keep which projects are open, and which is in front, for the next launch. Projects
/// remembered from before stay remembered even if they aren't open yet; only closing one
/// ([`forget_open_project`]) takes it off the list.
pub(crate) async fn remember_open_projects(state: &AppState) {
    let Some(path) = open_projects::path() else {
        return;
    };
    let open: Vec<String> = state
        .projects
        .lock()
        .await
        .iter()
        .filter(|(_, session)| !harness_core::orchestrator::is_home(&session.project_root))
        .map(|(key, _)| key.clone())
        .collect();
    let active = state.active.lock().await.clone();
    if let Err(error) = open_projects::edit(&path, |before| before.updated(&open, active)) {
        tracing::warn!("could not remember the open projects: {error}");
    }
}

/// The person closed `key`: the next launch doesn't bring it back.
async fn forget_open_project(state: &AppState, key: &str) {
    let Some(path) = open_projects::path() else {
        return;
    };
    let result = open_projects::edit(&path, |before| before.without(key));
    if let Err(error) = result {
        tracing::warn!("could not remember the open projects: {error}");
    }
    remember_open_projects(state).await;
}

/// What came back at launch, for the window.
#[derive(Serialize)]
pub struct Reopened {
    /// The project that was in front last time, if it was one and it opened.
    active: Option<String>,
    /// Projects that are still remembered but would not open this time, with why. They
    /// are tried again at the next launch.
    failed: Vec<ReopenFailure>,
}

#[derive(Serialize)]
pub struct ReopenFailure {
    project_root: String,
    error: String,
}

/// Put back the projects that were open last time, suspended, and say which was in front
/// (if it was a project and it opened), for the window to bring forward.
///
/// Each joins the sidebar as it opens, rather than all at once at the end. A project
/// whose folder is gone is forgotten; one that won't open is reported and kept, so a
/// passing problem (a drive not mounted yet, a `roles.toml` mid-edit) doesn't lose it.
#[tauri::command]
pub(crate) async fn reopen_projects(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Reopened, String> {
    let Some(path) = open_projects::path() else {
        return Ok(Reopened {
            active: None,
            failed: Vec::new(),
        });
    };
    let remembered = open_projects::edit(&path, open_projects::OpenProjects::existing)
        .unwrap_or_else(|error| {
            tracing::warn!("could not tidy the open projects: {error}");
            open_projects::load_from(&path).existing()
        });
    let mut failed = Vec::new();
    for root in &remembered.projects {
        match open_session(&app, &state, root.clone(), None, None, false).await {
            Ok(_) => {
                let _ = app.emit("harness://changed", "projects");
            }
            Err(error) => {
                tracing::warn!("could not reopen {root}: {error}");
                failed.push(ReopenFailure {
                    project_root: root.clone(),
                    error,
                });
            }
        }
    }
    let projects = state.projects.lock().await;
    Ok(Reopened {
        active: remembered.active.filter(|key| projects.contains_key(key)),
        failed,
    })
}

/// A `SessionInfo` for a project that is already open.
async fn describe(key: &str, session: &HeadHandle) -> SessionInfo {
    SessionInfo {
        session_id: session.harness.session_id().to_string(),
        project_root: key.to_string(),
        mcp_url: session.cell.mcp_url(),
        backends: harness_core::detection::detect_backends().await,
        // True only of a fresh start; re-focusing an open project is not a resume.
        resumed_head_session: false,
        home: harness_core::orchestrator::is_home(&session.project_root),
        roles: session
            .harness
            .list_roles_probed()
            .await
            .into_iter()
            .map(|r| RoleView {
                name: r.name,
                provider: r.provider,
                model: r.model,
                isolation: r.isolation,
                can_edit_files: r.can_edit_files,
                brief: r.brief,
                available: r.available.unwrap_or(true),
                unavailable_reason: r.unavailable_reason,
            })
            .collect(),
    }
}

/// Canonical key for a project path. Canonicalized so the same project reached by two
/// spellings is one entry rather than two competing sessions over the same worktrees.
/// A path that can't be canonicalized (gone, or on a drive not connected) is still
/// tidied, so `/a/b/` and `/a/./b` are the same key as `/a/b`.
pub(crate) fn project_key(path: &str) -> String {
    let path = PathBuf::from(path);
    path.canonicalize()
        .unwrap_or_else(|_| path.components().collect())
        .display()
        .to_string()
}

/// Which project a command is about: the one it names, or the one in front.
pub(crate) async fn key_for(state: &AppState, project: Option<String>) -> Result<String, String> {
    match project {
        Some(path) => Ok(project_key(&path)),
        None => state
            .active
            .lock()
            .await
            .clone()
            .ok_or_else(|| "no project is open".to_string()),
    }
}

/// What a command needs to work with a project's head agent, cloned out of the map: the
/// map's lock is let go before the head agent is waited on, so a slow turn or a head
/// agent starting holds up nothing else.
pub(crate) async fn head_handle(state: &AppState, key: &str) -> Result<HeadHandle, String> {
    state
        .projects
        .lock()
        .await
        .get(key)
        .map(Session::head_handle)
        .ok_or_else(|| "no session for that project".to_string())
}

/// The home folder's key: where the one head agent lives.
pub(crate) async fn head_key(state: &AppState) -> Result<String, String> {
    state
        .projects
        .lock()
        .await
        .iter()
        .find(|(_, session)| harness_core::orchestrator::is_home(&session.project_root))
        .map(|(key, _)| key.clone())
        .ok_or_else(|| "the home chat is not open".to_string())
}

/// How a line reaches the head agent: as the person's turn, or as Meridian's notice.
pub(crate) enum HeadMessage {
    Send,
    Notify,
    /// A notice the head agent needn't act on: it waits for the next turn.
    Quiet,
}

/// Send the one head agent a line about `from_project`, tagged with the project's name
/// when it isn't home, so the head agent knows which project to pass back to its tools.
/// A head agent that is down is not woken for it.
pub(crate) async fn message_head(
    state: &AppState,
    from_project: &str,
    text: &str,
    how: HeadMessage,
) -> Result<(), String> {
    let key = head_key(state).await?;
    let text = if from_project == key {
        text.to_string()
    } else {
        format!(
            "[{}] {text}",
            harness_core::directory::project_name(std::path::Path::new(from_project))
        )
    };
    let head = head_handle(state, &key).await?;
    let mut slot = head.cell.slot.lock().await;
    let Head::Live(orchestrator) = &mut slot.head else {
        return Err("the head agent is not running".into());
    };
    match how {
        HeadMessage::Send => orchestrator.send_routed(&text, &[], None).await,
        HeadMessage::Notify => orchestrator.notify(&text).await,
        HeadMessage::Quiet => {
            orchestrator
                .notify_with(&text, harness_core::orchestrator::Urgency::Quiet)
                .await
        }
    }
    .map_err(|e| format!("{e:#}"))
}

/// The head agent's turn ended: hand it what was held for it meanwhile, if any of that
/// needs a turn.
pub(crate) async fn flush_head(state: &AppState) {
    let Ok(key) = head_key(state).await else {
        return;
    };
    let Ok(head) = head_handle(state, &key).await else {
        return;
    };
    let mut slot = head.cell.slot.lock().await;
    if let Head::Live(orchestrator) = &mut slot.head {
        if let Err(err) = orchestrator.flush_held().await {
            tracing::warn!("could not hand the head agent its held notices: {err:#}");
        }
    }
}

/// The running session's fleet, re-probed.
///
/// `SessionInfo.roles` is a snapshot from session start; once a role can be reassigned
/// mid-session the UI needs to re-read it rather than trust that snapshot.
#[tauri::command]
pub(crate) async fn session_roles(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<Vec<RoleView>, String> {
    let key = key_for(&state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(session
        .harness
        .list_roles_probed()
        .await
        .into_iter()
        .map(|r| RoleView {
            name: r.name,
            provider: r.provider,
            model: r.model,
            isolation: r.isolation,
            can_edit_files: r.can_edit_files,
            brief: r.brief,
            available: r.available.unwrap_or(true),
            unavailable_reason: r.unavailable_reason,
        })
        .collect())
}

/// The session's engine, cloned out of the lock so a slow call (a push, a pull request)
/// doesn't hold up everything else.
pub(crate) async fn harness_for(
    state: &AppState,
    project: Option<String>,
) -> Result<Arc<Harness>, String> {
    let key = key_for(state, project).await?;
    let projects = state.projects.lock().await;
    let session = projects.get(&key).ok_or("no session for that project")?;
    Ok(Arc::clone(&session.harness))
}

/// Restart the head agent's Claude process, carrying on the same conversation. A process
/// that has been up for hours can hold a sign-in token another Claude process has since
/// refreshed; a fresh one reads the current sign-in.
#[tauri::command]
pub(crate) async fn reconnect_head(
    app: AppHandle,
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<(), String> {
    let _ = project; // One head agent: it lives in home, whichever project is in front.
    let key = head_key(&state).await?;
    let head = head_handle(&state, &key).await?;
    let mut slot = head.cell.slot.lock().await;
    relaunch_head(&app, &key, &head, &mut slot).await
}

/// Start the head agent's conversation over: a fresh one, which a restart won't undo.
/// Workers, reviews waiting and notes stay as they are.
#[tauri::command]
pub(crate) async fn new_conversation(
    app: AppHandle,
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<(), String> {
    let _ = project; // One head agent: it lives in home, whichever project is in front.
    let key = head_key(&state).await?;
    let head = head_handle(&state, &key).await?;
    let mut slot = head.cell.slot.lock().await;
    head.harness
        .start_new_conversation()
        .await
        .map_err(|e| format!("{e:#}"))?;
    relaunch_head(&app, &key, &head, &mut slot).await
}

/// Start the head agent if it is down. Checked under the head agent's own lock, so two
/// callers at once start it once.
pub(crate) async fn bring_head_up(
    app: &AppHandle,
    key: &str,
    head: &HeadHandle,
) -> Result<(), String> {
    let mut slot = head.cell.slot.lock().await;
    if matches!(slot.head, Head::Live(_)) {
        return Ok(());
    }
    relaunch_head(app, key, head, &mut slot).await
}

/// Shut the head agent down if it is up, and start it again on the same conversation.
/// `slot` is the head agent's, locked by the caller; the map of projects is not held.
pub(crate) async fn relaunch_head(
    app: &AppHandle,
    key: &str,
    head: &HeadHandle,
    slot: &mut HeadSlot,
) -> Result<(), String> {
    if let Head::Live(orchestrator) = head.cell.put(slot, Head::Suspended) {
        if let Err(error) = orchestrator.shutdown().await {
            tracing::warn!("head agent did not shut down cleanly: {error:#}");
        }
    }
    load_extras(&head.harness).await;
    let resume = head
        .harness
        .resumable_backend_session()
        .await
        .map_err(|e| format!("{e:#}"))?;
    let (orchestrator, events) = Orchestrator::start(
        Arc::clone(&head.harness),
        &head.project_root,
        head.model.clone(),
        Some(settings::load().max_turns),
        resume,
        hook_command(),
    )
    .await
    .map_err(|e| format!("{e:#}"))?;
    forward_events(
        app.clone(),
        Arc::clone(&head.harness),
        key.to_string(),
        events,
    );
    head.cell.put(slot, Head::Live(Box::new(orchestrator)));
    slot.started = std::time::Instant::now();
    Ok(())
}

/// A head agent shorter-lived than this that dies is not restarted again by itself.
const HEAD_RESTART_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// The head agent's process ended on its own. Start it again on the same conversation,
/// once: one that dies again right after starting is left for the person, with a notice
/// saying so, rather than restarted in a loop. Returns what to tell the person.
pub(crate) async fn head_exited(app: &AppHandle, project: &str) -> String {
    let state = app.state::<AppState>();
    let Ok(head) = head_handle(&state, project).await else {
        return String::new();
    };
    let mut slot = head.cell.slot.lock().await;
    // Only the head agent that is meant to be up: one shut down on purpose, or already
    // replaced by a fresh one, is nothing to recover.
    let Head::Live(orchestrator) = &mut slot.head else {
        return String::new();
    };
    if !orchestrator.has_exited() {
        return String::new();
    }
    if slot.started.elapsed() < HEAD_RESTART_GRACE {
        head.cell.put(&mut slot, Head::Suspended);
        return "The head agent stopped again just after starting, so Meridian left it off. \
                Check that `claude` runs in a terminal, then use Reconnect in Settings › \
                Claude sign-in."
            .into();
    }
    match relaunch_head(app, project, &head, &mut slot).await {
        Ok(()) => "The head agent stopped unexpectedly. Meridian restarted it on the same \
                   conversation; whatever it was doing when it stopped did not finish, so ask \
                   again if it matters."
            .into(),
        Err(error) => {
            format!("The head agent stopped unexpectedly and could not be restarted: {error}")
        }
    }
}

/// Every open project, for the switcher.
///
/// The most-reported failure with tools like this is losing track of work — a session
/// left running in a project nobody is looking at. So this reports every project's live
/// worker counts, not just the one in front.
#[tauri::command]
pub(crate) async fn list_projects(state: State<'_, AppState>) -> Result<Vec<ProjectView>, String> {
    let active = state.active.lock().await.clone();
    // Read out of the map first, so asking each engine for its workers doesn't hold it.
    let projects: Vec<(String, HeadHandle)> = state
        .projects
        .lock()
        .await
        .iter()
        .map(|(key, session)| (key.clone(), session.head_handle()))
        .collect();

    let mut out = Vec::new();
    for (key, session) in projects.iter() {
        let workers = session.harness.workers().await;
        let home = harness_core::orchestrator::is_home(&session.project_root);
        out.push(ProjectView {
            project_root: key.clone(),
            name: if home {
                "Home".to_string()
            } else {
                PathBuf::from(key)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| key.clone())
            },
            active: active.as_deref() == Some(key.as_str()),
            live: session.cell.is_live(),
            running_workers: workers.iter().filter(|w| !w.status.is_terminal()).count(),
            pending_merges: session.harness.pending_merges().await.len(),
            home,
        });
    }
    // Home first, then projects by name.
    out.sort_by(|a, b| b.home.cmp(&a.home).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// Show a project in the window: its inbox, Flow and page. Nothing starts or stops;
/// the head agent stays the same one, in the home folder.
#[tauri::command]
pub(crate) async fn focus_project(
    app: AppHandle,
    state: State<'_, AppState>,
    project: String,
) -> Result<SessionInfo, String> {
    let key = project_key(&project);
    let head = head_handle(&state, &key)
        .await
        .map_err(|_| "that project is not open".to_string())?;
    // Home's head agent is the one thing that runs; bring it back if it went down.
    if harness_core::orchestrator::is_home(&head.project_root) && !head.cell.is_live() {
        bring_head_up(&app, &key, &head).await?;
    }
    let info = describe(&key, &head).await;
    *state.active.lock().await = Some(key);
    remember_open_projects(&state).await;
    Ok(info)
}

/// Close a project: shut its head agent down and forget it. Worktrees, branches and its
/// database stay on disk, so reopening it resumes rather than restarts.
#[tauri::command]
pub(crate) async fn close_project(
    state: State<'_, AppState>,
    project: Option<String>,
) -> Result<(), String> {
    let key = key_for(&state, project).await?;
    refuse_closing_home(&state, &key).await?;
    let shut = shut_project(&state, &key).await;
    // Gone from the sidebar either way (`shut_project` takes it out of the map before
    // anything can fail), so it must not come back at the next launch either.
    forget_open_project(&state, &key).await;
    shut
}

/// Home holds the one head agent and is never closed: closing it (a voice "close the
/// project" with Home in front) left every chat command failing with "the home chat is
/// not open" until the app was restarted.
async fn refuse_closing_home(state: &AppState, key: &str) -> Result<(), String> {
    let projects = state.projects.lock().await;
    let is_home = match projects.get(key) {
        Some(session) => harness_core::orchestrator::is_home(&session.project_root),
        None => harness_core::orchestrator::is_home(std::path::Path::new(key)),
    };
    if is_home {
        return Err("Home is always open; there is nothing to close".into());
    }
    Ok(())
}

/// Shut a project down and forget it, without touching what the next launch reopens.
async fn shut_project(state: &AppState, key: &str) -> Result<(), String> {
    let key = key.to_string();

    // Out of the map first, and the map let go: shutting a head agent down can take a
    // while, and nothing else should wait for it.
    let Some(session) = state.projects.lock().await.remove(&key) else {
        return Ok(());
    };
    state.directory.remove(&session.project_root).await;
    state.directory.remove(std::path::Path::new(&key)).await;
    // A night shift is not left running where nobody can see or stop it. What it kept
    // stays on its branch.
    session.harness.stop_night().await;
    // Queued and held work stops waiting here and is picked up again the next time the
    // project opens, rather than starting unseen in a project that is no longer open.
    session.harness.close();
    let shut = {
        let mut slot = session.head.slot.lock().await;
        match session.head.put(&mut slot, Head::Suspended) {
            Head::Live(orchestrator) => orchestrator.shutdown().await.map_err(|e| format!("{e:#}")),
            Head::Suspended => Ok(()),
        }
    };

    // Out of the map whatever happened above, so nothing may still point at it.
    let mut active = state.active.lock().await;
    if active.as_deref() == Some(key.as_str()) {
        *active = None;
    }
    shut
}

#[tauri::command]
pub(crate) async fn stop_session(state: State<'_, AppState>) -> Result<(), String> {
    stop_all(&state).await
}

/// Shut every project down. One that fails to shut down cleanly doesn't keep the rest
/// running: each is tried, and the failures are reported together.
async fn stop_all(state: &AppState) -> Result<(), String> {
    let keys: Vec<String> = state.projects.lock().await.keys().cloned().collect();
    let mut failed = Vec::new();
    for key in keys {
        if let Err(error) = shut_project(state, &key).await {
            failed.push(format!("{key}: {error}"));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_is_keyed_by_its_canonical_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("nested")).unwrap();

        let direct = project_key(&root.join("nested").display().to_string());
        let roundabout = project_key(&root.join("nested/../nested").display().to_string());

        // Two spellings of one project must not open two sessions racing over the same
        // worktrees and the same database.
        assert_eq!(direct, roundabout);
    }

    #[test]
    fn an_unopenable_path_still_produces_a_stable_key() {
        // Canonicalize fails on a path that does not exist. The key still has to be
        // deterministic, or the error surfaced to the user changes between calls.
        let key = project_key("/definitely/not/here");
        assert_eq!(key, project_key("/definitely/not/here"));
        assert!(key.contains("not/here"));
    }

    #[test]
    fn a_missing_path_is_keyed_the_same_however_it_is_spelled() {
        // A project on a drive that isn't connected can't be canonicalized; its key
        // still mustn't depend on a trailing slash or a `.`.
        let key = project_key("/Volumes/gone/app");
        assert_eq!(project_key("/Volumes/gone/app/"), key);
        assert_eq!(project_key("/Volumes/gone/./app//"), key);
        assert_eq!(key, "/Volumes/gone/app");
    }

    /// A project's engine with no head agent, in a temporary folder.
    fn session_in(root: &std::path::Path, home: bool) -> Session {
        std::fs::create_dir_all(root.join(".harness")).unwrap();
        if home {
            let marker = root.join(harness_core::orchestrator::HOME_MARKER);
            std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
            std::fs::write(marker, "").unwrap();
        }
        let roles = root.join("roles.toml");
        std::fs::write(&roles, include_str!("../../../../roles.toml")).unwrap();
        let registry = RoleRegistry::load(&roles).unwrap();
        let store = Store::open(root.join(".harness/sessions.db")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        Session {
            harness: Arc::new(Harness::new(
                registry,
                Workspaces::new(root.to_path_buf()),
                store,
                "s-test",
                tx,
            )),
            head: HeadCell::new(Head::Suspended),
            project_root: root.to_path_buf(),
            roles_file: roles,
            model: None,
        }
    }

    async fn state_with(sessions: Vec<(String, Session)>, active: Option<&str>) -> AppState {
        let state = AppState::default();
        state.projects.lock().await.extend(sessions);
        *state.active.lock().await = active.map(str::to_string);
        state
    }

    #[tokio::test]
    async fn home_cannot_be_closed_but_a_project_can() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("Meridian Home");
        let proj = dir.path().join("my app");
        let (home_key, proj_key) = (home.display().to_string(), proj.display().to_string());
        let state = state_with(
            vec![
                (home_key.clone(), session_in(&home, true)),
                (proj_key.clone(), session_in(&proj, false)),
            ],
            Some(&home_key),
        )
        .await;

        // "Close the project" with Home in front: refused, and the head stays reachable.
        assert!(refuse_closing_home(&state, &home_key).await.is_err());
        assert_eq!(head_key(&state).await.unwrap(), home_key);
        assert!(refuse_closing_home(&state, &proj_key).await.is_ok());
        // Not open at all, but a home folder by its marker: refused too.
        state.projects.lock().await.remove(&home_key);
        assert!(refuse_closing_home(&state, &home_key).await.is_err());
    }

    #[tokio::test]
    async fn shutting_a_project_in_front_leaves_nothing_in_front() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("app");
        let key = proj.display().to_string();
        let state = state_with(vec![(key.clone(), session_in(&proj, false))], Some(&key)).await;
        assert_eq!(key_for(&state, None).await.unwrap(), key);

        shut_project(&state, &key).await.unwrap();
        assert!(state.projects.lock().await.is_empty());
        assert_eq!(*state.active.lock().await, None);
        assert!(key_for(&state, None).await.is_err());
        // Twice is harmless.
        shut_project(&state, &key).await.unwrap();
    }

    #[tokio::test]
    async fn stopping_everything_shuts_every_project() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = (0..3)
            .map(|i| {
                let root = dir.path().join(format!("p{i}"));
                (root.display().to_string(), session_in(&root, false))
            })
            .collect();
        let state = state_with(sessions, Some("p1")).await;
        stop_all(&state).await.unwrap();
        assert!(state.projects.lock().await.is_empty());
    }

    /// A turn being sent, or a head agent starting, holds the head agent's own lock for
    /// as long as it takes. Every other command must carry on meanwhile: they used to
    /// queue behind it on the map of projects, and the event loop answering a permission
    /// could wait on the very turn that was waiting on it.
    #[tokio::test]
    async fn a_busy_head_agent_holds_up_nothing_but_messages_for_it() {
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let key = home.display().to_string();
        let state = Arc::new(state_with(vec![(key.clone(), session_in(&home, true))], None).await);

        let head = head_handle(&state, &key).await.unwrap();
        let busy = head.cell.slot.lock().await;

        let waiting = tokio::spawn({
            let (state, key) = (Arc::clone(&state), key.clone());
            async move { message_head(&state, &key, "hi", HeadMessage::Notify).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished(), "a message for it waits its turn");

        let quick = Duration::from_secs(2);
        let reached = tokio::time::timeout(quick, harness_for(&state, Some(key.clone())))
            .await
            .expect("the engine is reachable while the head agent is busy");
        assert!(reached.is_ok());
        assert_eq!(
            tokio::time::timeout(quick, head_key(&state))
                .await
                .unwrap()
                .unwrap(),
            key
        );
        drop(
            tokio::time::timeout(quick, state.projects.lock())
                .await
                .unwrap(),
        );
        // Whether it is up is read without waiting for it.
        assert!(!head.cell.is_live());

        drop(busy);
        let sent = tokio::time::timeout(quick, waiting).await.unwrap().unwrap();
        assert!(sent.unwrap_err().contains("not running"));
    }

    #[tokio::test]
    async fn a_message_for_a_head_that_is_down_is_an_error_not_a_hang() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let key = home.display().to_string();
        let state = state_with(vec![(key.clone(), session_in(&home, true))], None).await;
        let sent = message_head(&state, "/elsewhere/app", "hi", HeadMessage::Notify).await;
        assert!(sent.unwrap_err().contains("not running"));
        // No home at all: said plainly.
        let empty = AppState::default();
        assert!(head_key(&empty).await.is_err());
        assert!(message_head(&empty, &key, "hi", HeadMessage::Send)
            .await
            .is_err());
    }
}
