//! The app's own settings.

use crate::settings;
use crate::voice;
use crate::AppState;
use tauri::{AppHandle, Manager};

#[tauri::command]
pub(crate) fn get_settings() -> settings::Settings {
    settings::load()
}

/// Takes effect for heads started from now on; a running head keeps the turn limit and
/// model it was started with.
#[tauri::command]
pub(crate) fn save_settings(
    app: AppHandle,
    settings: settings::Settings,
) -> Result<settings::Settings, String> {
    let settings = settings.validated()?;
    let path = settings::path().ok_or("no home directory to keep settings in")?;
    settings::save_to(&path, &settings)?;
    harness_core::openrouter::set_models(settings.openrouter_models.clone());
    // The hotkey follows the settings at once: turned on, off, or changed.
    voice::apply_hotkey(&app, &settings.voice)?;
    // So do the notes tools; head agents pick up the brief when they next start.
    let notes = settings.notes.notes();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<AppState>();
        for session in state.projects.lock().await.values() {
            session.harness.set_notes(notes.clone()).await;
        }
    });
    Ok(settings)
}
