//! Desktop shell for the harness.
//!
//! Deliberately thin. Every decision lives in `harness-core`; this file only owns the
//! session's lifetime, turns engine events into Tauri events for the UI, and exposes the
//! commands the UI calls. Keeping it this small is what lets the same engine be driven
//! headlessly by `harness-cli` and tested without a desktop.

mod atomic;
mod commands;
mod events;
mod open_projects;
mod plugins;
mod preview_probe;
mod settings;
mod shell_env;
mod voice;

use harness_core::engine::Harness;
use harness_core::orchestrator::Orchestrator;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{Manager, Webview};
use tokio::sync::Mutex;

use commands::extensions::{current_extras, extensions};

/// The first argument that makes this binary answer a Claude Code hook instead of
/// opening the app. See `main.rs`.
pub const HOOK_ARG: &str = "__harness-hook";

/// Answer a Claude Code worktree hook: read its JSON from stdin, act, and return the exit
/// code. `WorktreeCreate` prints the worktree path as its last stdout line, which is what
/// Claude Code reads; everything else goes to stderr.
pub fn run_hook(which: Option<&str>) -> i32 {
    use std::io::Read;
    let mut input = String::new();
    if let Err(err) = std::io::stdin().read_to_string(&mut input) {
        eprintln!("harness hook: reading stdin: {err}");
        return 1;
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("harness hook: {err}");
            return 1;
        }
    };
    let outcome = runtime.block_on(async {
        let out = harness_core::hooks::run(which.unwrap_or_default(), &input).await?;
        if let Some(out) = out {
            println!("{out}");
        }
        Ok::<(), anyhow::Error>(())
    });
    match outcome {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("harness hook: {err:#}");
            1
        }
    }
}

/// How Claude Code should invoke this app as a hook: this very binary, plus the flag.
fn hook_command() -> Option<Vec<String>> {
    let exe = std::env::current_exe().ok()?;
    Some(vec![exe.display().to_string(), HOOK_ARG.to_string()])
}

#[derive(Default)]
pub struct AppState {
    /// Open projects, keyed by canonical path. Several can be open at once; exactly one
    /// is in front.
    projects: Mutex<HashMap<String, Session>>,
    active: Mutex<Option<String>>,
    /// The projects the one head agent works across. Home's engine holds it; every
    /// other project is entered in it as it opens.
    directory: harness_core::directory::Directory,
    preview: std::sync::Mutex<Option<Webview>>,
    /// One opening at a time per project. Opening takes a while (git, the store, the
    /// fleet probe) and the map is checked before and written after; two openings of
    /// the same project at once (launch reopening it while the head agent adds it) each
    /// built an engine, and the second replaced the first in the map while the first's
    /// event loop and directory entry lived on.
    opening: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

/// One project's engine, plus what is needed to bring its head agent back after a
/// suspension.
struct Session {
    harness: Arc<Harness>,
    /// The head agent, behind its own lock: a turn being sent or a head agent starting
    /// waits on this, not on the map of projects, so every other command carries on.
    head: Arc<HeadCell>,
    project_root: PathBuf,
    roles_file: PathBuf,
    model: Option<String>,
}

/// The head agent: a live `claude -p` process holding the context floor. Only the home
/// folder has one; every other project is `Suspended` for good, and worked through it.
enum Head {
    Live(Box<Orchestrator>),
    /// Shut down. The backend conversation id is in the project's own store, so resuming
    /// picks the same conversation back up rather than starting over.
    Suspended,
}

/// The head agent and when it last started, held while anything talks to it or
/// restarts it.
struct HeadSlot {
    head: Head,
    /// When the head agent last started, so one that dies again straight away is not
    /// restarted in a loop.
    started: std::time::Instant,
}

/// A project's head agent, shared out of the map of projects. Whoever works with the
/// process locks `slot`, for as long as that takes; whether it is up, and where its tools
/// are served, can be read at any time without waiting for them.
struct HeadCell {
    slot: Mutex<HeadSlot>,
    /// Up or not, and the MCP url when up; kept in step with `slot` by [`HeadCell::put`].
    seen: std::sync::Mutex<(bool, String)>,
}

impl HeadCell {
    fn new(head: Head) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Self::seen_of(&head)),
            slot: Mutex::new(HeadSlot {
                head,
                started: std::time::Instant::now(),
            }),
        })
    }

    /// Put `head` in the slot, returning what was there.
    fn put(&self, slot: &mut HeadSlot, head: Head) -> Head {
        self.note(&head);
        std::mem::replace(&mut slot.head, head)
    }

    fn note(&self, head: &Head) {
        *self.seen.lock().expect("not poisoned") = Self::seen_of(head);
    }

    fn seen_of(head: &Head) -> (bool, String) {
        match head {
            Head::Live(orchestrator) => (true, orchestrator.mcp_url()),
            Head::Suspended => (false, String::new()),
        }
    }

    fn is_live(&self) -> bool {
        self.seen.lock().expect("not poisoned").0
    }

    fn mcp_url(&self) -> String {
        self.seen.lock().expect("not poisoned").1.clone()
    }
}

