//! The OpenRouter key and model catalog.

use crate::settings;
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct OpenRouterStatus {
    /// Where the key in use comes from, or `None` when there is none.
    source: Option<harness_core::openrouter::KeySource>,
    /// Its last few characters.
    hint: Option<String>,
}

#[tauri::command]
pub(crate) fn openrouter_status() -> OpenRouterStatus {
    let key = harness_core::openrouter::key_with_source();
    OpenRouterStatus {
        hint: key
            .as_ref()
            .map(|(key, _)| harness_core::openrouter::key_hint(key)),
        source: key.map(|(_, source)| source),
    }
}

/// Saved for this user only, and used from the next run on.
#[tauri::command]
pub(crate) fn openrouter_save_key(key: String) -> Result<OpenRouterStatus, String> {
    settings::save_openrouter_key(Some(&key))?;
    harness_core::openrouter::set_api_key(Some(key));
    Ok(openrouter_status())
}

/// Falls back to `OPENROUTER_API_KEY` if that is set.
#[tauri::command]
pub(crate) fn openrouter_remove_key() -> Result<OpenRouterStatus, String> {
    settings::save_openrouter_key(None)?;
    harness_core::openrouter::set_api_key(None);
    Ok(openrouter_status())
}

#[tauri::command]
pub(crate) async fn openrouter_check() -> Result<harness_core::openrouter::KeyInfo, String> {
    let key = harness_core::openrouter::require_key().map_err(|e| e.to_string())?;
    harness_core::openrouter::check_key(&key)
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn openrouter_catalog(
) -> Result<Vec<harness_core::openrouter::CatalogModel>, String> {
    harness_core::openrouter::catalog()
        .await
        .map_err(|e| format!("{e:#}"))
}
