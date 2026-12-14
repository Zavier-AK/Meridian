//! Sorting a message before the head agent sees it: rules first, then the newest Haiku.

use crate::commands::sessions::harness_for;
use crate::settings;
use harness_core::router::{self, Haiku, RoleBrief, Route};
use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;

/// The longest a message waits on the model before going to the head agent unrouted.
const MODEL_DEADLINE: Duration = Duration::from_secs(6);

/// What to do with a message.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RouteAnswer {
    /// `None` when routing is off, or neither the rules nor the model could say in time:
    /// the message then goes to the head agent as it always has.
    route: Option<Route>,
    /// A quick question, and the person wants those answered in the side chat.
    to_side_chat: bool,
}

/// Route one message.
#[tauri::command]
pub(crate) async fn route_message(
    state: tauri::State<'_, crate::AppState>,
    project_root: String,
    text: String,
    roles: Vec<RoleBrief>,
) -> Result<RouteAnswer, String> {
    let config = settings::load().router;
    if !config.enabled {
        return Ok(RouteAnswer {
            route: None,
            to_side_chat: false,
        });
    }
    let cwd = PathBuf::from(&project_root);
    let decider = config.use_model.then_some(&Haiku);
    let route = router::route(&text, &roles, &cwd, decider, MODEL_DEADLINE).await;
    if let Some((usage, cost)) = route.as_ref().and_then(|r| r.usage) {
        if let Ok(harness) = harness_for(&state, Some(project_root)).await {
            harness
                .record_side_usage("router", Some("haiku"), &usage, cost)
                .await;
        }
    }
    let to_side_chat = config.questions_to_side_chat
        && route
            .as_ref()
            .is_some_and(|r| r.lane == router::Lane::Question);
    Ok(RouteAnswer {
        route,
        to_side_chat,
    })
}
