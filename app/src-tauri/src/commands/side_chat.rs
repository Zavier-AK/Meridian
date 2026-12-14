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
and look up the person's GitHub repositories, pull requests and issues with the read-only `gh` \
commands named below, nothing more: you can't change anything or start work. If a question is \
really a task (build, fix, write, send), say so in one line and suggest handing it to the head \
agent.";

/// Said in the home space, where the folder is Meridian's own and not one of the person's
/// projects, so "this repo" there answers nothing they asked about.
const HOME_NOTE: &str = "\n\nWhere you are: Meridian's home space, a folder of its own that is \
not one of the person's projects. Questions about \"my repos\" or \"the X repo\" are about their \
GitHub repositories: look them up with `gh`, never answer from this folder's git history. Work in \
one of their projects goes to the head agent, which works across all of them.";

/// The side chat's instructions for this folder: what it can do, what `gh` can see here,
/// and whether this is the home space.
async fn brief_for(project_root: &Path) -> String {
    let mut brief = BRIEF.to_string();
    brief.push_str(&harness_core::orchestrator::github_brief_for(project_root).await);
    if harness_core::orchestrator::is_home(project_root) {
        brief.push_str(HOME_NOTE);
    }
    brief
}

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
    /// Which brief that conversation was started with. The brief only goes with a
    /// conversation's first message, so one started under an older brief never learns
    /// what changed (that it can use `gh`, say) and keeps repeating what it said before.
    #[serde(default)]
    pub brief_id: Option<String>,
    #[serde(default)]
    pub messages: Vec<SideMessage>,
}

/// How the brief reaches the model. Bumped when that changes, so a conversation started
/// the old way starts over: the CLI keeps a conversation's first system prompt for good.
const BRIEF_DELIVERY: &str = "system-prompt";

/// A short fingerprint of a brief, to tell when it changed.
fn brief_id(brief: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    BRIEF_DELIVERY.hash(&mut hasher);
    brief.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// The conversation to carry on: none when it was started under another brief. The
/// messages stay on screen; only the model's memory of them starts over.
fn resumable(chat: &SideChat, brief: &str) -> Option<String> {
    (chat.brief_id.as_deref() == Some(brief_id(brief).as_str()))
        .then(|| chat.session_id.clone())
        .flatten()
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

/// Read-only: files, and the same GitHub reads the head agent runs without asking. A
/// `gh` command outside those is refused, since nobody is there to allow it. The brief
/// goes in as the whole system prompt (see [`extras`]), not on the role.
fn role() -> Role {
    let mut tools: Vec<String> = vec!["Read".into(), "Grep".into(), "Glob".into()];
    tools.extend(
        harness_core::orchestrator::HEAD_GITHUB_READS
            .iter()
            .map(|t| t.to_string()),
    );
    Role {
        provider: Provider::Claude,
        model: Some(MODEL.into()),
        isolation: Isolation::Readonly,
        tools,
        brief: None,
        permission_mode: None,
        base_url: None,
        provider_opts: Default::default(),
        fallback_role: None,
        max_turns: Some(MAX_TURNS),
    }
}

/// The brief replaces Claude Code's own system prompt, which is written for an agent that
/// edits code and runs commands: several thousand tokens the side chat would pay on every
/// question whose cache has gone cold, about tools it doesn't have.
fn extras(brief: String) -> harness_core::extensions::WorkerExtras {
    harness_core::extensions::WorkerExtras {
        system_prompt: Some(brief),
        ..Default::default()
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
pub(crate) async fn side_chat_ask(
    state: tauri::State<'_, crate::AppState>,
    project_root: String,
    text: String,
) -> Result<SideChat, String> {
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

    let brief = brief_for(&root).await;
    let resume = resumable(&chat, &brief);
    if resume.is_none() {
        chat.session_id = None;
    }
    chat.brief_id = Some(brief_id(&brief));
    let spec = WorkerSpec {
        run_id: format!("side-{}", chat.messages.len()),
        role_name: "side chat".into(),
        role: role(),
        task: text,
        // Read-only by its tools, so it reads the project itself, not a worktree.
        cwd: root.clone(),
        context_files: Vec::new(),
        extras: extras(brief),
        resume_session_id: resume,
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

    if let Ok(harness) =
        crate::commands::sessions::harness_for(&state, Some(project_root.clone())).await
    {
        harness
            .record_side_usage("side chat", Some(MODEL), &outcome.usage, outcome.cost_usd)
            .await;
    }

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
    fn a_conversation_started_under_an_older_brief_starts_over() {
        let mut chat = SideChat {
            session_id: Some("s-1".into()),
            brief_id: None,
            messages: Vec::new(),
        };
        // From before briefs were tracked: started over, so it hears what it can do now.
        assert_eq!(resumable(&chat, "new brief"), None);
        chat.brief_id = Some(brief_id("new brief"));
        assert_eq!(resumable(&chat, "new brief").as_deref(), Some("s-1"));
        assert_eq!(resumable(&chat, "a changed brief"), None);
    }

    #[test]
    fn the_role_can_only_read() {
        let role = role();
        let tools = role.effective_tools();
        assert_eq!(&tools[..3], ["Read", "Grep", "Glob"]);
        // Beyond files, only the GitHub reads: no bare Bash, nothing that edits.
        for tool in &tools[3..] {
            assert!(tool.starts_with("Bash(gh "), "{tool}");
        }
        assert!(tools.iter().any(|t| t == "Bash(gh repo list:*)"));
        assert!(!tools.iter().any(|t| t == "Bash"));
        assert!(role.denied_tools().iter().any(|t| t == "Edit"));
        assert_eq!(role.model.as_deref(), Some(MODEL));
    }

    #[test]
    fn the_brief_replaces_the_coding_agents_system_prompt() {
        let extras = extras(BRIEF.into());
        assert_eq!(extras.system_prompt.as_deref(), Some(BRIEF));
        // Said once, as the system prompt; not again in every first message.
        assert!(role().brief.is_none());
        // The conversation is resumed between questions, so it must be saved.
        assert!(!extras.ephemeral);
    }

    #[test]
    fn a_conversation_from_before_the_brief_moved_starts_over() {
        // Same brief text, but its id now says how it was delivered.
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(BRIEF, &mut hasher);
        let old = format!("{:016x}", std::hash::Hasher::finish(&hasher));
        assert_ne!(brief_id(BRIEF), old);
    }

    #[tokio::test]
    async fn the_home_space_is_told_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!brief_for(dir.path()).await.contains("home space"));
        let marker = dir.path().join(harness_core::orchestrator::HOME_MARKER);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "").unwrap();
        let brief = brief_for(dir.path()).await;
        assert!(brief.contains("home space"));
        assert!(brief.contains("GitHub"));
    }

    #[test]
    fn history_survives_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let chat = SideChat {
            session_id: Some("abc".into()),
            brief_id: None,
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
