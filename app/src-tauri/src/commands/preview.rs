//! The preview pane: a webview over the window showing the project's dev server.

use crate::preview_probe;
use crate::preview_probe::{discover_dev_servers, parse_loopback_http_url, DevServer};
use crate::AppState;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::PathBuf;
use tauri::webview::{NewWindowResponse, WebviewBuilder};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, State, Webview, WebviewUrl};

const PREVIEW_LABEL: &str = "preview";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewBounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl PreviewBounds {
    fn validate(self) -> Result<Self, String> {
        let values = [self.x, self.y, self.width, self.height];
        if values.iter().any(|value| !value.is_finite())
            || self.x < 0.0
            || self.y < 0.0
            || self.width < 1.0
            || self.height < 1.0
        {
            return Err("invalid preview bounds".into());
        }
        Ok(self)
    }
}

/// Find already-running local HTTP servers. This command never manages server processes.
#[tauri::command]
pub(crate) async fn probe_preview_servers(
    project_root: String,
    worker_roots: Vec<String>,
    excluded_ports: Vec<u16>,
) -> Vec<DevServer> {
    discover_dev_servers(
        PathBuf::from(project_root),
        worker_roots.into_iter().map(PathBuf::from).collect(),
        excluded_ports.into_iter().collect::<HashSet<_>>(),
    )
    .await
}

#[tauri::command]
pub(crate) async fn create_preview(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    bounds: PreviewBounds,
) -> Result<String, String> {
    let url = parse_loopback_http_url(&url)?;
    let bounds = bounds.validate()?;
    let mut slot = state.preview.lock().map_err(|_| "preview lock poisoned")?;

    let webview = if let Some(webview) = slot.as_ref() {
        webview.clone()
    } else {
        let window = app
            .get_window("main")
            .ok_or_else(|| "main window is unavailable".to_string())?;
        let builder = WebviewBuilder::new(PREVIEW_LABEL, WebviewUrl::External(url.clone()))
            .on_navigation(preview_probe::is_loopback_http_url)
            .on_new_window(|_, _| NewWindowResponse::Deny);
        let webview = window
            .add_child(
                builder,
                LogicalPosition::new(bounds.x, bounds.y),
                LogicalSize::new(bounds.width, bounds.height),
            )
            .map_err(|error| error.to_string())?;
        *slot = Some(webview.clone());
        webview
    };
    drop(slot);

    set_webview_bounds(&webview, bounds)?;
    webview.show().map_err(|error| error.to_string())?;
    Ok(url.to_string())
}

#[tauri::command]
pub(crate) async fn set_preview_bounds(
    state: State<'_, AppState>,
    bounds: PreviewBounds,
) -> Result<(), String> {
    let bounds = bounds.validate()?;
    let webview = preview_webview(&state)?;
    set_webview_bounds(&webview, bounds)
}

#[tauri::command]
pub(crate) async fn set_preview_visible(
    state: State<'_, AppState>,
    visible: bool,
) -> Result<(), String> {
    let webview = match preview_webview(&state) {
        Ok(webview) => webview,
        // Hiding before the preview has been opened is already the desired state.
        Err(_) if !visible => return Ok(()),
        Err(error) => return Err(error),
    };
    if visible {
        webview.show()
    } else {
        webview.hide()
    }
    .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn navigate_preview(
    state: State<'_, AppState>,
    url: String,
) -> Result<String, String> {
    let url = parse_loopback_http_url(&url)?;
    preview_webview(&state)?
        .navigate(url.clone())
        .map_err(|error| error.to_string())?;
    Ok(url.to_string())
}

#[tauri::command]
pub(crate) async fn reload_preview(state: State<'_, AppState>) -> Result<(), String> {
    preview_webview(&state)?
        .reload()
        .map_err(|error| error.to_string())
}

fn preview_webview(state: &State<'_, AppState>) -> Result<Webview, String> {
    state
        .preview
        .lock()
        .map_err(|_| "preview lock poisoned".to_string())?
        .clone()
        .ok_or_else(|| "open the Preview tab first".to_string())
}

fn set_webview_bounds(webview: &Webview, bounds: PreviewBounds) -> Result<(), String> {
    webview
        .set_position(LogicalPosition::new(bounds.x, bounds.y))
        .and_then(|_| webview.set_size(LogicalSize::new(bounds.width, bounds.height)))
        .map_err(|error| error.to_string())
}
