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
    Ok(answer(&config, route))
}

/// Where a routed message goes: only a quick question, and only when the person wants
/// those in the side chat, leaves the head agent.
fn answer(config: &settings::RouterSettings, route: Option<Route>) -> RouteAnswer {
    let to_side_chat = config.questions_to_side_chat
        && route
            .as_ref()
            .is_some_and(|r| r.lane == router::Lane::Question);
    RouteAnswer {
        route,
        to_side_chat,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::router::{by_rules, Lane};

    fn routed(text: &str) -> Option<Route> {
        by_rules(text, &[])
    }

    #[test]
    fn only_quick_questions_go_to_the_side_chat_and_only_when_wanted() {
        let on = settings::RouterSettings::default();
        let off = settings::RouterSettings {
            questions_to_side_chat: false,
            ..on.clone()
        };
        let question = routed("what does this regex do?");
        assert_eq!(question.as_ref().map(|r| r.lane), Some(Lane::Question));
        assert!(answer(&on, question.clone()).to_side_chat);
        assert!(!answer(&off, question).to_side_chat);

        // GitHub, CI and status stay with the head agent, whatever the setting.
        for text in [
            "any new PRs on the meridian repo?",
            "is the build green?",
            "what are the workers doing?",
            "fix the bug in main.rs",
            "",
        ] {
            assert!(!answer(&on, routed(text)).to_side_chat, "{text}");
        }
        // Unrouted (the model too slow, or routing off) is the head agent's.
        assert!(!answer(&on, None).to_side_chat);
    }

    #[test]
    fn the_answer_is_what_the_window_reads() {
        let json = serde_json::to_value(answer(
            &settings::RouterSettings::default(),
            routed("what does this regex do?"),
        ))
        .unwrap();
        assert_eq!(json["toSideChat"], true);
        assert_eq!(json["route"]["lane"], "question");
        let none =
            serde_json::to_value(answer(&settings::RouterSettings::default(), None)).unwrap();
        assert!(none["route"].is_null());
    }
}