/// What a command needs from a project to work with its head agent, cloned out of the
/// map so the map's lock is let go before anything slow is awaited.
#[derive(Clone)]
struct HeadHandle {
    harness: Arc<Harness>,
    cell: Arc<HeadCell>,
    project_root: PathBuf,
    model: Option<String>,
}

impl Session {
    fn head_handle(&self) -> HeadHandle {
        HeadHandle {
            harness: Arc::clone(&self.harness),
            cell: Arc::clone(&self.head),
            project_root: self.project_root.clone(),
            model: self.model.clone(),
        }
    }
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "harness_core=info,harness_app_lib=info".into()),
        )
        .init();
    // Opened from the Dock, the app can't see `claude`, `gh` or `node` until it has the
    // person's own PATH; this comes before anything looks for them.
    shell_env::adopt_login_path();

    let builder = tauri::Builder::default();
    // The voice bar is a floating panel on macOS, so it shows over full-screen apps.
    #[cfg(target_os = "macos")]
    let builder = builder.plugin(tauri_nspanel::init());
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(voice::hotkey_plugin())
        // Plugin panels, each at its own token, only while its plugin is on.
        .register_asynchronous_uri_scheme_protocol("meridian-plugin", |_ctx, request, responder| {
            std::thread::spawn(move || responder.respond(plugins::serve(&request)));
        })
        .setup(|app| {
            app.manage(AppState::default());
            let stored = settings::load();
            harness_core::openrouter::set_api_key(settings::load_openrouter_key());
            harness_core::openrouter::set_models(stored.openrouter_models);
            let voice_settings = stored.voice;
            let voice = voice::Voice::new(&voice_settings);
            let laya = Arc::clone(&voice.laya);
            tauri::async_runtime::spawn(async move { laya.spawn_idle_reaper() });
            app.manage(voice);
            if let Err(error) = voice::create_hud(app.handle()) {
                tracing::warn!("no voice bar: {error}");
            }
            if let Err(error) = voice::apply_hotkey(app.handle(), &voice_settings) {
                tracing::warn!("push-to-talk hotkey not registered: {error}");
            }
            // Older plugin builds are safe to drop only now, before any worker can be
            // reading one.
            if let Ok(ext) = extensions() {
                let current = current_extras(None).plugin_dir;
                ext.prune_plugins(current.as_deref());
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::projects::inspect_project,
            commands::router::route_message,
            commands::side_chat::side_chat_ask,
            commands::side_chat::side_chat_history,
            commands::side_chat::side_chat_clear,
            commands::projects::write_default_roles,
            commands::sessions::reopen_projects,
            commands::projects::make_first_commit,
            commands::projects::open_home,
            commands::projects::add_project,
            commands::workers::worker_snapshot,
            commands::sessions::new_conversation,
            commands::extensions::checks_settings,
            commands::plans::retry_plan_step,
            commands::extensions::save_checks_settings,
            commands::chat::answer_permission,
            commands::chat::head_trust,
            commands::chat::set_head_trust,
            commands::workers::revise_worker,
            commands::workers::changes_overview,
            commands::account::claude_account,
            commands::account::claude_sign_in,
            commands::notes::notes_list,
            commands::notes::note_read,
            commands::notes::note_save,
            commands::notes::notes_open,
            plugins::plugins_list,
            plugins::plugin_set_enabled,
            plugins::plugin_install,
            plugins::plugin_uninstall,
            plugins::plugin_run_command,
            plugins::plugin_panel,
            commands::github::github_overview,
            commands::github::github_branches,
            commands::github::github_pull_requests,
            commands::github::github_branch_action,
            commands::openrouter::openrouter_status,
            commands::openrouter::openrouter_save_key,
            commands::openrouter::openrouter_remove_key,
            commands::openrouter::openrouter_check,
            commands::openrouter::openrouter_catalog,
            commands::sessions::reconnect_head,
            commands::workers::pull_request_plan,
            commands::workers::open_pull_request,
            commands::workers::pull_request_status,
            commands::chat::open_link,
            commands::projects::inspect_fleet,
            commands::projects::save_role_assignments,
            commands::sessions::session_roles,
            commands::sessions::list_projects,
            commands::chat::stop_turn,
            commands::workers::stop_worker,
            commands::workers::start_held_worker,
            commands::watch::watch_status,
            commands::watch::watch_save,
            commands::watch::watch_tick,
            commands::watch::watch_start,
            commands::watch::watch_dismiss,
            commands::chat::chat_history,
            commands::account::quotas,
            commands::sessions::focus_project,
            commands::sessions::close_project,
            commands::sessions::start_session,
            commands::chat::send_turn,
            commands::chat::read_image,
            commands::workers::list_workers,
            commands::workers::worker_patch,
            commands::workers::worker_verification,
            commands::plans::list_plans,
            commands::plans::run_plan,
            commands::plans::discard_plan,
            commands::plans::plan_feedback,
            commands::night::night_status,
            commands::night::start_night,
            commands::night::stop_night,
            commands::night::propose_night,
            commands::workers::get_autonomy,
            commands::workers::set_autonomy,
            commands::workers::approve_delegation,
            commands::workers::decline_delegation,
            commands::workers::undo_merge,
            commands::workers::pending_merges,
            commands::workers::propose_merge,
            commands::workers::approve_merge,
            commands::workers::reject_merge,
            commands::account::usage,
            commands::account::usage_by_role,
            commands::preview::probe_preview_servers,
            commands::preview::create_preview,
            commands::preview::set_preview_bounds,
            commands::preview::set_preview_visible,
            commands::preview::navigate_preview,
            commands::preview::reload_preview,
            commands::sessions::stop_session,
            commands::app_settings::get_settings,
            commands::app_settings::save_settings,
            commands::extensions::list_skills,
            commands::extensions::set_skill_enabled,
            commands::extensions::create_skill,
            commands::extensions::import_skills_folder,
            commands::extensions::import_skills_git,
            commands::extensions::remove_skill,
            commands::extensions::list_mcp_servers,
            commands::extensions::set_mcp_server,
            commands::extensions::remove_mcp_server,
            commands::extensions::role_tools,
            commands::extensions::save_role_tools,
            voice::voice_status,
            voice::voice_prepare,
            voice::voice_start,
            voice::voice_stop,
            voice::voice_confirm,
            voice::voice_try,
            voice::voice_hide_hud,
            voice::voice_hud_fit,
            voice::voice_speaking,
            voice::voice_ran,
            voice::voice_stop_browsing,
            voice::voice_say,
            voice::voice_speech_voices,
            voice::voice_open_browser,
        ])
        .run(tauri::generate_context!())
        .expect("error while running the harness app");
}

#[cfg(test)]
mod tests {

    /// Pasted images and agents' screenshots are shown from `data:` URLs. Without these
    /// in the security policy the window refuses to load them, and pasting an image
    /// fails with "couldn't read that image".
    #[test]
    fn the_window_may_show_images_from_data_urls() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let csp = conf["app"]["security"]["csp"].as_str().unwrap();
        let img = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("img-src"))
            .expect("an img-src directive");
        assert!(img.contains("data:") && img.contains("blob:"), "{img}");
    }
}
