//! The side chat: small questions about the project, asked without the head agent.
//!
//! A question to the head agent grows its conversation, and every later turn re-reads
//! that conversation. A side question ("what does this regex do", "where is auth
//! handled") doesn't belong there. The side chat is its own Claude conversation on a
//! cheap model, read-only, carried on with `--resume` so it keeps its history (and its
//! cache) between questions. It is kept per project, in `.harness/side-chat.json`, so it
//! survives a restart.

use harness_core::agents::{self, RunOutcome, WorkerSpec};
use harness_core::roles::{Isolation, Provider, Role};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The newest Haiku: quick and cheap, and plenty for reading code and answering.
const MODEL: &str = "haiku";
/// Enough to look around a repository, not enough to wander off.
const MAX_TURNS: u32 = 12;
const BRIEF: &str = "You are the side chat in Meridian, for quick questions about this project. \
Answer briefly and concretely, and name files as path:line. You can read, search and list files, \
nothing more: you can't change anything or start work. If a question is really a task (build, \
fix, write, send), say so in one line and suggest handing it to the head agent.";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SideMessage {
    /// "you" or "side".
    pub from: String,
    pub text: String,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SideChat {
    /// The Claude conversation to carry on, once there is one.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub messages: Vec<SideMessage>,
}

fn path_for(project_root: &Path) -> PathBuf {
    project_root.join(".harness").join("side-chat.json")
}

fn load(project_root: &Path) -> SideChat {
    std::fs::read_to_string(path_for(project_root))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save(project_root: &Path, chat: &SideChat) -> Result<(), String> {
    let path = path_for(project_root);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(chat).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())
}

fn role() -> Role {
    Role {
        provider: Provider::Claude,
        model: Some(MODEL.into()),
        isolation: Isolation::Readonly,
        tools: vec!["Read".into(), "Grep".into(), "Glob".into()],
        brief: Some(BRIEF.into()),
        permission_mode: None,
        base_url: None,
        provider_opts: Default::default(),
        fallback_role: None,
        max_turns: Some(MAX_TURNS),
    }
}

#[tauri::command]
pub(crate) fn side_chat_history(project_root: String) -> SideChat {
    load(Path::new(&project_root))
}

#[tauri::command]
pub(crate) fn side_chat_clear(project_root: String) -> Result<(), String> {
    save(Path::new(&project_root), &SideChat::default())
}

/// Ask one question and wait for the answer. The question and the answer are both kept.
#[tauri::command]
pub(crate) async fn side_chat_ask(project_root: String, text: String) -> Result<SideChat, String> {
    let root = PathBuf::from(&project_root);
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err("the question is empty".into());
    }
    let mut chat = load(&root);
    chat.messages.push(SideMessage {
        from: "you".into(),
        text: text.clone(),
        is_error: false,
    });

    let spec = WorkerSpec {
        run_id: format!("side-{}", chat.messages.len()),
        role_name: "side chat".into(),
        role: role(),
        task: text,
        // Read-only by its tools, so it reads the project itself, not a worktree.
        cwd: root.clone(),
        context_files: Vec::new(),
        extras: Default::default(),
        resume_session_id: chat.session_id.clone(),
    };
    // Nobody watches the side chat's tool calls; only its answer is shown.
    let (sink, _events) = tokio::sync::mpsc::unbounded_channel();
    let outcome = match agents::claude::run(&spec, &sink).await {
        Ok(outcome) => outcome,
        Err(err) => RunOutcome {
            text: format!("{err:#}"),
            is_error: true,
            ..Default::default()
        },
    };

    // A conversation that can't be resumed (deleted, or from another machine) starts
    // over rather than failing every question after it.
    if outcome.is_error && chat.session_id.is_some() && outcome.backend_session_id.is_none() {
        chat.session_id = None;
    } else if let Some(id) = outcome.backend_session_id {
        chat.session_id = Some(id);
    }
    chat.messages.push(SideMessage {
        from: "side".into(),
        text: if outcome.text.trim().is_empty() {
            "(no answer)".into()
        } else {
            outcome.text
        },
        is_error: outcome.is_error,
    });
    save(&root, &chat)?;
    Ok(chat)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_role_can_only_read() {
        let role = role();
        assert_eq!(role.effective_tools(), vec!["Read", "Grep", "Glob"]);
        assert!(role.denied_tools().iter().any(|t| t == "Edit"));
        assert_eq!(role.model.as_deref(), Some(MODEL));
    }

    #[test]
    fn history_survives_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let chat = SideChat {
            session_id: Some("abc".into()),
            messages: vec![SideMessage {
                from: "you".into(),
                text: "hi".into(),
                is_error: false,
            }],
        };
        save(dir.path(), &chat).unwrap();
        let back = load(dir.path());
        assert_eq!(back.session_id.as_deref(), Some("abc"));
        assert_eq!(back.messages.len(), 1);
        // No file yet is an empty chat, not an error.
        assert!(load(&dir.path().join("missing")).messages.is_empty());
    }
}
